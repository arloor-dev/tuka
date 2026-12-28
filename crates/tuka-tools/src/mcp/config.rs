use super::{
    Manager, Server,
    privacy::{Redactor, unique},
};
use reqwest::{
    Client, Url,
    header::{HeaderMap, HeaderName, HeaderValue},
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::Duration,
};
use tuka_runtime::{Error, Result};

#[derive(Default, Deserialize, serde::Serialize, Clone)]
#[serde(deny_unknown_fields, rename_all = "camelCase", default)]
pub(super) struct Spec {
    #[serde(skip_serializing)]
    pub enabled: bool,
    #[serde(rename = "type", skip_serializing_if = "String::is_empty")]
    pub kind: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub command: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(skip_serializing_if = "empty_path")]
    pub cwd: PathBuf,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub url: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "zero")]
    pub startup_timeout_seconds: u64,
    #[serde(skip_serializing_if = "zero")]
    pub timeout_seconds: u64,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub disabled_tools: BTreeSet<String>,
}
fn zero(v: &u64) -> bool {
    *v == 0
}
fn empty_path(p: &Path) -> bool {
    p.as_os_str().is_empty()
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(rename = "mcpServers")]
    servers: BTreeMap<String, Spec>,
}
pub(super) enum Target {
    Stdio {
        command: PathBuf,
        args: Vec<String>,
        cwd: PathBuf,
        env: BTreeMap<String, String>,
    },
    Http {
        url: Url,
        client: tuka_host::proxy::Pool,
    },
}

fn expand(input: &str, redact: &mut Redactor, grant: &mut Sha256, managed: bool) -> Result<String> {
    static REF: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\$\{env:([A-Za-z_][A-Za-z0-9_]*)\}").unwrap());
    let mut value = String::new();
    let mut last = 0;
    for cap in REF.captures_iter(input) {
        let m = cap.get(0).unwrap();
        value += &input[last..m.start()];
        if if managed {
            crate::hostenv::sensitive(&cap[1])
        } else {
            !cap[1].starts_with("TUKA_MCP_")
        } {
            return Err(Error::Denied);
        }
        let secret = if managed {
            tuka_host::var_os(&cap[1])
                .and_then(|v| v.into_string().ok())
                .ok_or(Error::Config)?
        } else {
            std::env::var(&cap[1]).map_err(|_| Error::Config)?
        };
        if !managed && (secret.is_empty() || secret.len() > 16384) {
            return Err(Error::Config);
        }
        grant.update((secret.len() as u64).to_le_bytes());
        grant.update(secret.as_bytes());
        value += &secret;
        redact.0.push(secret);
        last = m.end();
    }
    value += &input[last..];
    if value.contains('\0')
        || !managed
            && (value.contains("$\x7b") || value.contains(['\r', '\n']) || value.len() > 32768)
    {
        return Err(Error::Config);
    }
    Ok(value)
}

impl Manager {
    /// Pinned launch configuration supplied by the local host. Opening a file
    /// never starts a subprocess or performs discovery. No implicit imports.
    pub fn trusted(path: &Path, sha256: &str) -> Result<Arc<Self>> {
        let mut bytes = vec![];
        let file = std::fs::File::open(path).map_err(|_| Error::Config)?;
        if !file.metadata().is_ok_and(|m| m.is_file()) {
            return Err(Error::Config);
        }
        file.take((1 << 20) + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Error::Config)?;
        if bytes.len() > 1 << 20 || format!("{:x}", Sha256::digest(&bytes)) != sha256 {
            return Err(Error::Denied);
        }
        if !unique(&bytes) {
            return Err(Error::Config);
        }
        let config: File = serde_json::from_slice(&bytes).map_err(|_| Error::Config)?;
        if config.servers.len() > 64 {
            return Err(Error::Config);
        }
        let mut grant = Sha256::new();
        grant.update(Sha256::digest(&bytes));
        let mut servers = BTreeMap::new();
        for (id, s) in config.servers {
            if !s.enabled {
                continue;
            }
            servers.insert(id.clone(), s.compile(id, &mut grant, false)?);
        }
        Ok(Arc::new(Manager {
            authority: (!servers.is_empty()).then(|| grant.finalize().into()),
            servers,
            ..Self::default()
        }))
    }
}
impl Spec {
    pub(super) fn compile(
        self,
        id: String,
        grant: &mut Sha256,
        managed: bool,
    ) -> Result<Arc<Server>> {
        let mut s = self;
        if id.is_empty()
            || id.len() > 64
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
            || s.disabled_tools.len() > 1000
            || s.disabled_tools
                .iter()
                .any(|s| s.trim().is_empty() || s.len() > 256)
            || s.startup_timeout_seconds > 120
            || s.timeout_seconds > 900
            || s.args.len() > 1024
            || s.headers.len() + s.env.len() > 128
        {
            return Err(Error::Config);
        }
        let mut redact = Redactor::default();
        let target = if !s.url.is_empty() {
            if !matches!(s.kind.as_str(), "" | "streamable-http" | "http")
                || !s.command.is_empty()
                || !s.args.is_empty()
                || !s.env.is_empty()
                || !s.cwd.as_os_str().is_empty()
                || s.url.contains("$\x7b")
            {
                return Err(Error::Config);
            }
            let url = Url::parse(&s.url).map_err(|_| Error::Config)?;
            let local = url.host_str().is_some_and(|s| {
                s == "localhost"
                    || s.trim_matches(['[', ']'])
                        .parse::<std::net::IpAddr>()
                        .is_ok_and(|ip| ip.is_loopback())
            });
            if url.host().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.fragment().is_some()
                || url.query().is_some()
                || !(url.scheme() == "https" || local && url.scheme() == "http")
            {
                return Err(Error::Denied);
            }
            let mut headers = HeaderMap::new();
            for (key, value) in s.headers {
                let key = HeaderName::from_bytes(key.as_bytes()).map_err(|_| Error::Config)?;
                if headers.contains_key(&key)
                    || ["mcp-", "proxy-", "content-"]
                        .iter()
                        .any(|p| key.as_str().starts_with(p))
                    || matches!(
                        key.as_str(),
                        "host"
                            | "connection"
                            | "upgrade"
                            | "te"
                            | "transfer-encoding"
                            | "trailer"
                            | "accept"
                            | "accept-encoding"
                            | "origin"
                            | "expect"
                            | "last-event-id"
                            | "idempotency-key"
                            | "x-idempotency-key"
                    )
                {
                    return Err(Error::Denied);
                }
                let value = expand(&value, &mut redact, grant, managed)?;
                redact.0.push(value.clone());
                let mut header = HeaderValue::from_str(&value).map_err(|_| Error::Config)?;
                header.set_sensitive(true);
                headers.insert(key, header);
            }
            let client = tuka_host::proxy::Pool::new(local, move || {
                Client::builder()
                    .default_headers(headers.clone())
                    .redirect(reqwest::redirect::Policy::none())
                    .retry(reqwest::retry::never())
            });
            Target::Http { url, client }
        } else {
            if !matches!(s.kind.as_str(), "" | "stdio")
                || !s.headers.is_empty()
                || !s.cwd.is_absolute()
                || (!managed && !s.cwd.is_dir())
                || !Path::new(&s.command).is_absolute()
                || (!managed && !Path::new(&s.command).is_file())
                || s.args
                    .iter()
                    .chain([&s.command])
                    .any(|v| v.contains("$\x7b") || v.contains(['\0', '\r', '\n']))
            {
                return Err(Error::Config);
            }
            let mut seen = BTreeSet::new();
            for (key, value) in &mut s.env {
                if key.is_empty()
                    || key.as_bytes()[0].is_ascii_digit()
                    || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    || !seen.insert(key.to_ascii_lowercase())
                {
                    return Err(Error::Config);
                }
                *value = expand(value, &mut redact, grant, managed)?;
                redact.0.push(value.clone());
            }
            Target::Stdio {
                command: s.command.into(),
                args: s.args,
                cwd: s.cwd,
                env: s.env,
            }
        };
        let tokens = redact
            .0
            .iter()
            .filter_map(|s| s.split_once(' '))
            .filter(|(k, _)| k.eq_ignore_ascii_case("bearer"))
            .map(|(_, v)| v.to_owned())
            .collect::<Vec<_>>();
        redact.0.extend(tokens);
        redact.0.retain(|v| !v.is_empty());
        redact.0.sort_by_key(|v| std::cmp::Reverse(v.len()));
        redact.0.dedup();
        let seconds = |s, default| Duration::from_secs(if s == 0 { default } else { s });

        Ok(Arc::new(Server {
            id,
            target,
            redact,
            disabled: s.disabled_tools,
            start: seconds(s.startup_timeout_seconds, 15),
            timeout: seconds(s.timeout_seconds, 60),
            catalog: Default::default(),
            serial: Default::default(),
            retired: Default::default(),
            slots: Default::default(),
        }))
    }
}
