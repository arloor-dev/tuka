//! Relay V3. The public relay only carries encrypted streams. Plain LAN
//! credentials are never accepted on these streams.
use super::*;
use crate::remote::field;
mod identity;
mod transport;
use identity::Identity;
pub(crate) use identity::{provision, public, update};
use tokio::time::{Duration, Instant, sleep, timeout};
use tokio_rustls::TlsAcceptor;

pub(crate) fn display_pin(t: &Value) -> &str {
    let pin = field(t, "instanceId");
    if pin.len() == 64
        && pin
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        pin
    } else {
        ""
    }
}
pub(crate) fn relay_url(t: &Value) -> String {
    identity::normalize(field(t, "relayUrl")).unwrap_or_default()
}
const HANDSHAKE: Duration = Duration::from_secs(15);
pub(crate) struct Config {
    pub pin: Arc<str>,
    identity: Identity,
    relay: String,
    token: zeroize::Zeroizing<String>,
}
impl Config {
    pub fn read(c: &Value) -> Result<Self> {
        let t = &c["tunnel"];
        let key = Identity::read(t)?;
        let relay = identity::normalize(field(t, "relayUrl"))?;
        let token = field(t, "accessToken");
        if !identity::valid_token(token)
            || key.pin != field(t, "instanceId")
            || identity::public(&relay, &key.pin) != field(t, "publicBaseUrl")
            || field(c, "token").len() < 32
        {
            return Err(Error::Config);
        }
        Ok(Self {
            pin: key.pin.as_str().into(),
            identity: key,
            relay,
            token: token.to_owned().into(),
        })
    }
}

pub(crate) struct Running {
    revision: [u8; 32],
    cancel: CancellationToken,
}

#[derive(Clone, Copy)]
struct Failure(&'static str);
const UNAVAILABLE: Failure = Failure("无法连接 Relay");
const TIMED_OUT: Failure = Failure("连接 Relay 超时");
const AUTH: Failure = Failure("中继鉴权失败，请检查接入令牌或服务端白名单配置");
const REGISTER: Failure = Failure("加密中继注册失败，请检查中继地址、接入令牌或白名单");
const SESSION: Failure = Failure("隧道会话已关闭");
type Op<T> = std::result::Result<T, Failure>;

impl Host {
    pub(crate) fn apply_tunnel(self: &Arc<Self>, c: &Value, mut status: Value) {
        let t = &c["tunnel"];
        let mut current = self.remote.tunnel.lock().unwrap();
        let mut view = self.remote.status.write().unwrap();
        let revision: [u8; 32] =
            Sha256::digest(json!([t, field(c, "token").len() >= 32]).to_string()).into();
        let unchanged = current
            .as_ref()
            .is_some_and(|run| run.revision == revision && !run.cancel.is_cancelled());
        status["tunnel"]["enabled"] = json!(t["enabled"] == true);
        if unchanged {
            status["tunnel"] = view["tunnel"].clone();
        } else {
            if let Some(old) = current.take() {
                old.cancel.cancel();
                self.remote.discard_pair();
            }
            if t["enabled"] == true {
                match Config::read(c).and_then(|cfg| Ok((cfg.identity.tls()?, cfg))) {
                    Ok((tls, cfg)) => {
                        let cancel = self.runs.shared.shutdown.child_token();
                        *current = Some(Running {
                            revision,
                            cancel: cancel.clone(),
                        });
                        status["tunnel"]["state"] = json!("connecting");
                        let owner = self.clone();
                        self.runs.shared.workers.spawn(async move {
                            tokio::select! {
                                biased;
                                _=cancel.cancelled()=>(),
                                _=owner.supervise(cfg,tls,&cancel)=>(),
                            }
                        });
                    }
                    Err(_) => {
                        status["tunnel"]["state"] = json!("error");
                        status["tunnel"]["lastError"] =
                            json!("加密中继配置无效，请核对地址，身份损坏时从备份恢复");
                    }
                }
            } else if !Identity::read(t).is_ok_and(|i| i.pin == field(t, "instanceId")) {
                status["tunnel"]["state"] = json!("error");
                status["tunnel"]["instanceId"] = json!("");
                status["tunnel"]["lastError"] = json!("中继身份损坏，请从备份恢复配置");
            }
        }
        *view = status.clone();
        self.runs.publish("remote_status", status);
    }
    fn report_tunnel(&self, cancel: &CancellationToken, state: &str, error: Option<Failure>) {
        let mut view = self.remote.status.write().unwrap();
        if cancel.is_cancelled() {
            return;
        }
        let t = &mut view["tunnel"];
        t["state"] = json!(state);
        if let Some(m) = t.as_object_mut() {
            m.remove("connectedAt");
            m.remove("lastError");
        }
        if let Some(error) = error {
            t["lastError"] = json!(error.0);
        } else {
            t["connectedAt"] =
                json!(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
        }
        self.runs.publish("remote_status", view.clone());
    }
    async fn supervise(
        self: &Arc<Self>,
        cfg: Config,
        tls: TlsAcceptor,
        cancel: &CancellationToken,
    ) {
        let mut backoff = 1u64;
        loop {
            let error = match timeout(HANDSHAKE, transport::dial(&cfg)).await {
                Ok(Ok(ws)) => {
                    let connected = Instant::now();
                    self.report_tunnel(cancel, "connected", None);
                    transport::serve(self, ws, &tls, cfg.pin.clone()).await;
                    if connected.elapsed().as_secs() >= 60 {
                        backoff = 1;
                    }
                    SESSION
                }
                Ok(Err(e)) => e,
                Err(_) => TIMED_OUT,
            };
            self.report_tunnel(cancel, "error", Some(error));
            let base = if [AUTH.0, REGISTER.0].contains(&error.0) {
                30
            } else {
                backoff
            };
            let jitter = u64::from(getrandom::u32().unwrap_or_default()) % (base * 250);
            backoff = (backoff * 2).min(60);
            sleep(Duration::from_millis(
                (base * 1000).min(60000 - base * 250) + jitter,
            ))
            .await;
        }
    }
}

/// Started explicitly by scripts/test-headless-relay.py. This separate test
/// process is the only service in the fixture which trusts the private test CA.
#[cfg(test)]
#[tokio::test]
#[ignore = "orchestrated by test-headless-relay.py"]
async fn live_relay_host() {
    let headless = match std::env::var("TUKA_TEST_RELAY_MODE").as_deref() {
        Ok("desktop") => false,
        Ok("headless") => true,
        _ => panic!("expected an explicit Relay test mode"),
    };
    let dir = std::path::PathBuf::from(std::env::var_os("TUKA_TEST_HOST_DIR").unwrap())
        .canonicalize()
        .unwrap();
    let mut settings = settings::Settings::service(
        &dir,
        Some(dir.parent().unwrap().join("workspace")),
        None,
        headless,
        false,
    )
    .unwrap();
    settings.external_managed_restart = headless;
    let creds = tuka_store::desktop::Credentials::new(None, "", "").unwrap();
    let store = Store::desktop(&dir, &creds).unwrap();
    let token = std::env::var("TUKA_DAEMON_TOKEN").unwrap();
    let h = Host::desktop(Arc::new(store), settings, &token).unwrap();
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let _primary =
        crate::discovery::Endpoint::publish(&dir, socket.local_addr().unwrap(), &token, &h, false)
            .unwrap();
    h.start_remote().await.unwrap();
    let _endpoint = if headless {
        Some(h.start_relay_control(&dir).await.unwrap())
    } else {
        None
    };
    h.serve(socket).await.unwrap();
    h.shutdown().await.unwrap();
}
