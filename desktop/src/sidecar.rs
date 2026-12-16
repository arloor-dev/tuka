use anyhow::{Context, Result, anyhow};
use rand::RngCore;
use serde::Deserialize;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone)]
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

#[derive(Debug, Clone)]
struct SpawnConfig {
    daemon_bin: PathBuf,
    data_dir: Option<PathBuf>,
    builtin_skills_dir: Option<PathBuf>,
}

struct RunningChild {
    child: Child,
    /// Kept open so tukad exits gracefully when the desktop process terminates.
    _stdin: ChildStdin,
}

struct ManagedState {
    spawn: Option<SpawnConfig>,
    running: Option<RunningChild>,
    shutting_down: bool,
}

/// Supervises the local Go ADK v2 `tukad` sidecar process.
#[derive(Clone)]
pub struct SidecarManager {
    inner: Arc<Mutex<ManagedState>>,
    endpoint: Arc<Mutex<DaemonEndpoint>>,
}

impl std::fmt::Debug for DaemonEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonEndpoint")
            .field("managed", &self.managed)
            .finish_non_exhaustive()
    }
}
impl SidecarManager {
    pub fn external(ep: DaemonEndpoint) -> Self {
        Self {
            inner: Arc::new(Mutex::new(ManagedState {
                spawn: None,
                running: None,
                shutting_down: false,
            })),
            endpoint: Arc::new(Mutex::new(ep)),
        }
    }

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
                    inner: Arc::new(Mutex::new(ManagedState {
                        spawn: None,
                        running: None,
                        shutting_down: false,
                    })),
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
        let spawn_cfg = SpawnConfig {
            daemon_bin,
            data_dir,
            builtin_skills_dir,
        };
        let (ep, child) = spawn_daemon(
            &spawn_cfg.daemon_bin,
            spawn_cfg.data_dir.as_deref(),
            spawn_cfg.builtin_skills_dir.as_deref(),
        )?;
        Ok(Self {
            inner: Arc::new(Mutex::new(ManagedState {
                spawn: Some(spawn_cfg),
                running: Some(child),
                shutting_down: false,
            })),
            endpoint: Arc::new(Mutex::new(ep)),
        })
    }

    pub fn endpoint(&self) -> DaemonEndpoint {
        self.endpoint.lock().unwrap().clone()
    }

    /// Restarts the managed `tukad` child (e.g., after changing API keys or Feishu credentials).
    /// Retains the spawn configuration even if starting the new child fails, so subsequent
    /// retries or `ensure_running` calls can recover cleanly instead of stranding the UI.
    pub fn restart(&self) -> Result<DaemonEndpoint> {
        let mut guard = self.inner.lock().unwrap();
        if guard.shutting_down {
            return Err(anyhow!("tukad sidecar is shutting down"));
        }
        let Some(spawn_cfg) = guard.spawn.clone() else {
            return Ok(self.endpoint());
        };
        if let Some(current) = guard.running.take() {
            stop_running_child(current, Duration::from_millis(1500));
        }

        let (ep, next_child) = spawn_daemon(
            &spawn_cfg.daemon_bin,
            spawn_cfg.data_dir.as_deref(),
            spawn_cfg.builtin_skills_dir.as_deref(),
        )?;
        guard.running = Some(next_child);
        *self.endpoint.lock().unwrap() = ep.clone();
        Ok(ep)
    }

    /// Checks whether the managed `tukad` child is still alive and respawns it if it has exited
    /// or if a previous `restart` failed. Returns `Ok(Some(new_endpoint))` when a new daemon was
    /// started, or `Ok(None)` when the current child is already healthy (or unmanaged/shutting down).
    pub fn ensure_running(&self) -> Result<Option<DaemonEndpoint>> {
        let mut guard = self.inner.lock().unwrap();
        if guard.shutting_down {
            return Ok(None);
        }
        let Some(spawn_cfg) = guard.spawn.clone() else {
            return Ok(None);
        };
        if let Some(running) = guard.running.as_mut() {
            if running.child.try_wait().ok().flatten().is_none() {
                return Ok(None);
            }
            guard.running = None;
        }

        let (ep, next_child) = spawn_daemon(
            &spawn_cfg.daemon_bin,
            spawn_cfg.data_dir.as_deref(),
            spawn_cfg.builtin_skills_dir.as_deref(),
        )?;
        guard.running = Some(next_child);
        *self.endpoint.lock().unwrap() = ep.clone();
        Ok(Some(ep))
    }

    pub fn is_shutting_down(&self) -> bool {
        self.inner.lock().unwrap().shutting_down
    }

    #[cfg(test)]
    pub(crate) fn start_managed_for_test(data_dir: &Path) -> Option<Self> {
        let bin = resolve_daemon_binary().ok()?;
        let skills = resolve_builtin_skills_dir(&bin);
        let (ep, child) = spawn_daemon(&bin, Some(data_dir), skills.as_deref()).ok()?;
        Some(Self {
            inner: Arc::new(Mutex::new(ManagedState {
                spawn: Some(SpawnConfig {
                    daemon_bin: bin,
                    data_dir: Some(data_dir.to_path_buf()),
                    builtin_skills_dir: skills,
                }),
                running: Some(child),
                shutting_down: false,
            })),
            endpoint: Arc::new(Mutex::new(ep)),
        })
    }

    #[cfg(any(test, feature = "timeline-bench"))]
    pub(crate) fn new_unmanaged_for_test(base_url: &str) -> Self {
        Self {
            inner: Arc::new(Mutex::new(ManagedState {
                spawn: None,
                running: None,
                shutting_down: false,
            })),
            endpoint: Arc::new(Mutex::new(DaemonEndpoint {
                base_url: base_url.to_string(),
                token: String::new(),
                data_dir: String::new(),
                managed: false,
            })),
        }
    }

    #[cfg(test)]
    pub(crate) fn kill_running_for_test(&self) {
        let mut guard = self.inner.lock().unwrap();
        if let Some(running) = guard.running.as_mut() {
            let _ = running.child.kill();
            let _ = running.child.wait();
        }
    }

    /// Gracefully terminates the managed `tukad` process on full app exit.
    pub fn shutdown(&self) {
        let mut guard = self.inner.lock().unwrap();
        guard.shutting_down = true;
        if let Some(current) = guard.running.take() {
            stop_running_child(current, Duration::from_secs(3));
        }
    }
}

fn stop_running_child(mut current: RunningChild, grace: Duration) {
    // Dropping stdin signals EOF to tukad's --watch-stdin goroutine for graceful HTTP/Feishu shutdown.
    drop(current._stdin);
    let deadline = Instant::now() + grace;
    loop {
        if let Ok(Some(_)) = current.child.try_wait() {
            break;
        }
        if Instant::now() >= deadline {
            let _ = current.child.kill();
            let _ = current.child.wait();
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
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
) -> Result<(DaemonEndpoint, RunningChild)> {
    let token = generate_token_hex(32);
    let mut cmd = Command::new(daemon_bin);
    cmd.env("TUKA_MANAGED_RESTART_V1", "1")
        .arg("--addr")
        .arg("127.0.0.1:0")
        .arg("--token-stdin")
        .arg("--watch-stdin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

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
    let handshake = read_ready_handshake(&mut reader, &mut child)?;

    // Drain any subsequent stdout output to stderr so an older daemon or stray
    // stdout write never hits SIGPIPE; exits immediately once tukad closes its
    // dedicated handshake descriptor.
    std::thread::Builder::new()
        .name("tukad-stdout-drain".into())
        .spawn(move || {
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
                        if !trimmed.is_empty() {
                            eprintln!("{trimmed}");
                        }
                    }
                }
            }
        })
        .ok();

    let endpoint = DaemonEndpoint {
        base_url: format!("http://{}", handshake.addr),
        token,
        data_dir: handshake.data_dir,
        managed: true,
    };
    let running = RunningChild {
        child,
        _stdin: stdin,
    };
    Ok((endpoint, running))
}

const MAX_STRAY_HANDSHAKE_LINES: usize = 256;

fn read_ready_handshake<R: BufRead>(reader: &mut R, child: &mut Child) -> Result<ReadyHandshake> {
    parse_ready_handshake(reader, || child.try_wait().ok().flatten())
}

fn parse_ready_handshake<R, F>(reader: &mut R, mut child_status: F) -> Result<ReadyHandshake>
where
    R: BufRead,
    F: FnMut() -> Option<std::process::ExitStatus>,
{
    let mut line = String::new();
    let mut stray_lines = 0usize;
    let mut last_non_empty: Option<String> = None;

    loop {
        line.clear();
        let read_bytes = reader
            .read_line(&mut line)
            .context("failed to read tukad ready handshake")?;
        if read_bytes == 0 {
            let status = child_status();
            return match last_non_empty {
                Some(last) => Err(anyhow!(
                    "tukad exited before ready handshake (status: {status:?}, last stdout line: {last})"
                )),
                None => Err(anyhow!(
                    "tukad exited before ready handshake (status: {status:?})"
                )),
            };
        }

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(handshake) = serde_json::from_str::<ReadyHandshake>(trimmed) {
            if !handshake.ready || handshake.addr.is_empty() {
                return Err(anyhow!("tukad reported not ready: {handshake:?}"));
            }
            return Ok(handshake);
        }

        eprintln!("{trimmed}");
        last_non_empty = Some(trimmed.to_string());
        stray_lines += 1;
        if stray_lines >= MAX_STRAY_HANDSHAKE_LINES {
            return Err(anyhow!(
                "invalid tukad handshake line after {stray_lines} non-handshake stdout lines: {trimmed}"
            ));
        }
    }
}

pub fn resolve_daemon_binary() -> Result<PathBuf> {
    if let Ok(explicit) = std::env::var("TUKA_DAEMON_BIN") {
        let path = PathBuf::from(explicit.trim());
        if path.is_file() {
            return Ok(normalize_resolved_path(path));
        }
    }
    let bin_name = format!("tukad{}", std::env::consts::EXE_SUFFIX);
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join(&bin_name));
        candidates.push(dir.join("../../daemon").join(&bin_name));
        candidates.push(dir.join("../../../daemon").join(&bin_name));
    }
    candidates.push(PathBuf::from("./daemon").join(&bin_name));
    candidates.push(PathBuf::from("../daemon").join(&bin_name));

    for candidate in candidates {
        if candidate.is_file() {
            return Ok(normalize_resolved_path(candidate));
        }
    }
    Err(anyhow!(
        "could not locate `{bin_name}` binary; build it with `cd daemon && go build -o {bin_name} ./cmd/tukad` or set TUKA_DAEMON_BIN"
    ))
}

fn normalize_resolved_path(path: PathBuf) -> PathBuf {
    let canonical = path.canonicalize().unwrap_or(path);
    #[cfg(target_os = "windows")]
    {
        if let Some(s) = canonical.to_str() {
            if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
                return PathBuf::from(format!(r"\\{unc}"));
            }
            if let Some(stripped) = s.strip_prefix(r"\\?\") {
                return PathBuf::from(stripped);
            }
        }
    }
    canonical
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
    fn parse_ready_handshake_skips_stray_log_lines() {
        let input = concat!(
            "2026/12/03 20:49:41 [Info] [event-dispatch is ready]\n",
            "\n",
            "{\"ready\":true,\"addr\":\"127.0.0.1:42424\",\"pid\":1234,\"dataDir\":\"/tmp/tuka\"}\n"
        );
        let mut cursor = std::io::Cursor::new(input.as_bytes());
        let handshake = parse_ready_handshake(&mut cursor, || None)
            .expect("should ignore stray log lines before handshake JSON");
        assert!(handshake.ready);
        assert_eq!(handshake.addr, "127.0.0.1:42424");
        assert_eq!(handshake.pid, 1234);
        assert_eq!(handshake.data_dir, "/tmp/tuka");
    }

    #[test]
    fn parse_ready_handshake_reports_not_ready() {
        let input = "{\"ready\":false,\"addr\":\"\",\"pid\":1234}\n";
        let mut cursor = std::io::Cursor::new(input.as_bytes());
        let err = parse_ready_handshake(&mut cursor, || None).unwrap_err();
        assert!(err.to_string().contains("tukad reported not ready"));
    }

    #[test]
    fn real_tukad_shuts_down_gracefully_with_an_open_event_stream() {
        let Ok(bin) = resolve_daemon_binary() else {
            eprintln!("skipping shutdown regression test: build tukad or set TUKA_DAEMON_BIN");
            return;
        };
        let temp =
            std::env::temp_dir().join(format!("tuka-sidecar-test-{}", generate_token_hex(6)));
        let _ = std::fs::create_dir_all(&temp);
        let skills = resolve_builtin_skills_dir(&bin);
        let (ep, child) = spawn_daemon(&bin, Some(&temp), skills.as_deref())
            .expect("spawn_daemon should handshake");
        assert!(ep.base_url.starts_with("http://127.0.0.1:"));
        assert_eq!(ep.token.len(), 64);

        let manager = SidecarManager {
            inner: Arc::new(Mutex::new(ManagedState {
                spawn: Some(SpawnConfig {
                    daemon_bin: bin,
                    data_dir: Some(temp.clone()),
                    builtin_skills_dir: skills,
                }),
                running: Some(child),
                shutting_down: false,
            })),
            endpoint: Arc::new(Mutex::new(ep.clone())),
        };

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let response = runtime.block_on(async {
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            client
                .get(format!("{}/api/chat/events", ep.base_url))
                .bearer_auth(&ep.token)
                .timeout(Duration::from_secs(10))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
        });

        let discovery_file = temp.join("computer-endpoint.json");
        assert!(discovery_file.is_file());
        let start = Instant::now();
        manager.shutdown();
        let elapsed = start.elapsed();
        let endpoint_removed = !discovery_file.exists();
        let stream_result = runtime.block_on(response.text());
        let _ = std::fs::remove_dir_all(&temp);

        assert!(
            elapsed < Duration::from_millis(750),
            "shutdown took {elapsed:?}"
        );
        assert!(endpoint_removed, "tukad skipped its deferred cleanup");
        assert!(
            stream_result
                .expect("event stream should close cleanly")
                .starts_with("event: feishu_status\n")
        );
    }

    #[test]
    fn restart_retains_spawn_config_and_recovers_after_failure() {
        let Ok(bin) = resolve_daemon_binary() else {
            return;
        };
        let temp =
            std::env::temp_dir().join(format!("tuka-sidecar-recover-{}", generate_token_hex(6)));
        let _ = std::fs::create_dir_all(&temp);
        let skills = resolve_builtin_skills_dir(&bin);
        let (ep1, child1) = spawn_daemon(&bin, Some(&temp), skills.as_deref())
            .expect("initial spawn_daemon should handshake");

        let manager = SidecarManager {
            inner: Arc::new(Mutex::new(ManagedState {
                spawn: Some(SpawnConfig {
                    daemon_bin: temp.join("nonexistent-tukad"),
                    data_dir: Some(temp.clone()),
                    builtin_skills_dir: skills.clone(),
                }),
                running: Some(child1),
                shutting_down: false,
            })),
            endpoint: Arc::new(Mutex::new(ep1.clone())),
        };

        // First restart fails because daemon_bin points to a nonexistent path.
        assert!(manager.restart().is_err());
        {
            let guard = manager.inner.lock().unwrap();
            assert!(guard.running.is_none(), "old child should be stopped");
            assert!(
                guard.spawn.is_some(),
                "spawn config must be preserved after restart failure"
            );
        }

        // Restore valid daemon_bin and verify ensure_running respawns a healthy tukad.
        manager
            .inner
            .lock()
            .unwrap()
            .spawn
            .as_mut()
            .unwrap()
            .daemon_bin = bin;
        let recovered = manager
            .ensure_running()
            .expect("ensure_running should recover after failed restart")
            .expect("ensure_running should report new endpoint");
        assert!(recovered.base_url.starts_with("http://127.0.0.1:"));
        assert_ne!(recovered.token, ep1.token);
        assert_eq!(manager.endpoint().base_url, recovered.base_url);

        // Subsequent ensure_running while healthy is a no-op.
        assert!(
            manager
                .ensure_running()
                .expect("healthy check should succeed")
                .is_none()
        );

        manager.shutdown();
        // After explicit shutdown, ensure_running must not respawn the daemon.
        assert!(
            manager
                .ensure_running()
                .expect("post-shutdown check should succeed")
                .is_none()
        );
        let _ = std::fs::remove_dir_all(&temp);
    }

    #[test]
    fn ensure_running_respawns_crashed_child() {
        let Ok(bin) = resolve_daemon_binary() else {
            return;
        };
        let temp =
            std::env::temp_dir().join(format!("tuka-sidecar-crash-{}", generate_token_hex(6)));
        let _ = std::fs::create_dir_all(&temp);
        let skills = resolve_builtin_skills_dir(&bin);
        let (ep1, child1) = spawn_daemon(&bin, Some(&temp), skills.as_deref())
            .expect("initial spawn_daemon should handshake");

        let manager = SidecarManager {
            inner: Arc::new(Mutex::new(ManagedState {
                spawn: Some(SpawnConfig {
                    daemon_bin: bin,
                    data_dir: Some(temp.clone()),
                    builtin_skills_dir: skills,
                }),
                running: Some(child1),
                shutting_down: false,
            })),
            endpoint: Arc::new(Mutex::new(ep1.clone())),
        };

        // Simulate an unexpected daemon crash.
        {
            let mut guard = manager.inner.lock().unwrap();
            let running = guard.running.as_mut().unwrap();
            let _ = running.child.kill();
            let _ = running.child.wait();
        }

        let ep2 = manager
            .ensure_running()
            .expect("ensure_running should respawn crashed child")
            .expect("ensure_running should return new endpoint");
        assert!(ep2.base_url.starts_with("http://127.0.0.1:"));
        assert_ne!(ep2.token, ep1.token);

        manager.shutdown();
        let _ = std::fs::remove_dir_all(&temp);
    }
}
