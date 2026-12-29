//! Per-parent control evidence. Only the command's user-visible arguments
//! enter the journal, never the CDP connection, process environment or images.
use super::*;
use chrono::{SecondsFormat, Utc};
use std::{collections::HashMap, fs::File, io::Write, sync::Mutex, time::Instant};
use tuka_runtime::{Change, Signal, Usage, message::CallId};

const PRIVATE: &str = "<redacted>";

fn bound(v: &mut Value) {
    match v {
        Value::String(s) if s.len() > 16 << 10 => {
            s.truncate(s.floor_char_boundary(16 << 10));
            s.push_str("\n<truncated>");
        }
        Value::Array(values) => values.iter_mut().for_each(bound),
        Value::Object(map) => {
            for (key, value) in map {
                if matches!(
                    key.to_ascii_lowercase().as_str(),
                    "password"
                        | "token"
                        | "access_token"
                        | "refresh_token"
                        | "authorization"
                        | "cookie"
                        | "cookies"
                        | "secret"
                        | "app_secret"
                        | "api_key"
                        | "base64"
                        | "inline_data"
                        | "inlinedata"
                ) {
                    *value = json!(PRIVATE);
                } else {
                    bound(value);
                }
            }
        }
        _ => {}
    }
}

fn cli_prefix(word: &str) -> bool {
    matches!(
        word.trim().to_ascii_lowercase().as_str(),
        "agent-browser" | "mac-ctl" | "win-ctl" | "win-ctl.exe"
    )
}

/// Public progress and saved steps show only the command verb, never its
/// operands, stdin, free-form summary or screenshot path.
pub fn step_action<'a>(tool: &'a str, input: &'a Value) -> &'a str {
    if !matches!(tool, "agent_browser" | "computer_ctl") {
        return tool;
    }
    let args = &input["args"];
    let index = usize::from(args[0].as_str().is_some_and(cli_prefix));
    args[index]
        .as_str()
        .map(str::trim)
        .filter(|v| {
            v.len() <= 40
                && v.starts_with(|c: char| c.is_ascii_alphabetic())
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        })
        .unwrap_or(tool)
}

fn cli_args(args: &[String]) -> (Vec<String>, bool) {
    let mut out = args.to_vec();
    if out.first().is_some_and(|s| cli_prefix(s)) {
        out.remove(0);
    }
    let Some(action) = out.first() else {
        return (out, false);
    };
    let private = match action.trim().to_ascii_lowercase().as_str() {
        "type" | "fill" | "select" => {
            let keep = if action.trim().eq_ignore_ascii_case("type") {
                1
            } else {
                2
            };
            for s in out.iter_mut().skip(keep) {
                *s = PRIVATE.into()
            }
            true
        }
        "eval" | "batch" | "cookies" | "storage" | "auth" | "set" | "upload" => {
            let digest = Sha256::digest(out[1..].join("\0"));
            out.truncate(1);
            out.push(format!("<redacted sha256:{digest:x}>"));
            true
        }
        "keyboard" => {
            if out
                .get(1)
                .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "type" | "inserttext"))
            {
                out.truncate(2);
                out.push(PRIVATE.to_owned());
            }
            true
        }
        _ => false,
    };
    for s in &mut out {
        s.truncate(s.floor_char_boundary(4096));
    }
    (out, private)
}

#[derive(Default)]
struct State {
    file: Option<File>,
    seq: u64,
    model: String,
    started: Option<Instant>,
    pending: HashMap<CallId, Pending>,
    tool_calls: u64,
    commands: u64,
    model_calls: u64,
    compactions: u64,
    steps: Vec<Value>,
    details: Vec<Value>,
}

pub(super) struct Journal {
    path: PathBuf,
    id: String,
    start: Instant,
    state: Mutex<State>,
}

struct Pending {
    step: u64,
    start: Instant,
    private: bool,
}
pub(super) struct Attempt<'a> {
    journal: &'a Journal,
    data: Value,
    start: Instant,
    private: bool,
}

impl Journal {
    pub fn open(shots: &Path, id: &str) -> Result<Self> {
        let path = shots.parent().ok_or(Error::Storage)?.join("events.jsonl");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&path).map_err(|_| Error::Storage)?;
        Ok(Self {
            path,
            id: id.to_owned(),
            start: Instant::now(),
            state: Mutex::new(State {
                file: Some(file),
                ..Default::default()
            }),
        })
    }
    fn record(&self, state: &mut State, kind: &str, mut data: Value) {
        bound(&mut data);
        state.seq += 1;
        let row = json!({"version":1,"run_id":self.id,"sequence":state.seq,"timestamp":Utc::now().to_rfc3339_opts(SecondsFormat::Nanos,true),"type":kind,"data":data});
        if let Some(f) = state.file.as_mut()
            && writeln!(f, "{row}").and_then(|_| f.sync_data()).is_err()
        {
            state.file = None;
        }
    }
    pub fn command(
        &self,
        device: Device,
        step: u64,
        attempt: u8,
        args: &[String],
        seconds: u64,
        path: Option<&Path>,
    ) -> Attempt<'_> {
        let (args, private) = cli_args(args);
        let mut s = self.state.lock().unwrap();
        s.commands += 1;
        let mut data = json!({"command_id":s.commands,"attempt":attempt});
        data[match device {
            Device::Computer => "computer_step",
            Device::Browser => "browser_step",
        }] = json!(step);
        let mut begin = data.clone();
        begin["args"] = json!(args);
        begin["source"] = json!(if step == 0 { "host" } else { "subagent" });
        begin["timeout_ms"] = json!(seconds * 1000);
        self.record(&mut s, "command_start", begin);
        data["screenshot_path"] = json!(path.unwrap_or_else(|| Path::new("")));
        Attempt {
            journal: self,
            data,
            start: Instant::now(),
            private,
        }
    }
    fn usage(&self, s: &mut State, u: Usage, phase: &str) {
        let mut usage = json!({});
        for (k, v) in [
            ("promptTokenCount", u.input),
            ("candidatesTokenCount", u.output),
            ("totalTokenCount", u.total),
            ("thoughtsTokenCount", u.reasoning),
            ("cachedContentTokenCount", u.cache_read),
        ] {
            if let Some(n) = v {
                usage[k] = json!(n)
            }
        }
        if usage.as_object().is_some_and(|v| !v.is_empty()) {
            let mut data = json!({"usage":usage,"phase":phase});
            if phase == "automation" {
                data["model_call"] = json!(s.model_calls)
            }
            self.record(s, "model_usage", data);
        }
    }
    fn model_end(&self, s: &mut State, status: &str, error: &str) {
        if let Some(start) = s.started.take() {
            self.record(s,"model_end",json!({"model_call":s.model_calls,"phase":"automation","duration_ms":start.elapsed().as_millis() as u64,"status":status,"error":error}));
        }
    }
    pub fn observe(&self, signal: &Signal<'_>) {
        let mut state = self.state.lock().unwrap();
        let s = &mut *state;
        match signal {
            Signal::Generating(_) => {
                s.model_calls += 1;
                s.started = Some(Instant::now());
                self.record(
                    s,
                    "model_start",
                    json!({"phase":"automation","model":s.model,"model_call":s.model_calls}),
                );
            }
            Signal::Generated(g) => {
                self.usage(s, g.usage, "automation");
                self.model_end(s, "completed", "");
            }
            Signal::ModelError(_, e) => self.model_end(
                s,
                if *e == Error::Cancelled {
                    "cancelled"
                } else {
                    "error"
                },
                &e.to_string(),
            ),
            Signal::Stopped(_) => self.model_end(s, "cancelled", ""),
            Signal::Compacting { count, measured } => self.record(
                s,
                "compaction_start",
                json!({"status":"compacting","event_count":count,"budget_before_tokens":measured}),
            ),
            Signal::CompactionFailed(e) => self.record(
                s,
                "compaction_end",
                json!({"status":"failed","error":e.to_string()}),
            ),
            Signal::Committed(e) => {
                if let Change::Summary {
                    usage, event_count, ..
                } = &e.change
                {
                    s.compactions += 1;
                    self.usage(s, *usage, "compaction");
                    self.record(
                        s,
                        "compaction_end",
                        json!({"status":"completed","event_id":e.id,"event_count":event_count}),
                    );
                }
            }
            Signal::ToolStarted(call) => {
                let raw = serde_json::from_str::<Value>(&call.arguments).unwrap_or_default();
                s.tool_calls += 1;
                let step = s.tool_calls;
                let action = step_action(&call.name, &raw);
                s.steps.push(json!({"step":step,"action":action}));
                let mut private = false;
                let arguments = if matches!(call.name.as_str(), "agent_browser" | "computer_ctl") {
                    let words = serde_json::from_value::<Vec<String>>(raw["args"].clone())
                        .unwrap_or_default();
                    let (args, secret) = cli_args(&words);
                    private = secret;
                    let mut entry = json!({"args":args,"timeout_seconds":raw["timeout_seconds"]});
                    if let Some(stdin) = raw["stdin"].as_str().filter(|v| !v.is_empty()) {
                        entry["stdin_bytes"] = json!(stdin.len());
                        entry["stdin"] = json!(PRIVATE);
                        entry["stdin_sha256"] = json!(format!("{:x}", Sha256::digest(stdin)));
                    }
                    entry
                } else {
                    raw
                };
                s.pending.insert(
                    call.id.clone(),
                    Pending {
                        step,
                        start: Instant::now(),
                        private,
                    },
                );
                self.record(
                    s,
                    "tool_start",
                    json!({"step":step,"call_id":call.id,"tool":call.name,"arguments":arguments}),
                );
            }
            Signal::ToolFinished(output, _) => self.tool_end(s, output),
            _ => {}
        }
    }
    fn tool_end(&self, s: &mut State, output: &Output) {
        let Some(Pending {
            step,
            start,
            private,
        }) = s.pending.remove(&output.id)
        else {
            return;
        };
        let mut result = serde_json::from_str::<Value>(&output.body).unwrap_or_default();
        if private {
            for key in ["stdout", "stderr", "error"] {
                if let Some(v) = result.get_mut(key) {
                    *v = json!(PRIVATE)
                }
            }
        }
        if let Some(path) = result["screenshot_path"]
            .as_str()
            .or_else(|| result["crop_path"].as_str())
            .filter(|v| !v.is_empty())
        {
            s.steps[step as usize - 1]["screenshot_path"] = json!(path);
            let mut detail = json!({"path":path,"step":step,"kind":if output.name=="crop_screenshot"{"crop"}else{"screenshot"}});
            for (from, to) in [("image_width", "width"), ("image_height", "height")] {
                if let Some(v) = result.get(from) {
                    detail[to] = v.clone()
                }
            }
            s.details.push(detail);
        }
        if output.aborted || result.get("error").is_some() {
            self.record(
                s,
                "tool_error",
                json!({"call_id":output.id,"tool":output.name,"failure":result}),
            );
        }
        self.record(s,"tool_end",json!({"call_id":output.id,"tool":output.name,"step":step,"duration_ms":start.elapsed().as_millis() as u64,"result":result}));
    }
    fn finish(&self, body: &mut Value, reason: &str, selected: &[Selected]) {
        let mut state = self.state.lock().unwrap();
        let s = &mut *state;
        body["trace_path"] = json!(&self.path);
        body["steps"] = json!(s.steps.len());
        if !s.steps.is_empty() {
            body["step_records"] = json!(&s.steps)
        }
        if !s.details.is_empty() {
            body["screenshots"] = json!(s.details.iter().map(|v| &v["path"]).collect::<Vec<_>>());
            body["screenshot_details"] = json!(&s.details);
        }
        selected_paths(body, selected);
        let status = match reason {
            "human_takeover" => "handed_over",
            "interrupted" => "partial",
            v => v,
        };
        self.record(s,"run_end",json!({"status":status,"duration_ms":self.start.elapsed().as_millis() as u64,"output":body,"tool_calls":s.tool_calls,"command_attempts":s.commands,"model_calls":s.model_calls,"compactions":s.compactions}));
        if s.file.take().is_none() {
            body["trace_error"] = json!("failed to persist control trace")
        }
    }
}

impl Attempt<'_> {
    pub fn finish(mut self, result: &Result<native::Output>) {
        let data = &mut self.data;
        data["duration_ms"] = json!(self.start.elapsed().as_millis() as u64);
        match result {
            Ok(out) => {
                data["exit_code"] = json!(out.code);
                data["truncated"] = json!(out.truncated);
                data["timed_out"] = json!(out.timed_out);
                data["stdout_bytes"] = json!(out.stdout.len());
                data["stderr_bytes"] = json!(out.stderr.len());
                data["stdout"] = json!(if self.private { PRIVATE } else { &out.stdout });
                data["stderr"] = json!(if self.private { PRIVATE } else { &out.stderr });
                data["error"] = json!("");
            }
            Err(err) => {
                data["error"] = if self.private {
                    json!(PRIVATE)
                } else {
                    json!(err.to_string())
                };
                data["timed_out"] = json!(*err == Error::Timeout);
            }
        }
        self.journal.record(
            &mut self.journal.state.lock().unwrap(),
            "command_end",
            self.data,
        );
    }
}
fn selected_paths(body: &mut Value, images: &[Selected]) {
    if !images.is_empty() {
        body["selected_screenshots"] = json!(
            images
                .iter()
                .map(|i| body["screenshots"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .find(|p| Path::new(p)
                        .file_name()
                        .is_some_and(|f| f == i.media.name.as_str()))
                    .unwrap_or(&i.media.name))
                .collect::<Vec<_>>()
        );
    }
}

impl Driver {
    pub fn begin_trace(&self, mut data: Value) {
        if let Some(m) = &self.managed {
            let j = &m.journal;
            let mut state = j.state.lock().unwrap();
            state.model = data["model"].as_str().unwrap_or_default().to_owned();
            data["run_id"] = json!(j.id);
            j.record(&mut state, "run_start", data);
        }
    }
    pub fn finish_trace(&self, body: &mut Value, reason: &str, selected: &[Selected]) {
        if let Some(m) = &self.managed {
            m.journal.finish(body, reason, selected);
        } else {
            selected_paths(body, selected);
        }
    }
}
/// A screenshot is never a workspace grant. Resolve relative to its own
/// run root only, after the caller has checked the parent session.
pub struct Evidence {
    root: PathBuf,
    relative: PathBuf,
    pub run: String,
    pub device: Device,
    parent: String,
}
impl Evidence {
    pub fn belongs_to(&self, scope: &Scope) -> bool {
        let digest = format!(
            "{:x}",
            Sha256::digest(format!("{}\0{}", scope.user, scope.session))
        );
        self.parent == digest[..32]
    }
    pub fn read(self) -> Result<(PathBuf, Vec<u8>)> {
        let dir = cap_std::fs::Dir::open_ambient_dir(&self.root, cap_std::ambient_authority())
            .map_err(|_| Error::Denied)?;
        let mut entry = dir;
        for part in self.relative.parent().ok_or(Error::Denied)?.iter() {
            let path = Path::new(part);
            if !entry.symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
                return Err(Error::Denied);
            }
            entry = entry.open_dir(path).map_err(|_| Error::Denied)?;
        }
        let file = Path::new(self.relative.file_name().ok_or(Error::Denied)?);
        use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt};
        let mut opts = cap_std::fs::OpenOptions::new();
        opts.read(true).follow(FollowSymlinks::No);
        if !entry.symlink_metadata(file).is_ok_and(|m| m.is_file()) {
            return Err(Error::Denied);
        }
        let input = entry.open_with(file, &opts).map_err(|_| Error::Denied)?;
        let mut bytes = vec![];
        input
            .take((16 << 20) + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Error::Storage)?;
        if bytes.len() > 16 << 20 || image::guess_format(&bytes).is_err() {
            return Err(Error::Input);
        }
        Ok((self.relative, bytes))
    }
}
impl Controllers {
    pub fn evidence(&self, raw: &str) -> Option<Evidence> {
        let dir = &self.desktop.as_ref()?.root;
        let path = if raw
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("file://"))
        {
            reqwest::Url::parse(raw).ok()?.to_file_path().ok()?
        } else {
            PathBuf::from(raw)
        };
        if !path.is_absolute() {
            return None;
        }
        let name = path.file_name()?.to_str()?;
        if !name.starts_with("shot-") && !name.starts_with("crop-") {
            return None;
        }
        if !matches!(
            path.extension()?.to_str()?.to_ascii_lowercase().as_str(),
            "png" | "jpg" | "jpeg" | "webp" | "gif"
        ) {
            return None;
        }
        for (device, sub) in [
            (Device::Browser, "browser-runs"),
            (Device::Computer, "computer-runs"),
        ] {
            let root = dir.join(sub);
            let Some(rel) = path
                .strip_prefix(&root)
                .ok()
                .or_else(|| path.strip_prefix(root.canonicalize().ok()?).ok())
            else {
                continue;
            };
            let parts = rel.iter().collect::<Vec<_>>();
            if parts.len() != 4
                || parts[2] != "screenshots"
                || rel
                    .components()
                    .any(|s| !matches!(s, std::path::Component::Normal(_)))
            {
                return None;
            }
            let parent = parts[0].to_str()?.to_owned();
            let run = parts[1].to_str()?.to_owned();
            if !root.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                return None;
            }
            return Some(Evidence {
                root,
                device,
                run,
                relative: rel.into(),
                parent,
            });
        }
        None
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use tuka_runtime::message::Call;

    #[test]
    fn progress_exposes_only_the_controller_verb() {
        let browser = "agent_browser";
        let computer = "computer_ctl";
        for (tool, args, expected) in [
            (browser, json!(["fill", "@e2", "private"]), "fill"),
            (browser, json!(["agent-browser", "click", "@e1"]), "click"),
            (computer, json!(["mac-ctl", "type", "private"]), "type"),
            (
                computer,
                json!(["win-ctl.exe", "list-windows"]),
                "list-windows",
            ),
            ("crop_screenshot", json!(["unused"]), "crop_screenshot"),
            (browser, json!(["agent-browser"]), browser),
            (browser, json!(["--flag", "private"]), browser),
            (browser, json!(["https://example.org"]), browser),
            (computer, Value::Null, computer),
        ] {
            let input = json!({"args":args,"summary":"private","stdin":"private","path":"private"});
            assert_eq!(step_action(tool, &input), expected);
        }
    }

    #[test]
    fn trace_preserves_attempts_without_cli_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::open(&dir.path().join("screenshots"), "run").unwrap();
        let args = vec![
            "agent-browser".to_owned(),
            "eval".into(),
            "sensitive-script".into(),
        ];
        let call = Call {
            id: "one".into(),
            name: "agent_browser".into(),
            arguments: json!({"args":args,"stdin":"sensitive-input"}).to_string(),
        };
        journal.observe(&Signal::ToolStarted(&call));
        let result = native::Output {
            code: 1,
            stdout: "sensitive-output".into(),
            stderr: "sensitive-error".into(),
            truncated: false,
            timed_out: false,
        };
        let output = Output {
            id: call.id,
            name: call.name,
            body: result.view().to_string(),
            media: vec![],
            aborted: false,
        };
        journal
            .command(Device::Browser, 1, 1, &args, 15, None)
            .finish(&Ok(result));
        journal.observe(&Signal::ToolFinished(
            &output,
            tuka_runtime::Outcome::Continue,
        ));
        journal.finish(
            &mut json!({"details":[{"Token":"sensitive-key"}]}),
            "error",
            &[],
        );
        let content = std::fs::read_to_string(&journal.path).unwrap();
        assert!(!content.contains("sensitive"));
        assert!(content.contains("stdin_sha256") && content.contains("redacted sha256:"));
        let rows: Vec<Value> = content
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(rows[2]["data"]["exit_code"], 1);
        assert_eq!(rows[2]["data"]["stdout"], PRIVATE);
        assert_eq!(rows[4]["data"]["command_attempts"], 1);
        assert_eq!(rows[4]["data"]["tool_calls"], 1);
        assert_eq!(
            rows[4]["data"]["output"]["step_records"][0]["action"],
            "eval"
        );
    }
}
