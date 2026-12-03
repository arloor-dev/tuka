use anyhow::{Context, Result, anyhow};
use rand::RngCore;
use serde::Deserialize;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct DaemonEndpoint {
    pub base_url: String,
    pub token: String,
    pub data_dir: String,
    pub managed: bool,
}

#[derive(Debug, Deserialize)]
struct ReadyHandshake {
    ready: bool,
    addr: String,
    #[allow(dead_code)]
    pid: u32,
    #[serde(rename = "dataDir", default)]
    data_dir: String,
}

struct ManagedChild {
    child: Child,
    /// Kept open so tukad exits gracefully when the desktop process terminates.
    _stdin: ChildStdin,
    daemon_bin: PathBuf,
    data_dir: Option<PathBuf>,
    builtin_skills_dir: Option<PathBuf>,
}

/// Supervises the local Go ADK v2 `tukad` sidecar process.
#[derive(Clone)]
pub struct SidecarManager {
    inner: Arc<Mutex<Option<ManagedChild>>>,
    endpoint: Arc<Mutex<DaemonEndpoint>>,
}

impl SidecarManager {
    /// Connects to an external daemon if `TUKA_DAEMON_URL` is provided,
    /// otherwise spawns and handshakes with the local `tukad` binary.
    pub fn start_or_connect() -> Result<Self> {
        if let Ok(url) = std::env::var("TUKA_DAEMON_URL") {
            let trimmed = url.trim().trim_end_matches('/').to_string();
            if !trimmed.is_empty() {
                let token = std::env::var("TUKA_DAEMON_TOKEN").unwrap_or_default();
                let ep = DaemonEndpoint {
                    base_url: trimmed,
                    token,
                    data_dir: std::env::var("TUKA_DATA_DIR").unwrap_or_default(),
                    managed: false,
                };
                return Ok(Self {
                    inner: Arc::new(Mutex::new(None)),
                    endpoint: Arc::new(Mutex::new(ep)),
                });
            }
        }

        let daemon_bin = resolve_daemon_binary()?;
        let data_dir = std::env::var("TUKA_DATA_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        let builtin_skills_dir = resolve_builtin_skills_dir(&daemon_bin);
        let (ep, child) = spawn_daemon(
            &daemon_bin,
            data_dir.as_deref(),
            builtin_skills_dir.as_deref(),
        )?;
        Ok(Self {
            inner: Arc::new(Mutex::new(Some(child))),
            endpoint: Arc::new(Mutex::new(ep)),
        })
    }

    pub fn endpoint(&self) -> DaemonEndpoint {
        self.endpoint.lock().unwrap().clone()
    }

    /// Restarts the managed `tukad` child (e.g., after changing API keys or Feishu credentials).
    pub fn restart(&self) -> Result<DaemonEndpoint> {
        let mut guard = self.inner.lock().unwrap();
        let Some(mut current) = guard.take() else {
            return Ok(self.endpoint());
        };
        let bin = current.daemon_bin.clone();
        let data_dir = current.data_dir.clone();
        let skills_dir = current.builtin_skills_dir.clone();
        drop(current._stdin);
        let _ = current.child.kill();
        let _ = current.child.wait();

        let (ep, next_child) = spawn_daemon(&bin, data_dir.as_deref(), skills_dir.as_deref())?;
        *guard = Some(next_child);
        *self.endpoint.lock().unwrap() = ep.clone();
        Ok(ep)
    }

    /// Gracefully terminates the managed `tukad` process on full app exit.
    pub fn shutdown(&self) {
        let mut guard = self.inner.lock().unwrap();
        if let Some(mut current) = guard.take() {
            // Dropping stdin signals EOF to tukad's --watch-stdin goroutine for graceful HTTP/Feishu shutdown.
            drop(current._stdin);
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                if let Ok(Some(_)) = current.child.try_wait() {
                    break;
                }
                if Instant::now() >= deadline {
                    let _ = current.child.kill();
                    let _ = current.child.wait();
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

impl Drop for SidecarManager {
    fn drop(&mut self) {
        if Arc::strong_count(&self.inner) == 1 {
            self.shutdown();
        }
    }
}

fn spawn_daemon(
    daemon_bin: &Path,
    data_dir: Option<&Path>,
    builtin_skills_dir: Option<&Path>,
) -> Result<(DaemonEndpoint, ManagedChild)> {
    let token = generate_token_hex(32);
    let mut cmd = Command::new(daemon_bin);
    cmd.arg("--addr")
        .arg("127.0.0.1:0")
        .arg("--token-stdin")
        .arg("--watch-stdin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());

    if let Some(dir) = data_dir {
        cmd.arg("--data-dir").arg(dir);
    }
    if let Some(skills) = builtin_skills_dir {
        cmd.arg("--builtin-skills-dir").arg(skills);
    }

    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to spawn tukad binary at {}", daemon_bin.display()))?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow!("tukad stdin unavailable"))?;
    writeln!(stdin, "{token}").context("failed to write token to tukad stdin")?;
    stdin.flush().context("failed to flush tukad stdin")?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("tukad stdout unavailable"))?;
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let read_bytes = reader
        .read_line(&mut line)
        .context("failed to read tukad ready handshake")?;
    if read_bytes == 0 {
        let status = child.try_wait().ok().flatten();
        return Err(anyhow!(
            "tukad exited before ready handshake (status: {status:?})"
        ));
    }

    let handshake: ReadyHandshake = serde_json::from_str(line.trim())
        .with_context(|| format!("invalid tukad handshake line: {}", line.trim()))?;
    if !handshake.ready || handshake.addr.is_empty() {
        return Err(anyhow!("tukad reported not ready: {handshake:?}"));
    }

    let endpoint = DaemonEndpoint {
        base_url: format!("http://{}", handshake.addr),
        token,
        data_dir: handshake.data_dir,
        managed: true,
    };
    let managed = ManagedChild {
        child,
        _stdin: stdin,
        daemon_bin: daemon_bin.to_path_buf(),
        data_dir: data_dir.map(Path::to_path_buf),
        builtin_skills_dir: builtin_skills_dir.map(Path::to_path_buf),
    };
    Ok((endpoint, managed))
}

pub fn resolve_daemon_binary() -> Result<PathBuf> {
    if let Ok(explicit) = std::env::var("TUKA_DAEMON_BIN") {
        let path = PathBuf::from(explicit.trim());
        if path.is_file() {
            return Ok(path);
        }
    }
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("tukad"));
            candidates.push(dir.join("../../daemon/tukad"));
            candidates.push(dir.join("../../../daemon/tukad"));
        }
    }
    candidates.push(PathBuf::from("./daemon/tukad"));
    candidates.push(PathBuf::from("../daemon/tukad"));

    for candidate in candidates {
        if candidate.is_file() {
            return Ok(candidate.canonicalize().unwrap_or(candidate));
        }
    }
    Err(anyhow!(
        "could not locate `tukad` binary; build it with `cd daemon && go build -o tukad ./cmd/tukad` or set TUKA_DAEMON_BIN"
    ))
}

fn resolve_builtin_skills_dir(daemon_bin: &Path) -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("TUKA_BUILTIN_SKILLS_DIR") {
        let p = PathBuf::from(explicit.trim());
        if p.is_dir() {
            return Some(p);
        }
    }
    let mut candidates = Vec::new();
    if let Some(dir) = daemon_bin.parent() {
        candidates.push(dir.join("../Resources/builtin-skills"));
        candidates.push(dir.join("../builtin-skills"));
        candidates.push(dir.join("builtin-skills"));
    }
    candidates.push(PathBuf::from("./builtin-skills"));
    candidates.push(PathBuf::from("../builtin-skills"));
    candidates.into_iter().find(|p| p.is_dir())
}

fn generate_token_hex(num_bytes: usize) -> String {
    let mut bytes = vec![0u8; num_bytes];
    rand::rng().fill_bytes(&mut bytes);
    let mut out = String::with_capacity(num_bytes * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{:02x}", b);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawns_real_tukad_and_handshakes_and_exits_on_drop() {
        let Ok(bin) = resolve_daemon_binary() else {
            return;
        };
        let temp =
            std::env::temp_dir().join(format!("tuka-sidecar-test-{}", generate_token_hex(6)));
        let _ = std::fs::create_dir_all(&temp);
        let (ep, child) = spawn_daemon(
            &bin,
            Some(&temp),
            resolve_builtin_skills_dir(&bin).as_deref(),
        )
        .expect("spawn_daemon should handshake");
        assert!(ep.base_url.starts_with("http://127.0.0.1:"));
        assert_eq!(ep.token.len(), 64);

        let manager = SidecarManager {
            inner: Arc::new(Mutex::new(Some(child))),
            endpoint: Arc::new(Mutex::new(ep)),
        };
        manager.shutdown();
        let _ = std::fs::remove_dir_all(&temp);
    }
}
