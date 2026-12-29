use super::super::native::{Output, execute};
use super::*;
use tokio::process::Command;

// Agent-browser derives its default Unix socket from HOME. For long
// per-user profiles keep the shared daemon reachable across runs, including
// when a live session is released but the browser is intentionally left open.
#[cfg(unix)]
fn short_socket_dir(name: &str) -> Result<Option<PathBuf>> {
    use std::{
        fs,
        os::unix::fs::{DirBuilderExt, MetadataExt},
    };
    let Some(home) = tuka_host::var_os("HOME") else {
        return Ok(None);
    };
    let limit = if cfg!(target_os = "linux") { 107 } else { 103 };
    let path = Path::new(&home)
        .join(".agent-browser")
        .join(format!("{name}.sock"));
    if path.as_os_str().as_encoded_bytes().len() <= limit {
        return Ok(None);
    }
    let uid = nix::unistd::geteuid().as_raw();
    let hash = format!("{:x}", Sha256::digest(home.as_encoded_bytes()));
    let dir = Path::new("/tmp").join(format!("tuka-ab-{uid}-{}", &hash[..16]));
    if let Err(e) = fs::DirBuilder::new().mode(0o700).create(&dir)
        && e.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(Error::Storage);
    }
    let meta = dir.symlink_metadata().map_err(|_| Error::Storage)?;
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        return Err(Error::Denied);
    }
    Ok(Some(dir))
}

impl Session {
    fn command(&self) -> Result<Command> {
        let mut cmd = profile::command(&self.cli);
        if let Some(socket) = &self.socket {
            cmd.env("AGENT_BROWSER_SOCKET_DIR", socket.path());
        }
        #[cfg(unix)]
        if self.socket.is_none()
            && let Some(dir) = short_socket_dir(&self.name)?
        {
            cmd.env("AGENT_BROWSER_SOCKET_DIR", dir);
        }
        cmd.args(["--session", &self.name]);
        Ok(cmd)
    }
    pub(super) async fn close(&self) -> bool {
        let Ok(mut cmd) = self.command() else {
            return false;
        };
        cmd.arg("close");
        execute(
            cmd,
            "",
            64 << 10,
            &CancellationToken::new(),
            tokio::time::Instant::now() + Duration::from_secs(5),
        )
        .await
        .is_ok_and(|out| out.code == 0 && !out.timed_out)
    }
    pub(super) async fn connect(&self, cancel: &CancellationToken) -> Result<()> {
        let mut pin = self.mode() != STAGED;
        loop {
            let mut cmd = self.command()?;
            if pin {
                cmd.arg("--pin-tab");
            }
            cmd.args(["connect", &self.url]);
            let end = tokio::time::Instant::now() + Duration::from_secs(if pin { 60 } else { 20 });
            let res = execute(cmd, "", 64 << 10, cancel, end).await?;
            if res.timed_out {
                return Err(Error::Timeout);
            }
            if res.code == 0 {
                return Ok(());
            }
            let error = format!("{}\n{}", res.stdout, res.stderr).to_lowercase();
            if pin
                && error.contains("--pin-tab")
                && (error.contains("unknown") || error.contains("unexpected"))
            {
                pin = false;
                continue;
            }
            return Err(Error::Transport);
        }
    }
    async fn run(
        &self,
        args: &[String],
        input: &str,
        dir: Option<&Path>,
        seconds: u64,
        cancel: &CancellationToken,
    ) -> Result<Output> {
        if self.bridge.as_ref().is_some_and(|b| !b.authorized()) {
            return Err(Error::Denied);
        }
        let mut cmd = self.command()?;
        cmd.args(["--cdp", &self.url]);
        if self.mode() != STAGED {
            cmd.arg("--pin-tab");
        }
        cmd.args(args);
        if let Some(dir) = dir {
            cmd.env("AGENT_BROWSER_SCREENSHOT_DIR", dir);
        }
        let mut out = execute(
            cmd,
            input,
            64 << 10,
            cancel,
            tokio::time::Instant::now() + Duration::from_secs(seconds),
        )
        .await?;
        out.stderr = out.stderr.replace(&self.url, "<cdp>");
        out.stdout = out.stdout.replace(&self.url, "<cdp>");
        Ok(out)
    }
    async fn host(&self, args: &[&str], cancel: &CancellationToken) -> Result<String> {
        let args = args.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let result = self.run(&args, "", None, 8, cancel).await?;
        if result.timed_out || result.code != 0 {
            return Err(Error::Transport);
        }
        Ok(result.stdout)
    }
    pub(super) async fn select_group(
        &self,
        group: &Value,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let info = self
            .bridge
            .as_ref()
            .ok_or(Error::Unsupported)?
            .prepare(group)
            .await?;
        if info["type"] != "tab_group_result" {
            return Err(Error::Unsupported);
        }
        if info["found"] == true
            && let Some(target) = info["targetId"].as_str().filter(|id| !id.is_empty())
        {
            let (id, active) = self
                .host(&["tab", "list", "--json"], cancel)
                .await
                .ok()
                .and_then(|v| group::tab_ref(&v, target))
                .unwrap_or_else(|| (target.to_owned(), false));
            if active || self.host(&["tab", &id], cancel).await.is_ok() {
                return Ok(());
            }
        }
        self.host(&["tab", "new"], cancel).await.map(|_| ())
    }
}
fn validate(mut args: Vec<String>) -> Result<Vec<String>> {
    if args.len() > 64 || args.iter().any(|a| a.contains('\0')) {
        return Err(Error::Input);
    }
    if args.first().is_some_and(|a| a == "agent-browser") {
        args.remove(0);
    }
    let sub = args
        .iter()
        .find(|a| !a.starts_with('-') && !a.trim().is_empty())
        .ok_or(Error::Input)?;
    if matches!(
        sub.trim().to_ascii_lowercase().as_str(),
        "connect"
            | "install"
            | "upgrade"
            | "dashboard"
            | "mcp"
            | "chat"
            | "plugin"
            | "profiles"
            | "close"
    ) {
        return Err(Error::Denied);
    }
    for arg in &args {
        let k = arg
            .trim()
            .split('=')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if matches!(
            k.as_str(),
            "--session"
                | "--session-name"
                | "--namespace"
                | "--cdp"
                | "--pin-tab"
                | "--no-pin-tab"
                | "--executable-path"
                | "--profile"
                | "--auto-connect"
                | "--provider"
                | "-p"
                | "--config"
                | "--restore"
                | "--state"
                | "--all"
                | "--screenshot-dir"
        ) {
            return Err(Error::Denied);
        }
    }
    Ok(args)
}
fn path_like(value: &str) -> bool {
    let s = value.trim();
    if let Some(ext) = Path::new(s).extension().and_then(|s| s.to_str())
        && matches!(
            ext.to_ascii_lowercase().as_str(),
            "png" | "jpg" | "jpeg" | "gif" | "webp"
        )
    {
        return true;
    }
    if ["/", "~/", "~\\", "./", ".\\", "../", "..\\"]
        .iter()
        .any(|p| s.starts_with(p))
        || s.as_bytes().get(1) == Some(&b':')
            && s.as_bytes()
                .get(2)
                .is_some_and(|c| matches!(c, b'/' | b'\\'))
    {
        return true;
    }
    !s.starts_with(['@', '#', '.', '[', ':', '>', '+', '*'])
        && !s.contains(|c| r#"[]()="'>, :"#.contains(c))
        && s.contains(['/', '\\'])
}
fn normalize(args: &mut Vec<String>, shots: &Path, seq: u64) -> Option<PathBuf> {
    if !args[0].eq_ignore_ascii_case("screenshot") {
        return None;
    }
    let mut positional = vec![];
    let mut skip = false;
    for (i, arg) in args.iter().enumerate().skip(1) {
        if skip {
            skip = false;
            continue;
        }
        if arg.starts_with('-') {
            skip = matches!(
                arg.as_str(),
                "--screenshot-format"
                    | "--screenshot-quality"
                    | "--threshold"
                    | "--selector"
                    | "-s"
            );
        } else {
            positional.push(i)
        }
    }
    let index = match positional.as_slice() {
        [i] if path_like(&args[*i]) => Some(*i),
        [_, i, ..] => Some(*i),
        _ => None,
    };
    let dest = if let Some(i) = index {
        let file = args[i].rsplit(['/', '\\']).next().unwrap_or_default();
        let p = shots.join(format!("shot-{seq}-{file}"));
        args[i] = p.to_string_lossy().into_owned();
        p
    } else {
        let p = shots.join(format!("shot-{seq}.png"));
        args.push(p.to_string_lossy().into_owned());
        p
    };
    Some(dest)
}
fn note(summary: &str, args: &[String]) -> String {
    let clean = summary
        .replace(char::is_control, " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let lower = clean.to_lowercase();
    let action = args[0].to_ascii_lowercase();
    let confidential = matches!(action.as_str(), "cookies" | "storage" | "auth")
        || [
            "://",
            "bearer ",
            "authorization",
            "token=",
            "password=",
            "secret=",
            "cookie=",
        ]
        .iter()
        .any(|s| lower.contains(s))
        || matches!(
            action.as_str(),
            "type" | "keyboard" | "fill" | "inserttext" | "find"
        ) && args
            .iter()
            .skip(1)
            .any(|s| s.chars().count() >= 4 && clean.contains(s));
    if !confidential && !clean.is_empty() {
        return clean.chars().take(64).collect();
    }
    match action.as_str() {
        "open" | "goto" | "navigate" => "打开网页",
        "click" => "点击元素",
        "dblclick" => "双击元素",
        "hover" => "悬停元素",
        "fill" | "type" => "输入文本",
        "select" => "选择下拉项",
        "find" => "定位并操作元素",
        "key" | "keyboard" | "press" => "按键操作",
        "scroll" => "滚动页面",
        "snapshot" => "读取页面结构",
        "screenshot" => "截取页面",
        "tab" => "切换标签页",
        "wait" => "等待页面",
        "get" => "读取页面信息",
        _ => "操作浏览器",
    }
    .to_owned()
}
impl Controller {
    pub(in crate::control) async fn browser_command(
        &self,
        ctx: &ToolContext<'_>,
        args: Vec<String>,
        seconds: u64,
        summary: &str,
        input: &str,
    ) -> Result<Value> {
        if !(1..=180).contains(&seconds) || input.len() > 64 << 10 {
            return Err(Error::Input);
        }
        let mut args = validate(args)?;
        let active = self.driver.active().ok_or(Error::Denied)?;
        let session = &active.session;
        let dir = &self.screen.directory;
        let cancel = ctx.run.cancel;
        let seq = active.lease.progress(&args[0], "");
        let shot = normalize(&mut args, dir, seq);
        if let Some(bridge) = &session.bridge {
            if !bridge.authorized() {
                bridge.wait_connected(Duration::from_secs(3)).await?;
                bridge.grant(&active.lease, true).await?;
            }
            bridge.note(&note(summary, &args));
        }
        let managed = self.driver.managed.as_ref().ok_or(Error::Denied)?;
        let run = async |n| {
            let attempt =
                managed
                    .journal
                    .command(Device::Browser, seq, n, &args, seconds, shot.as_deref());
            let output = session.run(&args, input, Some(dir), seconds, cancel).await;
            attempt.finish(&output);
            output
        };
        let mut result = run(1).await?;
        if let Some(bridge) = &session.bridge
            && (result.code != 0 || result.timed_out)
            && !cancel.is_cancelled()
        {
            let error = format!("{}\n{}", result.stderr, result.stdout).to_ascii_lowercase();
            let transient = !error.contains("tab_gone")
                && ([
                    "unknown or detached sessionid",
                    "browser extension not connected",
                    "client session reset",
                    "503 service unavailable",
                    "connection closed",
                    "connection reset",
                    "connection refused",
                    "session closed",
                    "target closed",
                    "broken pipe",
                    "unexpected eof",
                ]
                .iter()
                .any(|s| error.contains(s))
                    || error.contains("websocket")
                        && [
                            "closed",
                            "disconnect",
                            "error",
                            "reset",
                            "eof",
                            "failed",
                            "broken",
                        ]
                        .iter()
                        .any(|s| error.contains(s)));
            if transient || result.timed_out {
                bridge.reset();
                let recovered = tokio::select! {biased; _=cancel.cancelled()=>return Err(Error::Cancelled),ok=async{
                    let _=bridge.probe().await;
                    bridge.wait_connected(Duration::from_secs(3)).await.is_ok() &&
                        bridge.grant(&active.lease,true).await.is_ok()
                }=>ok};
                if recovered {
                    // Preserve the Go extension contract: only CLI timeouts
                    // restrict replay to reads. A transient disconnect retries
                    // the original command once, after the control grant.
                    let read = matches!(
                        args[0].trim().to_ascii_lowercase().as_str(),
                        "get" | "snapshot" | "read" | "screenshot"
                    ) || args[0].trim().eq_ignore_ascii_case("tab")
                        && args
                            .get(1)
                            .is_some_and(|a| a.trim().eq_ignore_ascii_case("list"));
                    if !result.timed_out || read {
                        if let Ok(second) = run(2).await {
                            result = second
                        }
                    } else {
                        let note = "[tuka] CDP bridge connection timed out and was automatically reset; retry or inspect current page state.";
                        result.stderr = if result.stderr.trim().is_empty() {
                            note.to_owned()
                        } else {
                            format!("{}\n{note}", result.stderr.trim_end_matches('\n'))
                        }
                    }
                }
            }
        }
        let mut body = result.view();
        if result.code == 0
            && let Some(path) = shot
        {
            let full = args.iter().any(|s| matches!(s.as_str(), "--full" | "-f"));
            let selector = args
                .iter()
                .any(|s| matches!(s.split('=').next(), Some("-s" | "--selector")))
                || args
                    .iter()
                    .skip(1)
                    .filter(|s| !s.starts_with('-') && !path_like(s))
                    .count()
                    > args
                        .iter()
                        .filter(|s| {
                            matches!(
                                s.as_str(),
                                "--screenshot-quality" | "--screenshot-format" | "--threshold"
                            )
                        })
                        .count();
            let mut label = if selector {
                "element screenshot"
            } else if full {
                "full-page screenshot"
            } else {
                "viewport screenshot"
            }
            .to_owned();
            if args.iter().any(|v| v == "--annotate") {
                label += " (annotated)"
            }
            body["screenshot_path"] = json!(path);
            let vp = session.viewport(cancel, !selector && !full).await;
            if let Ok((w, h)) = self.screen.save(ctx, &path, None, vp.clone(), &label) {
                body["image_width"] = json!(w);
                body["image_height"] = json!(h);
                if let Some(v) = vp {
                    body["viewport"] = v
                }
                if self.screen.enabled {
                    body["vision_attached"] = json!(true)
                }
            }
        }
        Ok(body)
    }
}
fn strip(raw: &str) -> String {
    raw.lines()
        .map(str::trim)
        .filter(|l| {
            !(l.starts_with("--- AGENT_BROWSER_") || l.starts_with("--- END_AGENT_BROWSER_"))
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .into()
}
impl Session {
    async fn viewport(&self, token: &CancellationToken, mapped: bool) -> Option<Value> {
        let cmd=vec!["eval".into(),"JSON.stringify({w:window.innerWidth,h:window.innerHeight,dpr:window.devicePixelRatio||1,scrollX:Math.round(window.scrollX),scrollY:Math.round(window.scrollY),url:location.href,title:document.title})".into()];
        let output = self.run(&cmd, "", None, 3, token).await.ok()?;
        if output.code != 0 {
            return None;
        }
        let raw = strip(&output.stdout);
        let raw = serde_json::from_str::<String>(&raw).unwrap_or(raw);
        let info: Value = serde_json::from_str(&raw).ok()?;
        let w = info["w"].as_u64()?;
        let h = info["h"].as_u64()?;
        if w == 0 || h == 0 {
            return None;
        }
        Some(
            json!({"width":w,"height":h,"device_pixel_ratio":info["dpr"].as_f64().filter(|v|*v>0.).unwrap_or(1.0),
            "scroll_x":info["scrollX"].as_i64().unwrap_or_default(),"scroll_y":info["scrollY"].as_i64().unwrap_or_default(),
            "coordinate_mapped":mapped,"coordinate_unit":"CSS viewport px"}),
        )
    }
}
impl Driver {
    pub async fn page_meta(&self, body: &mut Value) {
        let Some(active) = self.active() else { return };
        let token = active.lease.token();
        if token.is_cancelled() {
            return;
        }
        for (key, k, len) in [("current_url", "url", 300), ("page_title", "title", 160)] {
            let args = vec!["get".to_owned(), k.to_owned()];
            if let Ok(v) = active.session.run(&args, "", None, 3, &token).await
                && v.code == 0
            {
                let text = strip(&v.stdout)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if !text.is_empty() {
                    body[key] = json!(text.chars().take(len).collect::<String>());
                }
            }
        }
    }
}
