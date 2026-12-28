//! The native Windows helper owns the overlay. Keeping stdin open ties its
//! lifetime to this control run. Never pass the address to unrelated commands.
use super::*;
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Child,
    sync::OnceCell,
    time::timeout,
};
pub(super) struct Overlay {
    child: Option<Child>,
    address: String,
}
impl Overlay {
    async fn start(binary: &Path, owner: &Arc<Lease>, app: &str) -> Option<Self> {
        if !cfg!(windows)
            || matches!(
                std::env::var("TUKA_COMPUTER_OVERLAY")
                    .unwrap_or_default()
                    .trim()
                    .to_ascii_lowercase()
                    .as_str(),
                "0" | "false" | "off" | "no"
            )
        {
            return None;
        }
        let mut cmd = native::command(binary, binary.parent()?);
        #[cfg(windows)]
        cmd.creation_flags(0x08000000);
        use std::process::Stdio;
        let mut child = cmd
            .args(["overlay", "--idle-timeout", "180"])
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut lines = BufReader::new(child.stdout.take()?).lines();
        let addr = timeout(Duration::from_millis(1500), async {
            while let Some(line) = lines.next_line().await.ok()? {
                if let Some(v) = line.trim().strip_prefix("READY ") {
                    return v
                        .trim()
                        .parse::<std::net::SocketAddr>()
                        .ok()
                        .filter(|a| a.ip().is_loopback());
                }
            }
            None
        })
        .await
        .ok()??;
        let app = app.to_owned();
        let cancel = owner.token();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            let socket = tokio::net::UdpSocket::bind(if addr.is_ipv4() {
                "127.0.0.1:0"
            } else {
                "[::1]:0"
            })
            .await
            .ok();
            let event =
                json!({"action":"status","app":app,"label":"Agent 操作中","background":true})
                    .to_string();
            loop {
                tokio::select! {
                    _=cancel.cancelled()=>break,
                    line=lines.next_line()=>if !matches!(line,Ok(Some(_))){break},
                    _=tick.tick()=>if let Some(socket)=&socket{let _=socket.send_to(event.as_bytes(),addr).await;},
                }
            }
        });
        Some(Self {
            child: Some(child),
            address: addr.to_string(),
        })
    }
}
impl Drop for Overlay {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            child.stdin.take();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    if timeout(Duration::from_millis(500), child.wait())
                        .await
                        .is_err()
                    {
                        let _ = child.kill().await;
                    }
                });
            }
        }
    }
}
#[derive(Default)]
pub(super) struct Session(OnceCell<Option<Overlay>>);
impl Session {
    pub async fn address(&self, path: &Path, lease: &Arc<Lease>, app: &str) -> Option<&str> {
        self.0
            .get_or_init(|| Overlay::start(path, lease, app))
            .await
            .as_ref()
            .map(|o| o.address.as_str())
    }
}
