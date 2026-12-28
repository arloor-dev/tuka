use super::*;
use crate::shell::{CommandLogs, capture};
use std::{process::Stdio, time::Duration};
use tokio::{process::Command, time::timeout};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    args: Vec<String>,
    timeout_seconds: Option<u64>,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    stdin: String,
}
fn screenshot(command: &str) -> bool {
    matches!(command, "screenshot" | "capture")
}

pub(super) fn validate(device: Device, args: &[String]) -> Result<()> {
    if args.is_empty()
        || args.len() > 128
        || args.iter().any(|s| s.len() > 16384 || s.contains('\0'))
    {
        return Err(Error::Input);
    }
    let command = args[0].as_str();
    let allowed = match device {
        Device::Computer => matches!(
            command,
            "doctor"
                | "windows"
                | "list-windows"
                | "snapshot"
                | "screenshot"
                | "capture"
                | "click"
                | "fill"
                | "key"
                | "type"
                | "scroll"
                | "show"
                | "restore-focus"
        ),
        Device::Browser => matches!(
            command,
            "snapshot"
                | "open"
                | "get"
                | "find"
                | "screenshot"
                | "click"
                | "dblclick"
                | "hover"
                | "fill"
                | "type"
                | "press"
                | "key"
                | "scroll"
                | "scrollintoview"
                | "wait"
                | "back"
                | "forward"
                | "reload"
                | "select"
                | "check"
                | "uncheck"
                | "focus"
                | "is"
                | "tab"
                | "console"
                | "errors"
        ),
    };
    if !allowed {
        return Err(Error::Denied);
    }
    for arg in &args[1..] {
        let s = arg.trim().to_ascii_lowercase();
        let flag = s.split('=').next().unwrap_or_default();
        if matches!(
            flag,
            "--allow-sensitive"
                | "--out"
                | "--output"
                | "--screenshot"
                | "--screenshot-dir"
                | "--session"
                | "--session-name"
                | "--namespace"
                | "--cdp"
                | "--pin-tab"
                | "--no-pin-tab"
                | "--executable-path"
                | "--profile"
                | "--auto-connect"
                | "--provider"
                | "--config"
                | "--restore"
                | "--state"
                | "--all"
                | "--stdin"
                | "--extensions"
                | "--extension"
                | "--headers"
                | "--proxy"
                | "--args"
        ) || flag.starts_with("-p")
            || flag.starts_with("-o")
        {
            return Err(Error::Denied);
        }
        // A browser screenshot always uses a host-created filename.
        if device == Device::Browser
            && screenshot(command)
            && !matches!(arg.as_str(), "--full" | "--annotate" | "--full-page")
        {
            return Err(Error::Denied);
        }
    }
    Ok(())
}

impl Controller {
    pub(super) async fn command(&self, ctx: &ToolContext<'_>) -> Result<Value> {
        let mut input: Input =
            serde_json::from_str(&ctx.call.arguments).map_err(|_| Error::Input)?;
        let seconds = input.timeout_seconds.unwrap_or(45);
        if self.driver.managed.is_some() && self.device == Device::Browser {
            return self
                .browser_command(ctx, input.args, seconds, &input.summary, &input.stdin)
                .await;
        }
        if self.driver.managed.is_some() && self.device == Device::Computer {
            if !input.stdin.is_empty() {
                return Err(Error::Input);
            }
            return self.computer_command(ctx, input.args, seconds).await;
        }
        if !(1..=180).contains(&seconds) || !input.stdin.is_empty() || input.summary.len() > 2048 {
            return Err(Error::Denied);
        }
        if input.args.first().is_some_and(|a| match self.device {
            Device::Browser => a == "agent-browser",
            Device::Computer => matches!(a.as_str(), "mac-ctl" | "win-ctl" | "win-ctl.exe"),
        }) {
            input.args.remove(0);
        }
        validate(self.device, &input.args)?;
        if !self.driver.calls.contains(&input.args) {
            return Err(Error::Denied);
        }
        let capture_image = screenshot(&input.args[0]);
        if capture_image && !self.screen.enabled {
            return Err(Error::Unsupported);
        }
        let driver = self.driver.clone();
        tokio::task::spawn_blocking(move || driver.verify())
            .await
            .map_err(|_| Error::Storage)??;
        let dir = self.screen.directory.as_path();
        let mut cli = Command::new(&self.driver.binary);
        cli.current_dir(dir)
            .env_clear()
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for key in [
            "PATH",
            "HOME",
            "USERPROFILE",
            "SYSTEMROOT",
            "LANG",
            "LC_ALL",
            "TEMP",
            "TMP",
            "TMPDIR",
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
            if let Some(value) = std::env::var_os(key) {
                cli.env(key, value);
            }
        }
        if self.device == Device::Browser {
            cli.arg("--session")
                .arg(&self.driver.session)
                .arg("--cdp")
                .arg(self.driver.cdp_port.ok_or(Error::Config)?.to_string())
                .arg("--pin-tab")
                .env("AGENT_BROWSER_SCREENSHOT_DIR", dir);
        }
        let shot = if capture_image {
            Some(self.screen.path("shot")?)
        } else {
            None
        };
        cli.args(&input.args);
        if let Some(path) = &shot {
            if self.device == Device::Computer {
                cli.arg("--out");
            }
            cli.arg(path);
        }
        #[cfg(unix)]
        cli.process_group(0);
        if ctx.run.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let mut child = cli.spawn().map_err(|_| Error::Storage)?;
        #[cfg(unix)]
        let group = crate::shell::Group(child.id().unwrap_or_default());
        let logs = CommandLogs::default();
        let mut out = tokio::spawn(capture(
            child.stdout.take().ok_or(Error::Unresolved)?,
            logs.clone(),
            0,
        ));
        let mut err = tokio::spawn(capture(
            child.stderr.take().ok_or(Error::Unresolved)?,
            logs.clone(),
            1,
        ));
        let status = tokio::select! {
            biased;
            _=ctx.run.cancel.cancelled()=>None,
            status=timeout(Duration::from_secs(seconds),child.wait())=>status.ok().and_then(|s|s.ok())
        };
        #[cfg(unix)]
        drop(group);
        if status.is_none() {
            let _ = child.start_kill();
            let _ = timeout(Duration::from_secs(5), child.wait()).await;
        }
        if !matches!(
            timeout(Duration::from_secs(2), async {
                tokio::join!(&mut out, &mut err)
            })
            .await,
            Ok((Ok(Ok(())), Ok(Ok(()))))
        ) {
            out.abort();
            err.abort();
            return Err(Error::Unresolved);
        }
        let code = status.and_then(|s| s.code()).ok_or(Error::Unresolved)?;
        let (stdout, n) = logs.snapshot(false);
        let (stderr, m) = logs.snapshot(true);
        let mut body = json!({"stdout":stdout,"exit_code":code});
        if !stderr.is_empty() {
            body["stderr"] = json!(stderr)
        }
        if n > stdout.len() as u64 || m > stderr.len() as u64 {
            body["truncated"] = json!(true)
        }
        if code == 0
            && let Some(path) = shot
        {
            match self.screen.record(ctx, &path) {
                Ok((w, h)) => {
                    body["screenshot_path"] = json!(path);
                    body["image_width"] = json!(w);
                    body["image_height"] = json!(h);
                    body["vision_attached"] = json!(true)
                }
                Err(_) => body["vision_attached"] = json!(false),
            }
        }
        Ok(body)
    }
}
