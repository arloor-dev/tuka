//! One foreground OpenSSH child per SSH connection. No shell and no daemon token.
use anyhow::{Result, bail, ensure};
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
};

pub struct Tunnel(Child);
impl Tunnel {
    pub fn alive(&mut self) -> bool {
        matches!(self.0.try_wait(), Ok(None))
    }

    pub async fn start(host: &str, port: Option<u16>, service: u16) -> Result<(Self, String)> {
        ensure!(
            valid_host(host) && service != 0 && port != Some(0),
            "SSH Host 或端口无效"
        );
        for _ in 0..3 {
            let local =
                std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?.local_addr()?;
            let mut cmd = Command::new("ssh");
            cmd.kill_on_drop(true)
                .env("LC_ALL", "C")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped());
            #[cfg(windows)]
            cmd.creation_flags(0x08000000);
            #[cfg(test)]
            if let Some(config) = std::env::var_os("TUKA_TEST_SSH_CONFIG") {
                cmd.arg("-F").arg(config);
            }
            cmd.args([
                "-vNT",
                "-oBatchMode=yes",
                "-oStrictHostKeyChecking=yes",
                "-oExitOnForwardFailure=yes",
                "-oServerAliveInterval=15",
                "-oServerAliveCountMax=3",
                "-oConnectTimeout=10",
                "-oControlMaster=no",
                "-oControlPath=none",
                "-oForkAfterAuthentication=no",
                "-oForwardAgent=no",
                "-oPermitLocalCommand=no",
                "-oRemoteCommand=none",
            ]);
            if let Some(port) = port {
                cmd.arg("-p").arg(port.to_string());
            }
            let mut child = cmd
                .arg("-L")
                .arg(format!("{local}:127.0.0.1:{service}"))
                .arg(host)
                .spawn()
                .map_err(|_| anyhow::anyhow!("无法启动系统 OpenSSH"))?;
            // A successful TCP connect alone could be another process winning the
            // ephemeral port race. Wait for our child's listener and forwarding loop.
            let mut stderr = BufReader::new(child.stderr.take().unwrap()).lines();
            let marker = format!(
                "debug1: Local forwarding listening on 127.0.0.1 port {}.",
                local.port()
            );
            let ready = tokio::time::timeout(Duration::from_secs(15), async {
                let mut bound = false;
                while let Some(line) = stderr.next_line().await? {
                    let line = line.trim();
                    if line == marker {
                        bound = true;
                    }
                    if line.contains("Address already in use") {
                        return Ok(false);
                    }
                    if line.contains("Host key verification failed")
                        || line.contains("REMOTE HOST IDENTIFICATION HAS CHANGED")
                    {
                        bail!("SSH 主机密钥未验证或已变更，请在终端核实主机身份")
                    }
                    if bound && line.starts_with("debug1: Entering interactive session") {
                        return Ok(true);
                    }
                }
                bail!("SSH 连接失败，请检查主机、端口、密钥与 SSH Agent")
            })
            .await
            .map_err(|_| anyhow::anyhow!("SSH 转发建立超时"))??;
            if !ready {
                let _ = child.kill().await;
                continue;
            }
            tokio::spawn(async move { while let Ok(Some(_)) = stderr.next_line().await {} });
            ensure!(child.try_wait()?.is_none(), "SSH 转发已断开");
            return Ok((Self(child), format!("http://{local}")));
        }
        bail!("无法分配 SSH 本地转发端口")
    }
}
impl Drop for Tunnel {
    fn drop(&mut self) {
        let _ = self.0.start_kill();
        let _ = self.0.try_wait();
    }
}
pub fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && !host.starts_with('-')
        && host.len() <= 255
        && host.matches('@').count() <= 1
        && host
            .split('@')
            .all(|s| !s.is_empty() && !s.starts_with('-'))
        && host
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.:@[]".contains(&c))
}
#[cfg(test)]
impl Tunnel {
    pub async fn kill_for_test(&mut self) {
        let _ = self.0.kill().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rejects_options_and_invalid_ports_before_spawn() {
        for host in [
            "",
            "-Ffile",
            "x@-bad",
            "x@@y",
            "user@",
            "user name",
            "host\nfoo",
            "host;cmd",
        ] {
            assert!(!valid_host(host));
        }
        assert!(Tunnel::start("host", Some(0), 18789).await.is_err());
        assert!(Tunnel::start("host", None, 0).await.is_err());
    }
}
