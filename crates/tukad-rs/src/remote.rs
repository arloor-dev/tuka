//! Out-of-process clients use a different credential, lifetime and permission
//! boundary from the process owner's inherited local pipe.
use super::*;
mod devices;
use crate::settings::Settings;
use std::{path::Path, sync::RwLock};
use tokio::net::TcpListener;

pub(crate) const DEFAULT_ADDR: &str = "127.0.0.1:18789";

#[derive(Clone)]
pub(crate) struct Lease {
    pub id: [u8; 16],
    pub cancel: CancellationToken,
}
impl Lease {
    fn new() -> Self {
        Self {
            id: Uuid::new_v4().into_bytes(),
            cancel: CancellationToken::new(),
        }
    }
}
struct Auth {
    hash: Option<[u8; 32]>,
    lease: Lease,
    origins: Vec<String>,
}
struct Bound {
    addr: String,
    stop: CancellationToken,
}
pub(crate) struct Remote {
    pub(crate) primary: Option<Lease>,
    auth: RwLock<Auth>,
    devices: Mutex<devices::Devices>,
    pub(crate) status: RwLock<Value>,
    pub(crate) tunnel: Mutex<Option<tunnel::Running>>,
    bound: tokio::sync::Mutex<Option<Bound>>,
}

pub(crate) fn token() -> Result<String> {
    let mut random = [0u8; 32];
    getrandom::fill(&mut random).map_err(|_| Error::Storage)?;
    Ok(random.iter().map(|x| format!("{x:02x}")).collect())
}
pub(crate) fn masked(raw: &str) -> String {
    let raw = raw.trim();
    if raw.is_empty() {
        return String::new();
    }
    if raw.len() <= 7 || !raw.is_char_boundary(3) || !raw.is_char_boundary(raw.len() - 4) {
        return "••••••".into();
    }
    format!("{}••••{}", &raw[..3], &raw[raw.len() - 4..])
}

pub(crate) fn instance(dir: &Path, prior: Option<&str>) -> Result<String> {
    let path = dir.join("instance-id");
    match path.symlink_metadata() {
        Ok(m) if m.is_file() && m.len() < 1024 => {
            let raw = std::fs::read_to_string(path).map_err(|_| Error::Storage)?;
            Ok(Uuid::parse_str(raw.trim())
                .map_err(|_| Error::Config)?
                .to_string())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            use std::io::Write;
            let id = prior
                .map(String::from)
                .unwrap_or_else(|| Uuid::new_v4().to_string());
            let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|_| Error::Storage)?;
            file.write_all(id.as_bytes())
                .and_then(|_| file.as_file().sync_all())
                .map_err(|_| Error::Storage)?;
            file.persist_noclobber(path).map_err(|_| Error::Storage)?;
            Ok(id)
        }
        _ => Err(Error::Denied),
    }
}

pub(crate) fn addr(c: &Value) -> &str {
    c["addr"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_ADDR)
}
pub(crate) fn field<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default().trim()
}
pub(crate) fn safe_addr(raw: &str) -> bool {
    let Some((host, port)) = raw.rsplit_once(':') else {
        return false;
    };
    port.parse::<u16>().is_ok()
        && (host.is_empty()
            || (!host.contains(['@', '/', '?', '#', '\\']) && url::Host::parse(host).is_ok()))
}
pub(crate) fn public_base(c: &Value) -> &str {
    let raw = field(c, "publicBaseUrl");
    if url::Url::parse(raw).is_ok_and(|u| {
        matches!(u.scheme(), "http" | "https")
            && u.host().is_some()
            && u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none()
    }) {
        raw
    } else {
        ""
    }
}
fn origins(c: &Value) -> Vec<String> {
    c["allowedOrigins"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|s| s.trim().trim_end_matches('/'))
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}
pub(crate) fn view(c: &Value) -> Value {
    let key = field(c, "token");
    let t = &c["tunnel"];
    let access = field(t, "accessToken");
    let pin = tunnel::display_pin(t);
    let relay = tunnel::relay_url(t);
    let relay_base = if !relay.is_empty() && !pin.is_empty() {
        tunnel::public(&relay, pin)
    } else {
        String::new()
    };
    json!({"enabled":c["enabled"]==true,"addr":if safe_addr(addr(c)){addr(c)}else{""},"hasToken":!key.is_empty(),"tokenMasked":masked(key),
        "publicBaseUrl":public_base(c),"allowedOrigins":origins(c),
        "allowRemoteTerminal":c["allowRemoteTerminal"]!=false,
        "tunnel":{"enabled":t["enabled"]==true,"relayUrl":relay,"instanceId":pin,
            "publicBaseUrl":relay_base,"hasAccessToken":!access.is_empty(),"accessTokenMasked":masked(access)}})
}
impl Remote {
    pub fn new(primary: Option<(&str, &str)>) -> Self {
        // The headless primary listener has a bearer credential, but no
        // Desktop management authority. Scope queued work to that instance
        // and credential across restarts, independently of LAN rotation.
        let primary = primary.map(|(instance, token)| {
            let mut hash = Sha256::new();
            hash.update(b"tukad/headless/v1\0");
            hash.update(instance.as_bytes());
            hash.update([0]);
            hash.update(token.as_bytes());
            let mut lease = Lease::new();
            lease.id.copy_from_slice(&hash.finalize()[..16]);
            lease
        });
        Self {
            primary,
            devices: Default::default(),
            auth: RwLock::new(Auth {
                hash: None,
                lease: Lease::new(),
                origins: vec![],
            }),
            tunnel: Default::default(),
            status: RwLock::new(
                json!({"state":"disabled","enabled":false,"addr":DEFAULT_ADDR,"tunnel":{"state":"disabled"}}),
            ),
            bound: Default::default(),
        }
    }
    pub fn status(&self) -> Value {
        self.status.read().unwrap().clone()
    }
    pub fn credential(&self) -> Option<([u8; 32], Lease)> {
        let a = self.auth.read().unwrap();
        Some((a.hash?, a.lease.clone()))
    }
    pub fn revoke(&self) {
        if let Some(primary) = &self.primary {
            primary.cancel.cancel()
        }
        let a = self.auth.read().unwrap();
        a.lease.cancel.cancel();
        self.devices.lock().unwrap().stop()
    }
    pub fn active(&self, id: [u8; 16]) -> Option<CancellationToken> {
        if let Some(p) = &self.primary
            && p.id == id
        {
            return (!p.cancel.is_cancelled()).then(|| p.cancel.child_token());
        }
        let a = self.auth.read().unwrap();
        (a.hash.is_some() && id == a.lease.id && !a.lease.cancel.is_cancelled())
            .then(|| a.lease.cancel.child_token())
            .or_else(|| self.devices.lock().ok()?.active(id))
    }
    pub fn allowed(&self, origin: &str) -> bool {
        let origin = origin.trim().trim_end_matches('/');
        self.auth
            .read()
            .unwrap()
            .origins
            .iter()
            .any(|s| s == origin)
            || url::Url::parse(origin).is_ok_and(|u| {
                matches!(u.scheme(), "http" | "https")
                    && matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
            })
    }
    fn update_auth(&self, c: &Value) {
        let key = field(c, "token");
        let hash = (key.len() >= 32).then(|| <[u8; 32]>::from(Sha256::digest(key)));
        let mut a = self.auth.write().unwrap();
        a.origins = origins(c);
        if let Ok(configured) = std::env::var("TUKA_ALLOWED_ORIGINS") {
            a.origins.extend(
                configured
                    .split(',')
                    .map(|s| s.trim().trim_end_matches('/'))
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            );
        }
        if a.hash != hash {
            a.lease.cancel.cancel();
            self.devices.lock().unwrap().stop();
            a.lease = Lease::new();
            a.hash = hash;
        }
    }
}
impl Host {
    pub async fn start_remote(self: &Arc<Self>) -> Result<()> {
        let profiles = self.profiles();
        let s = profiles.settings.as_ref().ok_or(Error::Config)?;
        self.apply_remote(s).await;
        Ok(())
    }
    pub(crate) async fn apply_remote(self: &Arc<Self>, settings: &Settings) {
        let mut active = self.remote.bound.lock().await;
        let c = &settings.remote_config();
        self.remote.update_auth(c);
        let addr = addr(c);
        let t = &c["tunnel"];
        let mut status = json!({"enabled":c["enabled"]==true,"state":"disabled","addr":if safe_addr(addr){addr}else{""},"publicBaseUrl":public_base(c),
          "tunnel":{"state":"disabled","relayUrl":tunnel::relay_url(t),"instanceId":tunnel::display_pin(t)}});
        let enabled = c["enabled"] == true;
        let authorized = self.remote.credential().is_some();
        if active
            .as_ref()
            .is_some_and(|b| !enabled || !authorized || b.addr != addr || b.stop.is_cancelled())
            && let Some(old) = active.take()
        {
            old.stop.cancel();
        }
        if enabled && !authorized {
            status["state"] = json!("error");
            status["lastError"] = json!("远程访问 Token 未生成或长度不足");
        } else if enabled {
            if active.is_some() {
                status["boundAddr"] = self.remote.status()["boundAddr"].clone();
                status["state"] = json!("listening");
            } else {
                let bind = if addr.starts_with(':') {
                    format!("0.0.0.0{addr}")
                } else {
                    addr.to_owned()
                };
                match TcpListener::bind(&bind).await {
                    Err(err) => {
                        status["state"] = json!("error");
                        status["lastError"] =
                            json!(if err.kind() == std::io::ErrorKind::AddrInUse {
                                "LAN 地址已占用，请另选端口"
                            } else {
                                "LAN 监听失败，请检查地址"
                            });
                    }
                    Ok(socket) => {
                        let stop = self.runs.shared.shutdown.child_token();
                        status["state"] = json!("listening");
                        status["boundAddr"] =
                            json!(socket.local_addr().ok().map(|x| x.to_string()));
                        *active = Some(Bound {
                            addr: addr.into(),
                            stop: stop.clone(),
                        });
                        let host = self.clone();
                        let app = api::remote_router(host.clone());
                        self.runs.shared.workers.spawn(async move {
                            let result = crate::http::serve(
                                socket,
                                app,
                                stop.clone(),
                                std::time::Duration::from_secs(3),
                            )
                            .await;
                            if let Err(e) = result
                                && !stop.is_cancelled()
                            {
                                let mut st = host.remote.status.write().unwrap();
                                st["state"] = json!("error");
                                st["lastError"] = json!(e.to_string());
                                st["boundAddr"] = Value::Null;
                                stop.cancel();
                            }
                        });
                    }
                }
            }
        }
        self.apply_tunnel(c, status);
    }
}

pub(crate) fn hostname() -> String {
    #[cfg(unix)]
    if let Ok(name) = nix::unistd::gethostname() {
        return name.to_string_lossy().into_owned();
    }
    std::env::var("COMPUTERNAME").unwrap_or_default()
}
pub(crate) fn lan(c: &Value, status: &Value) -> String {
    let base = public_base(c).trim_end_matches('/');
    if !base.is_empty() {
        return base.into();
    }
    let mut address = status["boundAddr"]
        .as_str()
        .unwrap_or_else(|| addr(c))
        .to_owned();
    if let Some((host, port)) = address.rsplit_once(':')
        && matches!(host, "" | "0.0.0.0" | "[::]")
    {
        // Let the routing table select an interface. UDP connect sends no packet.
        let ip = std::net::UdpSocket::bind("0.0.0.0:0")
            .ok()
            .and_then(|s| {
                s.connect("192.0.2.1:9").ok()?;
                Some(s.local_addr().ok()?.ip().to_string())
            })
            .unwrap_or_else(|| "127.0.0.1".into());
        address = format!("{ip}:{port}")
    }
    format!("http://{address}")
}
pub(crate) fn qr(base: &str, key: &str, relay: bool) -> String {
    let mut q = url::form_urlencoded::Serializer::new(String::new());
    let name = hostname();
    if !name.is_empty() {
        q.append_pair("name", &name);
    }
    q.append_pair(if relay { "pair" } else { "token" }, key)
        .append_pair("url", base)
        .append_pair("v", if relay { "3" } else { "1" });
    format!("tuka://connect?{}", q.finish())
}
