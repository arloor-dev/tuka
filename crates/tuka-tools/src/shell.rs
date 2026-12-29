use crate::{
    files::parse,
    fs::{FileKey, Workspace},
};
use cap_std::fs::Dir;
use serde::Deserialize;
use serde_json::json;
use std::collections::VecDeque;
use std::{
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};
use tuka_runtime::{CancellationToken, Scope};
use tuka_runtime::{Error, Outcome, Result, Tool, ToolContext, ToolResult, async_trait};

#[cfg(target_os = "macos")]
pub(crate) const LABEL: &str = "zsh on darwin";
#[cfg(target_os = "macos")]
const PROGRAM: &str = "/bin/zsh";
#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) const LABEL: &str = "bash on linux";
#[cfg(all(unix, not(target_os = "macos")))]
const PROGRAM: &str = "/bin/bash";
#[cfg(windows)]
pub(crate) const LABEL: &str = "PowerShell on windows";
#[cfg(windows)]
const PROGRAM: &str = "powershell.exe";

/// Exact trusted command and cwd, supplied by the host. This is an execution
/// grant, not a sandbox. A build or test can run arbitrary project code.
#[derive(Clone)]
pub struct CommandGrant {
    pub command: String,
    pub directory: String,
    pub max_seconds: u64,
}
impl CommandGrant {
    pub fn at_root(command: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            directory: String::new(),
            max_seconds: 180,
        }
    }
}

pub(crate) struct Shell {
    workspace: Arc<Workspace>,
    grants: Vec<(String, FileKey, u64, Arc<Dir>)>,
    background: Option<Arc<dyn Background>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    command: String,
    #[serde(default)]
    working_directory: String,
    timeout_seconds: Option<u64>,
    #[serde(default)]
    background: bool,
}

impl Shell {
    pub fn new(
        workspace: Arc<Workspace>,
        commands: Vec<CommandGrant>,
        background: Option<Arc<dyn Background>>,
    ) -> Result<Self> {
        let mut grants = vec![];
        for grant in commands {
            if !(1..=900).contains(&grant.max_seconds)
                || grant.command.trim().is_empty()
                || grant.command.len() > 65536
                || grant.command.contains('\0')
            {
                return Err(Error::Config);
            }
            let key = workspace.key(&grant.directory).map_err(|_| Error::Denied)?;
            let handle = Arc::new(workspace.directory(&key).map_err(|_| Error::Denied)?);
            grants.push((grant.command, key, grant.max_seconds, handle));
        }
        Ok(Self {
            workspace,
            grants,
            background,
        })
    }
}

/// Constructed after checking host policy, directory identity and timeout.
pub struct AuthorizedCommand {
    workspace: Arc<Workspace>,
    directory: FileKey,
    handle: Arc<Dir>,
    command: String,
    seconds: u64,
}

#[async_trait]
pub trait Background: Send + Sync {
    /// Return the write lease held by the worker from process start to
    /// terminal receipt. Other implementations keep dispatch serialized.
    fn command_lease(&self) -> Option<&Arc<tokio::sync::Mutex<()>>> {
        None
    }
    async fn dispatch(&self, ctx: &ToolContext<'_>, job: AuthorizedCommand) -> ToolResult;
    async fn inline(&self, ctx: &ToolContext<'_>, job: AuthorizedCommand) -> ToolResult {
        job.run_inline(ctx.run, CommandLogs::default()).await
    }
    fn read_log(&self, scope: &Scope, path: &str) -> Option<String>;
}

/// Shared with the task owner while the process is running. Truncation never
/// stops pipe draining. The desktop owner may attach its bounded task logs.
#[derive(Default, Clone)]
pub struct CommandLogs {
    streams: Arc<Mutex<[Pipe; 2]>>,
    rolling: bool,
    updates: Option<tokio::sync::watch::Sender<u64>>,
}
#[derive(Default)]
struct Pipe {
    sink: Option<Box<dyn std::io::Write + Send>>,
    bytes: VecDeque<u8>,
    tail: VecDeque<u8>,
    total: u64,
}

impl CommandLogs {
    pub fn rolling() -> Self {
        Self {
            rolling: true,
            ..Default::default()
        }
    }
    pub fn attach(&self, writers: [impl std::io::Write + Send + 'static; 2]) {
        let mut streams = self.streams.lock().unwrap_or_else(|e| e.into_inner());
        for (pipe, writer) in streams.iter_mut().zip(writers) {
            pipe.sink = Some(Box::new(writer));
        }
    }
    /// Coalesced invalidations, never the output text itself.
    pub fn with_updates(mut self, sender: tokio::sync::watch::Sender<u64>) -> Self {
        self.updates = Some(sender);
        self
    }
    pub fn raw(&self, stderr: bool) -> (Vec<u8>, u64) {
        let streams = self.streams.lock().unwrap_or_else(|e| e.into_inner());
        let stream = &streams[usize::from(stderr)];
        (stream.bytes.iter().copied().collect(), stream.total)
    }
    /// Foreground pages track the rolling tail, while the tool response
    /// preserves the same bounded prefix as a standalone foreground command.
    pub fn inline_page(&self, stderr: bool) -> (Vec<u8>, u64) {
        let streams = self.streams.lock().unwrap_or_else(|e| e.into_inner());
        let pipe = &streams[usize::from(stderr)];
        (pipe.tail.iter().copied().collect(), pipe.total)
    }
    pub fn snapshot(&self, stderr: bool) -> (String, u64) {
        let (data, total) = self.raw(stderr);
        (String::from_utf8_lossy(&data).into_owned(), total)
    }
    pub fn counts(&self) -> [u64; 2] {
        let streams = self.streams.lock().unwrap_or_else(|e| e.into_inner());
        [streams[0].total, streams[1].total]
    }
}
pub(crate) async fn capture(
    mut stream: impl AsyncRead + Unpin,
    logs: CommandLogs,
    index: usize,
) -> std::io::Result<()> {
    let mut buf = [0u8; 8192];
    let mut notified: Option<std::time::Instant> = None;
    loop {
        let n = stream.read(&mut buf).await?;
        if n == 0 {
            return Ok(());
        }
        let mut streams = logs.streams.lock().unwrap_or_else(|e| e.into_inner());
        let pipe = &mut streams[index];
        if let Some(sink) = &mut pipe.sink {
            let _ = sink.write_all(&buf[..n]);
        }
        pipe.total = pipe.total.saturating_add(n as u64);
        let keep = n.min(65536 - pipe.bytes.len());
        if logs.rolling {
            pipe.bytes.drain(..n - keep);
            pipe.bytes.extend(&buf[..n]);
        } else {
            pipe.bytes.extend(&buf[..keep]);
            if logs.updates.is_some() {
                pipe.tail
                    .drain(..(pipe.tail.len() + n).saturating_sub(65536));
                pipe.tail.extend(&buf[..n]);
            }
        }
        drop(streams);
        if let Some(updates) = &logs.updates
            && notified.is_none_or(|t| t.elapsed() >= std::time::Duration::from_millis(200))
        {
            notified = Some(std::time::Instant::now());
            updates.send_modify(|n| *n = n.wrapping_add(1));
        }
    }
}

#[cfg(unix)]
pub(crate) struct Group(pub(crate) u32);
#[cfg(unix)]
impl Drop for Group {
    fn drop(&mut self) {
        use nix::{
            sys::signal::{Signal, killpg},
            unistd::Pid,
        };
        if let Ok(pid) = i32::try_from(self.0)
            && pid > 0
        {
            let _ = killpg(Pid::from_raw(pid), Signal::SIGKILL);
        }
    }
}

fn unknown() -> ToolResult {
    ToolResult {
        outcome: Outcome::Interrupted,
        ..ToolResult::error("command outcome unknown")
    }
}

#[async_trait]
impl Tool for Shell {
    fn deferred_command_lease(
        &self,
        ctx: &ToolContext<'_>,
    ) -> Option<&Arc<tokio::sync::Mutex<()>>> {
        if !ctx.run.origin.async_tasks
            || ctx.run.origin.plan
            || !parse::<Args>(&ctx.call.arguments).ok()?.background
        {
            return None;
        }
        self.background.as_ref()?.command_lease()
    }

    async fn invoke(&self, ctx: &ToolContext<'_>) -> ToolResult {
        let Ok(input) = parse::<Args>(&ctx.call.arguments) else {
            return ToolResult::error("invalid shell arguments");
        };
        let Ok(key) = self.workspace.key(&input.working_directory) else {
            return ToolResult::error("invalid working directory");
        };
        if input.command.trim().is_empty()
            || input.command.contains('\0')
            || input.command.len() > 65536
        {
            return ToolResult::error("invalid command");
        }
        let (max, handle) = if self.workspace.desktop {
            let Ok(dir) = self.workspace.directory(&key) else {
                return ToolResult::error("working directory unavailable");
            };
            (900, Arc::new(dir))
        } else {
            let Some((_, _, max, handle)) = self
                .grants
                .iter()
                .find(|(cmd, cwd, _, _)| *cmd == input.command && *cwd == key)
            else {
                return ToolResult::error("command or working directory not authorized");
            };
            (*max, handle.clone())
        };
        let seconds = input.timeout_seconds.unwrap_or(180);
        if !(1..=900).contains(&seconds) {
            return ToolResult::error("invalid timeout_seconds");
        }
        let job = AuthorizedCommand {
            workspace: self.workspace.clone(),
            directory: key,
            handle,
            command: input.command,
            seconds: seconds.min(max),
        };
        if input.background {
            if let Some(background) = &self.background
                && ctx.run.origin.async_tasks
                && !ctx.run.origin.plan
            {
                return background.dispatch(ctx, job).await;
            }
            return ToolResult::error("background execution is unavailable in this session");
        }
        if let Some(owner) = &self.background {
            return owner.inline(ctx, job).await;
        }
        job.run_inline(ctx.run, CommandLogs::default()).await
    }
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn bind_directory(command: &mut Command, directory: Arc<Dir>) {
    use std::os::fd::AsRawFd;
    // SAFETY: The closure owns the live directory descriptor. Between fork
    // and exec it only calls async-signal-safe fchdir and maps the raw errno
    // without allocation, locks or unwinding. Never resolve the name again.
    unsafe {
        command.pre_exec(move || {
            nix::unistd::fchdir(directory.as_raw_fd())
                .map_err(|errno| std::io::Error::from_raw_os_error(errno as i32))
        });
    }
}

impl AuthorizedCommand {
    pub fn description(&self) -> (String, String, u64) {
        (
            self.command.chars().take(8192).collect(),
            self.workspace
                .absolute(&self.directory)
                .components()
                .collect::<std::path::PathBuf>()
                .to_string_lossy()
                .into_owned(),
            self.seconds,
        )
    }
    pub async fn run(self, cancel: &CancellationToken, logs: CommandLogs) -> ToolResult {
        self.execute(cancel, None, logs).await
    }
    pub async fn run_inline(
        self,
        ctx: &tuka_runtime::RunContext<'_>,
        logs: CommandLogs,
    ) -> ToolResult {
        self.execute(ctx.cancel, ctx.turn_cancel, logs).await
    }
    async fn execute(
        self,
        cancel: &CancellationToken,
        outer: Option<&CancellationToken>,
        logs: CommandLogs,
    ) -> ToolResult {
        let key = self.directory;
        let Ok(()) = self.workspace.verify_directory(&key, &self.handle) else {
            return ToolResult::error("working directory unavailable");
        };
        let mut command = Command::new(PROGRAM);
        #[cfg(target_os = "macos")]
        command.args(["-f", "-c"]);
        #[cfg(all(unix, not(target_os = "macos")))]
        command.args(["--noprofile", "--norc", "-c"]);
        #[cfg(windows)]
        command.args(["-NoLogo", "-NonInteractive", "-NoProfile", "-Command"]);
        #[cfg(unix)]
        {
            command.process_group(0);
            bind_directory(&mut command, self.handle);
        }
        #[cfg(not(unix))]
        command.current_dir(self.workspace.absolute(&key));
        #[cfg(unix)]
        let script = if self.workspace.desktop {
            format!("umask 077\n{}", self.command)
        } else {
            self.command
        };
        #[cfg(not(unix))]
        let script = self.command;
        command
            .arg(script)
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for key in [
            "PATH",
            "HOME",
            "USERPROFILE",
            "SYSTEMROOT",
            "COMSPEC",
            "PATHEXT",
            "TEMP",
            "TMPDIR",
            "TMP",
            "LANG",
            "LC_ALL",
            "TZ",
            "http_proxy",
            "https_proxy",
            "all_proxy",
            "no_proxy",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "NO_PROXY",
        ] {
            if let Some(v) = std::env::var_os(key) {
                command.env(key, v);
            }
        }
        if self.workspace.desktop {
            tokio::select! {
                _=tuka_host::ready()=>{},
                _=cancel.cancelled()=>return ToolResult::error("cancelled before command"),
            }
            command.envs(&*tuka_host::local());
        }
        if cancel.is_cancelled() {
            return ToolResult::error("cancelled before command");
        }
        let Ok(mut child) = command.spawn() else {
            return ToolResult::error("could not start command");
        };
        #[cfg(unix)]
        let group = Group(child.id().unwrap_or_default());
        let (Some(out), Some(err)) = (child.stdout.take(), child.stderr.take()) else {
            return unknown();
        };
        let mut stdout = tokio::spawn(capture(out, logs.clone(), 0));
        let mut stderr = tokio::spawn(capture(err, logs.clone(), 1));
        let mut timed_out = false;
        let status = tokio::select! {
            result=child.wait()=>result.ok(),
            _=cancel.cancelled()=>None,
            _=tokio::time::sleep(Duration::from_secs(self.seconds))=>{timed_out=true;None},
        };
        #[cfg(unix)]
        drop(group);
        if status.is_none() {
            let _ = child.start_kill();
            if !matches!(
                tokio::time::timeout(Duration::from_secs(5), child.wait()).await,
                Ok(Ok(_))
            ) {
                stdout.abort();
                stderr.abort();
                return unknown();
            }
        }
        let Ok((Ok(Ok(())), Ok(Ok(())))) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(&mut stdout, &mut stderr)
        })
        .await
        else {
            stdout.abort();
            stderr.abort();
            return unknown();
        };
        let (out, a) = logs.snapshot(false);
        let (err, b) = logs.snapshot(true);
        if status.is_none() && !timed_out {
            // Only acknowledge an interrupt after the child is reaped and
            // both streams are drained. Uncertain termination still needs review.
            if let Some(outer) = outer
                && cancel.is_cancelled()
            {
                let mut result = if outer.is_cancelled() {
                    json!({"error":"命令已停止，停止前的修改可能已生效。","error_code":"cancelled","interrupted_by":"stop"})
                } else {
                    json!({"error":"interrupted: cancelled by user steering guidance","error_code":"cancelled","interrupted_by":"steer"})
                };
                if !out.is_empty() {
                    result["stdout"] = json!(out)
                }
                if !err.is_empty() {
                    result["stderr"] = json!(err)
                }
                if a > 65536 || b > 65536 {
                    result["truncated"] = json!(true)
                }
                return ToolResult::json(result);
            }
            return unknown();
        }
        let code = status.and_then(|s| s.code()).unwrap_or(-1);
        ToolResult::json(
            json!({"stdout":out,"stderr":err,"exit_code":code,"timed_out":timed_out,"truncated":a>65536||b>65536}),
        )
    }
}
#[cfg(all(unix, test))]
mod tests {
    use super::*;
    use std::fs;
    #[tokio::test]
    async fn command_is_bound_to_the_granted_directory() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("build");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("marker"), "bound").unwrap();
        let workspace = Arc::new(Workspace::new(&[temp.path().into()], &[]).unwrap());
        let directory = workspace.key("build").unwrap();
        let handle = Arc::new(workspace.directory(&directory).unwrap());
        let run = || AuthorizedCommand {
            workspace: workspace.clone(),
            directory: directory.clone(),
            handle: handle.clone(),
            command: "cat marker".into(),
            seconds: 5,
        };
        let out = run()
            .run(&CancellationToken::new(), CommandLogs::default())
            .await;
        assert_eq!(out.body["stdout"], "bound");
        let queued = run();
        fs::rename(&dir, temp.path().join("old")).unwrap();
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("marker"), "replaced").unwrap();
        let out = queued
            .run(&CancellationToken::new(), CommandLogs::default())
            .await;
        assert!(out.body["error"].is_string() && out.body.get("stdout").is_none());
    }
}

#[test]
fn nullable_arguments_match_declaration() {
    serde_json::from_value::<Args>(crate::nullable_args("shell")).unwrap();
}
