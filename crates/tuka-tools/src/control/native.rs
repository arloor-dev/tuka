use super::*;
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
};
use tuka_runtime::CancellationToken;

pub(super) struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
    pub timed_out: bool,
}
impl Output {
    pub fn view(&self) -> Value {
        let mut obj = json!({"stdout":self.stdout,"exit_code":self.code});
        if !self.stderr.is_empty() {
            obj["stderr"] = json!(self.stderr)
        }
        if self.truncated {
            obj["truncated"] = json!(true)
        }
        if self.timed_out {
            obj["timed_out"] = json!(true)
        }
        obj
    }
}
async fn read(mut pipe: impl AsyncRead + Unpin, max: usize) -> Result<(String, bool)> {
    let mut data = Vec::new();
    let mut buffer = [0; 8192];
    let mut truncated = false;
    loop {
        let n = pipe
            .read(&mut buffer)
            .await
            .map_err(|_| Error::Unresolved)?;
        if n == 0 {
            break;
        }
        let m = (max - data.len()).min(n);
        truncated |= m < n;
        data.extend_from_slice(&buffer[..m]);
    }
    Ok((String::from_utf8_lossy(&data).trim().into(), truncated))
}
pub(super) async fn execute(
    mut command: Command,
    input: &str,
    max: usize,
    cancel: &CancellationToken,
    deadline: tokio::time::Instant,
) -> Result<Output> {
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    command
        .kill_on_drop(true)
        .stdin(if input.is_empty() {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    let mut child = command.spawn().map_err(|_| Error::Transport)?;
    #[cfg(unix)]
    let _group = crate::shell::Group(child.id().unwrap_or_default());
    let stdout = child.stdout.take().ok_or(Error::Unresolved)?;
    let stderr = child.stderr.take().ok_or(Error::Unresolved)?;
    let input_pipe = child.stdin.take();
    let write = async {
        if let Some(mut pipe) = input_pipe {
            pipe.write_all(input.as_bytes())
                .await
                .map_err(|_| Error::Unresolved)?;
        }
        Ok::<(), Error>(())
    };
    let wait = async {
        let (status, (stdout, a), (stderr, b), _) = tokio::try_join!(
            async { child.wait().await.map_err(|_| Error::Unresolved) },
            read(stdout, max),
            read(stderr, max),
            write
        )?;
        Ok(Output {
            code: status.code().unwrap_or(-1),
            stdout,
            stderr,
            truncated: a || b,
            timed_out: false,
        })
    };
    tokio::select! {
        biased;
        _=cancel.cancelled()=>Err(Error::Cancelled),
        result=tokio::time::timeout_at(deadline,wait)=>result.unwrap_or_else(|_|Ok(Output{code:-1,stdout:String::new(),stderr:String::new(),timed_out:true,truncated:false}))
    }
}
pub(super) fn command(bin: &Path, dir: &Path) -> Command {
    let mut cmd = Command::new(bin);
    cmd.current_dir(dir)
        .env_clear()
        .envs(tuka_host::local().iter().filter(|(key, _)| {
            !key.to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("AGENT_BROWSER_")
        }));
    cmd
}

fn allowed(args: &[String]) -> Result<bool> {
    let cmd = args.first().ok_or(Error::Input)?.as_str();
    let write = match cmd {
        "doctor" | "windows" | "list-windows" | "snapshot" | "screenshot" | "capture" => false,
        "click" | "fill" | "key" | "type" | "scroll" | "show" | "restore-focus" => true,
        _ => return Err(Error::Denied),
    };
    for arg in args {
        let lower = arg.trim().to_ascii_lowercase();
        if matches!(
            lower.split('=').next(),
            Some("--allow-sensitive" | "--mode" | "--background" | "--activate")
        ) {
            return Err(Error::Denied);
        }
        if cfg!(target_os = "macos") && arg.starts_with('-') {
            match arg.as_str() {
                "--right" | "--double" if cmd == "click" => (),
                "--no-restore-focus" if write && cmd != "restore-focus" => (),
                "--window" | "-w" | "--pid" | "--app" | "-a" | "--title" | "-t" | "--out"
                | "-o" | "--query" | "-q" | "--max-nodes" | "--max-depth" | "--on-screen"
                | "--interactive" | "--no-text" | "--diff" | "--bounds" | "--with-bounds"
                | "--grid" | "--annotate" | "--retina" | "--wait" | "--wait-ms"
                | "--screenshot" | "--direction" | "--amount" => (),
                _ => return Err(Error::Denied),
            }
        }
    }
    Ok(write)
}
fn screenshot(args: &mut Vec<String>, root: &Path, seq: u64) -> Result<Option<PathBuf>> {
    let capture = matches!(args[0].as_str(), "screenshot" | "capture");
    let mut dest = None;
    let mut i = 1;
    while i < args.len() {
        let (flag, val) = args[i]
            .split_once('=')
            .map_or((args[i].as_str(), None), |(k, v)| (k, Some(v)));
        if matches!(flag, "-o" | "--out" | "--screenshot") || (capture && !flag.starts_with('-')) {
            let prefix = val.map(|_| flag.to_owned());
            if val.is_none() && flag.starts_with('-') {
                i += 1
            }
            let name = val
                .or_else(|| args.get(i).map(String::as_str))
                .ok_or(Error::Input)?;
            let file = Path::new(name)
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or(Error::Input)?;
            let path = root.join(format!("shot-{seq}-{file}"));
            args[i] = if let Some(option) = prefix {
                format!("{option}={}", path.display())
            } else {
                path.to_string_lossy().into_owned()
            };
            dest = Some(path);
        } else if val.is_none()
            && matches!(
                flag,
                "--window" | "-w" | "--app" | "-a" | "--title" | "-t" | "--pid"
            )
        {
            i += 1
        }
        i += 1;
    }
    if capture && dest.is_none() {
        let path = root.join(format!("shot-{seq}.png"));
        args.extend(["-o".to_owned(), path.to_string_lossy().into_owned()]);
        dest = Some(path)
    }
    Ok(dest)
}
impl Controller {
    pub(super) async fn computer_command(
        &self,
        ctx: &ToolContext<'_>,
        mut args: Vec<String>,
        seconds: u64,
    ) -> Result<Value> {
        if args.is_empty() || args.len() > 64 || args.iter().any(|v| v.contains('\0')) {
            return Err(Error::Input);
        }
        if matches!(
            args[0].trim().to_ascii_lowercase().as_str(),
            "win-ctl" | "win-ctl.exe" | "mac-ctl"
        ) {
            args.remove(0);
        }
        let write = allowed(&args)?;
        let lease = self.driver.lease().ok_or(Error::Denied)?;
        let seq = lease.progress(&args[0], "");
        let bin = &self.driver.binary;
        let dir = &self.screen.directory;
        let path = screenshot(&mut args, dir, seq)?;
        let mut cmd = command(bin, dir);
        let deadline = tokio::time::Instant::now()
            + Duration::from_secs(if seconds == 0 { 45 } else { seconds.min(180) });
        if write && cfg!(target_os = "macos") {
            let mut probe = command(bin, dir);
            probe.arg("capabilities");
            let cap = execute(probe, "", 64 << 10, ctx.run.cancel, deadline).await?;
            if cap.code != 0
                || cap.truncated
                || cap.timed_out
                || cap.stdout != "background-first-v5"
            {
                return Err(Error::Unsupported);
            }
        }
        if matches!(
            args[0].as_str(),
            "click" | "fill" | "scroll" | "key" | "type"
        ) && let Some(m) = &self.driver.managed
            && let Some(addr) = m.overlay.address(bin, lease, "").await
        {
            cmd.env("TUKA_COMPUTER_OVERLAY_ADDR", addr);
        }
        cmd.args(&args);
        let managed = self.driver.managed.as_ref().ok_or(Error::Denied)?;
        let attempt = managed.journal.command(
            Device::Computer,
            seq,
            1,
            &args,
            if seconds == 0 { 45 } else { seconds.min(180) },
            path.as_deref(),
        );
        let output = execute(cmd, "", 64 << 10, ctx.run.cancel, deadline).await;
        attempt.finish(&output);
        let output = output?;
        let mut body = output.view();
        if output.code == 0
            && let Some(path) = path
        {
            self.attach_shot(ctx, &path, &mut body);
        }
        Ok(body)
    }
    pub(super) fn attach_shot(&self, ctx: &ToolContext<'_>, path: &Path, body: &mut Value) {
        body["screenshot_path"] = json!(path);
        if let Ok((w, h)) = self.screen.record(ctx, path) {
            body["image_width"] = json!(w);
            body["image_height"] = json!(h);
            if self.screen.enabled {
                body["vision_attached"] = json!(true);
            }
        }
    }
}
