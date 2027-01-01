use crate::{api::client::ApiClient, sidecar::DaemonEndpoint, ssh_tunnel::Tunnel, target_secrets};
use anyhow::{Result, ensure};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(6);
pub const COLD_RELAY_PROBE_TIMEOUT: Duration = Duration::from_secs(8);
const SSH_PROBE_TUNNEL_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetHealthStatus {
    Checking,
    Online,
    Offline,
    AuthError,
    NeedsAuth,
    Disconnected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetHealth {
    pub target_key: String,
    pub status: TargetHealthStatus,
    pub latency_ms: Option<u64>,
    pub error: Option<String>,
}

pub fn local_health_key(base_url: &str) -> String {
    format!("local|{base_url}")
}
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub enum Transport {
    Direct(String),
    Ssh {
        host: String,
        port: Option<u16>,
        service: u16,
    },
}
impl Transport {
    pub fn is_relay(&self) -> bool {
        matches!(self, Transport::Direct(url) if crate::relay_transport::pin(url).is_ok())
    }
}
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundPolicy {
    Disconnect,
    #[default]
    Smart,
    Always,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub transport: Transport,
    #[serde(default)]
    pub background: BackgroundPolicy,
    #[serde(default)]
    pub expected: String,
}
#[derive(Default, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Capabilities {
    pub instance_id: String,
    pub boot_id: String,
    pub mode: String,
    pub platform: String,
    pub version: String,
    pub features: std::collections::HashMap<String, bool>,
    pub permissions: std::collections::HashMap<String, bool>,
}
impl Capabilities {
    pub fn can(&self, key: &str) -> bool {
        self.permissions.get(key) == Some(&true)
    }
    // Older desktop targets only had a LAN listener for direct management.
    // For headless, the primary credential must never be treated as a LAN token.
    pub fn can_manage_lan_token(&self, permission: &str) -> bool {
        self.can("manageRemoteAccess")
            && self
                .permissions
                .get(permission)
                .copied()
                .unwrap_or(self.mode == "desktop")
    }
}
#[derive(Default, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DirectoryPage {
    pub fallback: bool,
    pub breadcrumbs: Vec<Entry>,
    pub home: String,
    pub current: String,
    pub parent: String,
    pub roots: Vec<String>,
    pub entries: Vec<Entry>,
    pub next_cursor: String,
}
#[derive(Clone, Deserialize)]
pub struct Entry {
    pub name: String,
    pub path: String,
}

pub fn normalize(raw: &str) -> Result<String> {
    let raw = raw.trim();
    ensure!(
        !raw.is_empty()
            && !raw.contains(['\\', '?', '#'])
            && !raw
                .split('/')
                .any(|s| s == ".." || s == "." || s.to_ascii_lowercase().contains("%2e")),
        "实例地址无效"
    );
    let rest = raw.split_once("://").map_or(raw, |(_, s)| s);
    let lower = rest.to_ascii_lowercase();
    ensure!(
        !rest.starts_with('/')
            && !rest.contains("//")
            && !raw.chars().any(char::is_control)
            && !["%2f", "%5c", "%25", "%00"]
                .iter()
                .any(|p| lower.contains(p)),
        "地址路径不明确"
    );
    let parsed = Url::parse(&if raw.contains("://") {
        raw.to_string()
    } else {
        format!("https://{raw}")
    })?;
    ensure!(
        matches!(parsed.scheme(), "http" | "https")
            && parsed.has_host()
            && parsed.username().is_empty()
            && parsed.password().is_none(),
        "请输入不含账号密码的 HTTP(S) 地址"
    );
    let mut v = parsed.as_str().trim_end_matches('/');
    for suffix in ["/api/chat", "/api", "/healthz"] {
        if let Some(base) = v.strip_suffix(suffix) {
            v = base;
            break;
        }
    }
    Ok(v.trim_end_matches('/').to_owned())
}
pub fn pairing(raw: &str) -> Result<(String, String, String)> {
    let url = Url::parse(raw.trim())?;
    ensure!(
        url.scheme() == "tuka"
            && url.host_str() == Some("connect")
            && url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none()
            && url.fragment().is_none()
            && matches!(url.path(), "" | "/"),
        "无效的配对链接"
    );
    let one = |key: &str| url.query_pairs().filter(|(k, _)| k == key).count();
    ensure!(one("v") <= 1, "重复的配对版本");
    let param = |key: &str| {
        url.query_pairs()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.into_owned())
            .unwrap_or_default()
    };
    if param("v") == "3" {
        ensure!(
            one("url") == 1 && one("pair") == 1 && one("token") == 0,
            "配对地址无效"
        );
        let base = normalize(&param("url"))?;
        let pin = crate::relay_transport::pin(&base)?;
        let pair = param("pair");
        ensure!(
            base == param("url")
                && pair.len() == 64
                && pair
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "配对码无效"
        );
        return Ok((
            param("name"),
            base,
            format!("t3.{pin}.{pair}.{}{}", id(), id()),
        ));
    }
    ensure!(
        matches!(param("v").as_str(), "" | "1")
            && one("pair") == 0
            && !crate::relay_transport::is_credential(param("token").trim()),
        "不支持的配对版本"
    );
    for key in ["url", "token"] {
        ensure!(
            url.query_pairs().filter(|(k, _)| k == key).count() == 1,
            "配对链接缺少或重复字段"
        )
    }
    ensure!(
        url.query_pairs()
            .any(|(k, v)| k == "token" && !v.trim().is_empty()),
        "配对链接缺少 Token"
    );
    Ok((param("name"), normalize(&param("url"))?, param("token")))
}
fn file() -> PathBuf {
    crate::instance::resolve_data_dir().join("desktop-targets.json")
}
#[derive(Serialize, Deserialize)]
struct Registry {
    version: u8,
    targets: Vec<Profile>,
}
pub fn read() -> Result<Vec<Profile>> {
    let path = file();
    if !path.exists() {
        return Ok(vec![]);
    }
    let data: Registry = serde_json::from_slice(&std::fs::read(path)?)?;
    ensure!(data.version == 1, "实例列表版本不兼容");
    for p in &data.targets {
        ensure!(
            p.id.len() == 32 && p.id.bytes().all(|c| c.is_ascii_hexdigit()),
            "无效实例 ID"
        );
        if let Transport::Direct(url) = &p.transport {
            ensure!(&normalize(url)? == url, "实例地址无效");
        }
    }
    Ok(data.targets)
}
pub fn save(profiles: &[Profile]) -> Result<()> {
    let path = file();
    std::fs::create_dir_all(path.parent().unwrap())?;
    let tmp = path.with_extension("tmp");
    std::fs::write(
        &tmp,
        serde_json::to_vec_pretty(&Registry {
            version: 1,
            targets: profiles.to_vec(),
        })?,
    )?;
    std::fs::rename(tmp, path)?;
    Ok(())
}
pub fn id() -> String {
    format!("{:032x}", rand::random::<u128>())
}
impl Profile {
    pub fn credential_key(&self) -> String {
        use sha2::{Digest, Sha256};
        format!(
            "{}-{:x}",
            self.id,
            Sha256::digest(serde_json::to_vec(&self.transport).expect("serializable transport"))
        )
    }
    pub fn health_key(&self) -> String {
        format!("{}|{}", self.credential_key(), self.expected)
    }
    pub fn label(&self) -> String {
        format!(
            "{} · {}",
            self.name,
            match &self.transport {
                Transport::Ssh { .. } => "SSH",
                t if t.is_relay() => "加密中继",
                Transport::Direct(_) => "直连",
            }
        )
    }
    pub fn prefs(&self) -> PathBuf {
        crate::instance::resolve_data_dir()
            .join("instances")
            .join(&self.id)
            .join("ui.json")
    }
    pub async fn dial(&self) -> Result<(String, Option<Tunnel>)> {
        match &self.transport {
            Transport::Direct(base) => Ok((normalize(base)?, None)),
            Transport::Ssh {
                host,
                port,
                service,
            } => {
                let (t, url) = Tunnel::start(host, *port, *service).await?;
                Ok((url, Some(t)))
            }
        }
    }
    pub async fn connect(&self, mut token: String) -> Result<ApiClient> {
        let from_store = token.is_empty();
        if from_store {
            let key = self.credential_key();
            let missing_msg = if self.transport.is_relay() {
                "未找到已保存的配对凭据，请编辑实例并重新配对"
            } else {
                "请编辑实例，重新填写 Token"
            };
            token = tokio::task::spawn_blocking(move || target_secrets::load(&key))
                .await?
                .map_err(|e| {
                    let message = target_secrets::load_message(&e, missing_msg);
                    e.context(message)
                })?;
        }
        ensure!(
            !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()),
            "实例 Token 无效"
        );
        let (base_url, tunnel) = self.dial().await?;
        let relay = if crate::relay_transport::is_credential(&token) {
            ensure!(
                matches!(self.transport, Transport::Direct(_)),
                "加密中继仅支持 HTTPS"
            );
            Some(crate::relay_transport::Relay::open(&base_url, &token).await?)
        } else {
            None
        };
        let mut api = ApiClient::new(DaemonEndpoint {
            base_url,
            token,
            data_dir: String::new(),
            managed: false,
        });
        api.remote = Some(Arc::new(Remote {
            relay,
            remembered: from_store.into(),
            closed: Default::default(),
            close: Default::default(),
            events: tokio::sync::broadcast::channel(128).0,
            workspace: Default::default(),
            retry: Default::default(),
            callback: Default::default(),
            wake: Default::default(),
            pool: Default::default(),
            dial_lock: Default::default(),
            profile: self.clone(),
            tunnel: tokio::sync::Mutex::new(tunnel),
            caps: Default::default(),
            generation: Default::default(),
            online: Default::default(),
        }));
        api.validate_target().await?;
        Ok(api)
    }

    /// Lightweight read-only probe against `/api/chat/capabilities` for disconnected profiles.
    /// When `allow_ssh_dial` is false, SSH profiles return `Disconnected` without spawning `ssh`.
    pub async fn probe_health(&self, timeout: Duration, allow_ssh_dial: bool) -> TargetHealth {
        let target_key = self.health_key();
        if matches!(self.transport, Transport::Ssh { .. }) && !allow_ssh_dial {
            return TargetHealth {
                target_key,
                status: TargetHealthStatus::Disconnected,
                latency_ms: None,
                error: None,
            };
        }
        let is_relay = self.transport.is_relay();
        let key = self.credential_key();
        let token = match tokio::task::spawn_blocking(move || target_secrets::load_for_probe(&key))
            .await
        {
            Ok(Ok(token)) if !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()) => {
                token
            }
            failure => {
                let missing = if is_relay {
                    "未找到已保存的配对凭据，请编辑实例并重新配对"
                } else {
                    "未保存凭据，请编辑实例重新填写 Token"
                };
                let message = match failure {
                    Ok(Err(error)) => target_secrets::load_message(&error, missing),
                    _ => missing,
                };
                return TargetHealth {
                    target_key,
                    status: TargetHealthStatus::NeedsAuth,
                    latency_ms: None,
                    error: Some(message.into()),
                };
            }
        };
        self.probe_health_with_token(token, timeout, allow_ssh_dial)
            .await
    }

    pub async fn probe_health_with_token(
        &self,
        token: String,
        timeout: Duration,
        allow_ssh_dial: bool,
    ) -> TargetHealth {
        let target_key = self.health_key();
        if matches!(self.transport, Transport::Ssh { .. }) && !allow_ssh_dial {
            return TargetHealth {
                target_key,
                status: TargetHealthStatus::Disconnected,
                latency_ms: None,
                error: None,
            };
        }
        if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return TargetHealth {
                target_key,
                status: TargetHealthStatus::NeedsAuth,
                latency_ms: None,
                error: Some("实例 Token 无效".into()),
            };
        }

        match &self.transport {
            Transport::Direct(raw_base) => {
                let base_url = match normalize(raw_base) {
                    Ok(url) => url,
                    Err(err) => {
                        return TargetHealth {
                            target_key,
                            status: TargetHealthStatus::Offline,
                            latency_ms: None,
                            error: Some(err.to_string()),
                        };
                    }
                };
                if crate::relay_transport::is_credential(&token) {
                    let relay = match crate::relay_transport::Relay::open(&base_url, &token).await {
                        Ok(relay) => relay,
                        Err(err) => {
                            return TargetHealth {
                                target_key,
                                status: TargetHealthStatus::Offline,
                                latency_ms: None,
                                error: Some(err.to_string()),
                            };
                        }
                    };
                    let url = format!("{}/api/chat/capabilities", relay.origin);
                    let started = Instant::now();
                    let send = relay
                        .http
                        .get(url)
                        .header("X-Tuka-Client", "Desktop")
                        .bearer_auth(&token)
                        .timeout(timeout)
                        .send();
                    match tokio::time::timeout(timeout, send).await {
                        Ok(Ok(resp)) => {
                            crate::api::client::connection::parse_probe_response(
                                target_key,
                                resp,
                                started,
                                true,
                                &self.expected,
                            )
                            .await
                        }
                        Ok(Err(err)) => TargetHealth {
                            target_key,
                            status: TargetHealthStatus::Offline,
                            latency_ms: None,
                            error: Some(
                                crate::api::client::connection::format_probe_transport_error(
                                    &err, true, false,
                                ),
                            ),
                        },
                        Err(_) => TargetHealth {
                            target_key,
                            status: TargetHealthStatus::Offline,
                            latency_ms: None,
                            error: Some("实例响应超时".into()),
                        },
                    }
                } else {
                    static PROBE_POOL: LazyLock<crate::system_proxy::DynamicClient> =
                        LazyLock::new(Default::default);
                    let url = format!("{base_url}/api/chat/capabilities");
                    let http = match PROBE_POOL
                        .get(&url, || {
                            Client::builder()
                                .redirect(reqwest::redirect::Policy::none())
                                .connect_timeout(Duration::from_secs(5))
                                .read_timeout(Duration::from_secs(10))
                        })
                        .await
                    {
                        Ok(http) => http,
                        Err(err) => {
                            return TargetHealth {
                                target_key,
                                status: TargetHealthStatus::Offline,
                                latency_ms: None,
                                error: Some(err.to_string()),
                            };
                        }
                    };
                    let started = Instant::now();
                    match http
                        .get(&url)
                        .bearer_auth(&token)
                        .timeout(timeout)
                        .send()
                        .await
                    {
                        Ok(resp) => {
                            crate::api::client::connection::parse_probe_response(
                                target_key,
                                resp,
                                started,
                                false,
                                &self.expected,
                            )
                            .await
                        }
                        Err(err) => TargetHealth {
                            target_key,
                            status: TargetHealthStatus::Offline,
                            latency_ms: None,
                            error: Some(
                                crate::api::client::connection::format_probe_transport_error(
                                    &err, false, false,
                                ),
                            ),
                        },
                    }
                }
            }
            Transport::Ssh {
                host,
                port,
                service,
            } => {
                let (_tunnel, local_url) = match tokio::time::timeout(
                    SSH_PROBE_TUNNEL_TIMEOUT,
                    Tunnel::start(host, *port, *service),
                )
                .await
                {
                    Ok(Ok(pair)) => pair,
                    Ok(Err(err)) => {
                        return TargetHealth {
                            target_key,
                            status: TargetHealthStatus::Offline,
                            latency_ms: None,
                            error: Some(err.to_string()),
                        };
                    }
                    Err(_) => {
                        return TargetHealth {
                            target_key,
                            status: TargetHealthStatus::Offline,
                            latency_ms: None,
                            error: Some("SSH 转发建立超时".into()),
                        };
                    }
                };
                static LOOPBACK_PROBE: LazyLock<Client> = LazyLock::new(|| {
                    Client::builder()
                        .no_proxy()
                        .redirect(reqwest::redirect::Policy::none())
                        .connect_timeout(Duration::from_secs(5))
                        .build()
                        .unwrap()
                });
                let url = format!("{local_url}/api/chat/capabilities");
                let started = Instant::now();
                match LOOPBACK_PROBE
                    .get(&url)
                    .bearer_auth(&token)
                    .timeout(timeout)
                    .send()
                    .await
                {
                    Ok(resp) => {
                        crate::api::client::connection::parse_probe_response(
                            target_key,
                            resp,
                            started,
                            false,
                            &self.expected,
                        )
                        .await
                    }
                    Err(err) => TargetHealth {
                        target_key,
                        status: TargetHealthStatus::Offline,
                        latency_ms: None,
                        error: Some(
                            crate::api::client::connection::format_probe_transport_error(
                                &err, false, true,
                            ),
                        ),
                    },
                }
            }
        }
    }
}
pub struct Remote {
    pub relay: Option<crate::relay_transport::Relay>,
    pub remembered: std::sync::atomic::AtomicBool,
    pub closed: std::sync::atomic::AtomicBool,
    pub close: tokio::sync::Notify,
    pub events: tokio::sync::broadcast::Sender<crate::api::types::GlobalEvent>,
    pub workspace: std::sync::RwLock<(String, String)>,
    pub retry: tokio::sync::Notify,
    pub callback: std::sync::Mutex<Option<tokio::task::AbortHandle>>,
    pub wake: tokio::sync::Notify,
    pub pool: crate::system_proxy::DynamicClient,
    pub dial_lock: tokio::sync::Mutex<()>,
    pub profile: Profile,
    pub tunnel: tokio::sync::Mutex<Option<Tunnel>>,
    pub caps: std::sync::RwLock<Capabilities>,
    pub generation: std::sync::atomic::AtomicU64,
    pub online: std::sync::atomic::AtomicBool,
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lan_token_permissions_fail_closed_except_for_legacy_desktop() {
        let mut caps = Capabilities::default();
        caps.mode = "desktop".into();
        assert!(!caps.can_manage_lan_token("shareLan"));
        caps.permissions.insert("manageRemoteAccess".into(), true);
        assert!(caps.can_manage_lan_token("rotateRemoteToken"));
        caps.permissions.insert("shareLan".into(), false);
        assert!(!caps.can_manage_lan_token("shareLan"));
        caps.mode = "headless".into();
        assert!(!caps.can_manage_lan_token("rotateRemoteToken"));
        caps.permissions.insert("rotateRemoteToken".into(), true);
        assert!(caps.can_manage_lan_token("rotateRemoteToken"));
        assert!(!caps.can_manage_lan_token("shareLan"));
    }
    #[test]
    fn legacy_profile_is_smart_and_policy_does_not_change_credentials() {
        let mut profile: Profile = serde_json::from_str(
            r#"{"id":"abc","name":"test","transport":{"Direct":"https://example.org"}}"#,
        )
        .unwrap();
        assert_eq!(profile.background, BackgroundPolicy::Smart);
        let key = profile.credential_key();
        for policy in [
            BackgroundPolicy::Always,
            BackgroundPolicy::Disconnect,
            BackgroundPolicy::Smart,
        ] {
            profile.background = policy;
            let saved = serde_json::to_vec(&profile).unwrap();
            let restored: Profile = serde_json::from_slice(&saved).unwrap();
            assert_eq!(restored.background, policy);
            assert_eq!(restored.credential_key(), key);
        }
    }

    #[test]
    fn parse_routes() {
        assert_eq!(
            normalize("host/workspaces/example/api/chat/").unwrap(),
            "https://host/workspaces/example"
        );
        assert!(normalize("https://user:pass@host").is_err());
        assert!(normalize("ssh://host").is_err());
        assert_eq!(
            pairing("tuka://connect?url=https%3A%2F%2Fexample.org%2Fworkspaces%2Ffoo&name=dev&token=sample")
                .unwrap()
                .1,
            "https://example.org/workspaces/foo"
        );
        assert!(!crate::ssh_tunnel::valid_host("-oProxyCommand=x"));
        assert!(crate::ssh_tunnel::valid_host("user@windows"));
    }
}

#[cfg(test)]
#[test]
fn reject_ambiguous_targets() {
    for raw in [
        "https://site/%2e%2e",
        "site/a%2fb",
        "site//a",
        "site/a?token=x",
        "ftp://site",
        "https://site/%255c",
    ] {
        assert!(normalize(raw).is_err());
    }
    for raw in [
        "tuka://connect?url=a&url=b&token=x",
        "tuka://connect?url=a&token=x&token=y",
        "tuka://connect?url=a&token=",
        "tuka://connect?url=a",
    ] {
        assert!(pairing(raw).is_err());
    }
    let mut a = Profile {
        id: id(),
        name: "lab".into(),
        transport: Transport::Direct("https://site".into()),
        background: Default::default(),
        expected: String::new(),
    };
    let key = a.credential_key();
    a.name = "new name".into();
    assert_eq!(key, a.credential_key());
    a.transport = Transport::Direct("https://site/workspaces/b".into());
    assert_ne!(key, a.credential_key());
}
