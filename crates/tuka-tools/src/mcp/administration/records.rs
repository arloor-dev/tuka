use super::*;
use regex::Regex;
use std::sync::LazyLock;
static REFERENCE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\$\{env:([A-Za-z_][A-Za-z0-9_]*)\}").unwrap());
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    pub config: Spec,
    pub revision: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub trust: String,
    pub enabled: bool,
}
#[derive(Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct File {
    pub schema_version: u32,
    pub servers: BTreeMap<String, Record>,
}
pub(super) fn write(path: &Path, data: &impl Serialize) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().ok_or(Error::Storage)?)
        .map_err(|_| Error::Storage)?;
    serde_json::to_writer_pretty(&mut file, data).map_err(|_| Error::Storage)?;
    if file.as_file().metadata().map_err(|_| Error::Storage)?.len() > 8 << 20 {
        return Err(Error::Input);
    }
    file.as_file().sync_all().map_err(|_| Error::Storage)?;
    file.persist(path).map_err(|_| Error::Storage)?;
    Ok(())
}
pub(super) fn revision() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}
impl File {
    pub fn read(dir: &Path) -> Result<Self> {
        let path = dir.join("mcp.json");
        match std::fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self {
                    schema_version: 1,
                    servers: Default::default(),
                });
            }
            Ok(m) if m.is_file() && m.len() <= 8 << 20 => {}
            _ => return Err(Error::Storage),
        }
        let bytes = std::fs::read(path).map_err(|_| Error::Storage)?;
        let mut file: File = decode(&bytes).map_err(|_| Error::Storage)?;
        if file.schema_version != 1 {
            return Err(Error::Storage);
        }
        for (id, r) in &mut file.servers {
            r.config.validate(id, dir).map_err(|_| Error::Storage)?;
            if r.revision.is_empty()
                || (!r.trust.is_empty() && r.trust != r.config.binding()?)
                || r.enabled && r.trust.is_empty()
            {
                return Err(Error::Storage);
            }
        }
        Ok(file)
    }
}
impl Spec {
    pub(super) fn references(&self) -> Vec<String> {
        self.env
            .iter()
            .chain(&self.headers)
            .filter(|(_, v)| REFERENCE.is_match(v))
            .map(|(k, _)| k.clone())
            .collect()
    }
    // Preserve the Go struct field order, sorted map keys and HTML escaping.
    // Timeouts and disabled tools are excluded from the trust binding.
    pub(super) fn binding(&self) -> Result<String> {
        let mut stripped = self.clone();
        stripped.disabled_tools.clear();
        stripped.startup_timeout_seconds = 0;
        stripped.timeout_seconds = 0;
        let raw = serde_json::to_string(&stripped)
            .map_err(|_| Error::Config)?
            .replace('&', r"\u0026")
            .replace('<', r"\u003c")
            .replace('>', r"\u003e")
            .replace('\u{2028}', r"\u2028")
            .replace('\u{2029}', r"\u2029");
        Ok(format!("{:x}", Sha256::digest(raw)))
    }
    pub(super) fn validate(&mut self, id: &str, dir: &Path) -> Result<()> {
        if matches!(id, "." | "..")
            || self.timeout_seconds > 600
            || self
                .headers
                .keys()
                .chain(self.env.keys())
                .any(|k| k.len() > 128)
        {
            return Err(Error::Input);
        }
        if self.kind.is_empty() {
            self.kind = if self.url.is_empty() { "stdio" } else { "http" }.into()
        }
        if self.kind == "streamable-http" {
            self.kind = "http".into()
        }
        if self.kind == "stdio"
            && (self.command.trim().is_empty()
                || !self.cwd.as_os_str().is_empty() && !self.cwd.is_absolute()
                || self.cwd.to_string_lossy().contains(['\r', '\n', '\0'])
                || self.cwd.to_string_lossy().contains("$\x7b"))
        {
            return Err(Error::Input);
        }
        // Never resolve credentials or start processes while importing.
        let mut probe = self.clone();
        for value in probe.env.values_mut().chain(probe.headers.values_mut()) {
            *value = REFERENCE.replace_all(value, "value").into_owned();
            if value.contains("$\x7b") {
                return Err(Error::Input);
            }
        }
        if probe.kind == "stdio" {
            if probe.command.contains(['\0', '\r', '\n']) || probe.command.contains("$\x7b") {
                return Err(Error::Input);
            }
            probe.command = dir.join("mcp-validation").to_string_lossy().into_owned();
            if probe.cwd.as_os_str().is_empty() {
                probe.cwd = dir.to_owned()
            }
        }
        probe
            .compile(id.to_owned(), &mut Sha256::new(), true)
            .map_err(|_| Error::Input)?;
        Ok(())
    }
    pub(super) fn resolve(&self, id: &str, dir: &Path) -> Result<(Arc<Server>, [u8; 32])> {
        let mut s = self.clone();
        if s.kind == "stdio" {
            let path = crate::hostenv::executable(&s.command).ok_or(Error::Config)?;
            s.command = path.to_string_lossy().into_owned();
            #[cfg(windows)]
            if !s.command.to_ascii_lowercase().ends_with(".exe") {
                if !path
                    .file_name()
                    .is_some_and(|f| f.eq_ignore_ascii_case("npx.cmd"))
                {
                    return Err(Error::Config);
                }
                let folder = path.parent().ok_or(Error::Config)?;
                let node = folder.join("node.exe");
                let js = folder.join("node_modules/npm/bin/npx-cli.js");
                if !node.is_file() || !js.is_file() {
                    return Err(Error::Config);
                }
                s.command = node.to_string_lossy().into_owned();
                s.args.insert(0, js.to_string_lossy().into_owned());
            }
            if s.cwd.as_os_str().is_empty() {
                s.cwd = dir.join("mcp-work");
                if !s.cwd.exists() {
                    let mut builder = std::fs::DirBuilder::new();
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::DirBuilderExt;
                        builder.mode(0o700);
                    }
                    builder.create(&s.cwd).map_err(|_| Error::Storage)?
                }
                if !std::fs::symlink_metadata(&s.cwd).is_ok_and(|m| m.is_dir()) {
                    return Err(Error::Storage);
                }
            }
        }
        let mut digest = Sha256::new();
        digest.update(s.binding()?);
        let server = s.compile(id.into(), &mut digest, true)?;
        Ok((server, digest.finalize().into()))
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Import {
    pub mcp_servers: BTreeMap<String, Value>,
    #[serde(default)]
    pub revisions: BTreeMap<String, String>,
}
pub(super) fn merge(
    id: &str,
    dir: &Path,
    mut patch: Value,
    previous: Option<&Record>,
) -> Result<Record> {
    let blank = Record::default();
    let old = previous.unwrap_or(&blank);
    let obj = patch.as_object_mut().ok_or(Error::Input)?;
    if obj.values().any(Value::is_null) {
        return Err(Error::Input);
    }
    if obj
        .get("disabledTools")
        .and_then(Value::as_array)
        .is_some_and(|a| a.len() > 1000)
    {
        return Err(Error::Input);
    }
    let keep_args = obj
        .remove("keepArgs")
        .map(|v| v.as_bool().ok_or(Error::Input))
        .transpose()?
        .unwrap_or_default();
    if keep_args && obj.contains_key("args") {
        return Err(Error::Input);
    }
    let keys = |v: Option<Value>| {
        serde_json::from_value::<Vec<String>>(v.unwrap_or_else(|| json!([])))
            .map_err(|_| Error::Input)
    };
    let env = keys(obj.remove("keepEnv"))?;
    let headers = keys(obj.remove("keepHeaders"))?;
    let http = obj.get("url").is_some_and(|v| v != "");
    if http && (obj.contains_key("args") || obj.contains_key("env"))
        || !http && obj.contains_key("headers")
    {
        return Err(Error::Input);
    }
    let mut cfg: Spec = serde_json::from_value(patch).map_err(|_| Error::Input)?;
    cfg.enabled = false;
    if keep_args {
        cfg.args = old.config.args.clone()
    }
    for (keys, from, to) in [
        (env, &old.config.env, &mut cfg.env),
        (headers, &old.config.headers, &mut cfg.headers),
    ] {
        for k in keys {
            let value = from.get(&k).ok_or(Error::Input)?.clone();
            if to.insert(k, value).is_some() {
                return Err(Error::Input);
            }
        }
    }
    cfg.validate(id, dir)?;
    let trust = if cfg.binding()? == old.trust {
        old.trust.clone()
    } else {
        String::new()
    };
    Ok(Record {
        config: cfg,
        revision: revision(),
        trust,
        enabled: false,
    })
}
