use crate::fs::{Digest32, FileKey, MAX_TEXT, Result, Workspace, digest};
use futures_util::future::Either;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
};
use tokio::sync::RwLock;
use tuka_runtime::{
    CancellationToken, FileChange, Outcome, Scope, Tool, ToolContext, ToolResult, async_trait,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Read {
    path: String,
    line_offset: Option<i64>,
    n_lines: Option<usize>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Write {
    path: String,
    content: String,
    #[serde(default)]
    mode: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    path: String,
    old_string: String,
    new_string: String,
    #[serde(default)]
    replace_all: bool,
}

pub(crate) fn parse<T: serde::de::DeserializeOwned>(raw: &str) -> Result<T> {
    serde_json::from_str(raw).map_err(|_| "invalid tool arguments")
}

#[derive(Clone)]
pub(crate) struct Files {
    pub(crate) workspace: Arc<Workspace>,
    inner: Arc<State>,
    pub(crate) background: Option<Arc<dyn crate::Background>>,
}

#[derive(Default)]
struct State {
    paths: Mutex<HashMap<std::path::PathBuf, Weak<RwLock<()>>>>,
    reads: Mutex<HashMap<(Scope, FileKey), Digest32>>,
}

fn task_log_path(path: &str) -> bool {
    std::path::Path::new(path)
        .components()
        .any(|c| c.as_os_str() == "task-logs")
}

impl Files {
    pub fn new(workspace: Arc<Workspace>) -> Self {
        Self {
            workspace,
            inner: Arc::new(State::default()),
            background: None,
        }
    }
    pub(crate) fn invalidate(&self, key: &FileKey) -> Result<()> {
        self.inner
            .reads
            .lock()
            .map_err(|_| "snapshot unavailable")?
            .retain(|(_, file), _| file != key);
        Ok(())
    }
    // The dispatcher polls calls in declaration order. Queue on the normalized
    // path *before* handing the work to the blocking pool so a write cannot
    // overtake a preceding Read. Multi-file patches are standalone waves.
    fn path_gate(&self, name: &str, raw: &str) -> Result<Option<Arc<RwLock<()>>>> {
        if !matches!(name, "Read" | "Write" | "Edit") {
            return Ok(None);
        }
        #[derive(Deserialize)]
        struct Target {
            path: String,
        }
        let path = parse::<Target>(raw)?.path;
        if name == "Read" && path.starts_with("tuka-task://") {
            return Ok(None);
        }
        let key = match self.workspace.key(&path) {
            Ok(key) => key,
            // Legacy logs can live outside the workspace. read_log checks
            // ownership, and a miss still goes through Workspace::key in read.
            Err(_) if name == "Read" && task_log_path(&path) => return Ok(None),
            Err(e) => return Err(e),
        };
        let mut key = self.workspace.absolute(&key);
        if cfg!(any(windows, target_os = "macos")) {
            key = key.to_string_lossy().to_lowercase().into();
        }
        let mut paths = self
            .inner
            .paths
            .lock()
            .map_err(|_| "workspace unavailable")?;
        paths.retain(|_, v| v.strong_count() != 0);
        if let Some(gate) = paths.get(&key).and_then(Weak::upgrade) {
            return Ok(Some(gate));
        }
        let gate = Arc::new(RwLock::new(()));
        paths.insert(key, Arc::downgrade(&gate));
        Ok(Some(gate))
    }
    fn run(
        &self,
        scope: &Scope,
        name: &str,
        raw: &str,
        cancel: &CancellationToken,
        edits: &mut Vec<FileChange>,
    ) -> std::result::Result<Value, String> {
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        match name {
            "Read" => self.read(scope, parse(raw)?).map_err(String::from),
            "Grep" | "Glob" => {
                crate::search::search(&self.workspace, name, raw, cancel).map_err(String::from)
            }
            "Write" => self.write(parse(raw)?, edits).map_err(String::from),
            "Edit" => self.edit(scope, parse(raw)?, edits).map_err(String::from),
            "apply_patch" => crate::patch::apply(self, raw, cancel, edits),
            _ => Err("unknown file operation".into()),
        }
    }
    fn read(&self, scope: &Scope, input: Read) -> Result<Value> {
        let offset = input.line_offset.unwrap_or(1);
        let requested = input.n_lines.unwrap_or(1000);
        if offset == 0 || offset < -1000 || requested == 0 {
            return Err("invalid line range");
        }
        let is_log = input.path.starts_with("tuka-task://") || task_log_path(&input.path);
        let log = if is_log {
            self.background
                .as_ref()
                .and_then(|owner| owner.read_log(scope, &input.path))
        } else {
            None
        };
        let (key, text) = if let Some(text) = log {
            (None, text)
        } else if input.path.starts_with("tuka-task://") {
            return Err("task log unavailable");
        } else {
            let key = self.workspace.key(&input.path)?;
            let text = self.workspace.text(&key, MAX_TEXT)?;
            (Some(key), text)
        };
        let total = text.lines().count();
        let start = if offset < 0 {
            total.saturating_sub(offset.unsigned_abs() as usize)
        } else {
            offset as usize - 1
        };
        let mut selected = Vec::new();
        let mut clipped = vec![];
        for (idx, line) in text
            .lines()
            .enumerate()
            .skip(start)
            .take(requested.min(1000))
        {
            let n = idx + 1;
            if line.chars().nth(2000).is_some() {
                clipped.push(n.to_string());
                selected.push(format!(
                    "{n}\t{}...",
                    line.chars().take(1997).collect::<String>()
                ));
            } else {
                selected.push(format!("{n}\t{line}"));
            }
        }
        let max_lines = selected.len() == 1000 && start + 1000 < total;
        let mut size = selected
            .iter()
            .map(|s| s.len() + 1)
            .sum::<usize>()
            .saturating_sub(1);
        let mut left = 0;
        let mut right = selected.len();
        while size > 100 * 1024 {
            let index = if offset < 0 {
                left += 1;
                left - 1
            } else {
                right -= 1;
                right
            };
            size = size.saturating_sub(selected[index].len() + 1);
        }
        let n = right - left;
        let mut msg = if n == 0 {
            "No lines read from file.".to_owned()
        } else {
            format!(
                "{n} lines read from file starting from line {}.",
                start + left + 1
            )
        };
        msg += &format!(" Total lines in file: {total}.");
        if max_lines {
            msg += " Max 1000 lines reached."
        } else if n < selected.len() {
            msg += " Max 102400 bytes reached."
        } else if n < requested {
            msg += " End of file reached."
        }
        if !clipped.is_empty() {
            msg += &format!(" Lines [{}] were truncated.", clipped.join(", "));
        }
        if text.contains('\r') && !pure_crlf(&text) {
            msg += r" Mixed or lone carriage-return line endings are shown as \r."
        }
        let mut reads = self
            .inner
            .reads
            .lock()
            .map_err(|_| "snapshot unavailable")?;
        if reads.len() >= 4096 {
            reads.clear();
        }
        if let Some(key) = key {
            reads.insert((scope.clone(), key), digest(text.as_bytes()));
        }
        Ok(
            json!({"content":selected[left..right].join("\n"),"message":msg,"line_count":n,"total_lines":total,"truncated":max_lines||n<selected.len()||!clipped.is_empty()}),
        )
    }

    fn write(&self, input: Write, edits: &mut Vec<FileChange>) -> Result<Value> {
        let key = self.workspace.key(&input.path)?;
        let path = self.workspace.absolute(&key);
        let mode = match input.mode.as_str() {
            "" | "overwrite" => "overwrite",
            "append" => "append",
            _ => return Err("invalid write mode"),
        };
        let mut text = if self.workspace.exists(&key)? {
            Some(self.workspace.text(&key, MAX_TEXT)?)
        } else {
            None
        };
        let hash = text.as_ref().map(|s| digest(s.as_bytes()));
        let n = input.content.len();
        if input.content.contains('\0') {
            return Err("NUL in text");
        }
        let (content, verb) = if mode == "append" {
            let mut original = text.take().unwrap_or_default();
            original.push_str(&input.content);
            (original, "Appended")
        } else {
            (input.content, "Wrote")
        };
        self.invalidate(&key)?;
        edits.push(self.workspace.replace(&key, content.as_bytes(), hash)?);
        Ok(
            json!({"path":path,"mode":mode,"bytes_written":n,"message":format!("{verb} {n} bytes to {}",path.display())}),
        )
    }

    fn edit(&self, scope: &Scope, input: Edit, edits: &mut Vec<FileChange>) -> Result<Value> {
        if input.old_string.is_empty()
            || input.old_string == input.new_string
            || input.new_string.contains('\0')
            || input.old_string.contains('\0')
        {
            return Err(
                "old_string and new_string must be distinct UTF-8 text, with nonempty old_string",
            );
        }
        let key = self.workspace.key(&input.path)?;
        let path = self.workspace.absolute(&key);
        let hash = *self
            .inner
            .reads
            .lock()
            .map_err(|_| "snapshot unavailable")?
            .get(&(scope.clone(), key.clone()))
            .ok_or("file must be read with Read immediately before editing")?;
        let text = self.workspace.text(&key, MAX_TEXT)?;
        if digest(text.as_bytes()) != hash {
            self.invalidate(&key)?;
            return Err(
                "file has been modified since it was read; use Read to reload it before editing",
            );
        }
        let crlf = pure_crlf(&text);
        let view = if crlf {
            text.replace("\r\n", "\n")
        } else {
            text
        };
        let n = view.matches(&input.old_string).count();
        if n == 0 {
            return Err("old_string was not found");
        }
        if n > 1 && !input.replace_all {
            return Err("old_string is not unique");
        }
        if input.new_string.len().saturating_mul(n) > MAX_TEXT {
            return Err("edited file too large");
        }
        let mut updated = view.replace(&input.old_string, &input.new_string);
        if crlf {
            updated = updated.replace("\r\n", "\n").replace('\n', "\r\n");
        }
        self.invalidate(&key)?;
        edits.push(
            self.workspace
                .replace(&key, updated.as_bytes(), Some(hash))?,
        );
        Ok(
            json!({"path":path,"replacements":n,"message":format!("Replaced {n} occurrence(s) in {}",path.display())}),
        )
    }
}

fn pure_crlf(s: &str) -> bool {
    s.contains("\r\n") && !s.replace("\r\n", "").contains(['\r', '\n'])
}

#[async_trait]
impl Tool for Files {
    async fn invoke(&self, ctx: &ToolContext<'_>) -> ToolResult {
        let files = self.clone();
        let args = ctx.call.arguments.clone();
        let scope = ctx.run.scope.clone();
        let name = ctx.call.name.clone();
        let cancel = ctx.run.cancel.clone();
        let permit = match self.path_gate(&name, &args) {
            Err(e) => return ToolResult::error(e),
            Ok(None) => None,
            Ok(Some(gate)) => Some(tokio::select! {
                biased;
                _ = cancel.cancelled() => return ToolResult::error("cancelled"),
                guard = gate.clone().read_owned(), if name == "Read" => Either::Left(guard),
                guard = gate.write_owned(), if name != "Read" => Either::Right(guard),
            }),
        };
        match tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let mut edits = vec![];
            let mut result = match files.run(&scope, &name, &args, &cancel, &mut edits) {
                Ok(body) => ToolResult::json(body),
                Err(e) => ToolResult::error(e),
            };
            result.files = edits;
            result
        })
        .await
        {
            Ok(result) => result,
            Err(_) => ToolResult {
                outcome: Outcome::Interrupted,
                ..ToolResult::error("file operation outcome unknown")
            },
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{read_to_string, write};
    #[test]
    fn read_edit_and_stale_guards() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let ws = Workspace::new(&[root.into()], &[]).unwrap();
        let files = Files::new(Arc::new(ws));
        let scope = Scope {
            app: "app".into(),
            user: "user".into(),
            session: "s".into(),
            agent: "agent".into(),
        };
        let run = |name: &str, args: Value| {
            files.run(
                &scope,
                name,
                &args.to_string(),
                &CancellationToken::new(),
                &mut vec![],
            )
        };
        let edit = json!({"path":"test.txt","old_string":"first","new_string":"fixed"});
        let path = root.join("test.txt");
        write(&path, "first\r\nline\r\n").unwrap();
        assert!(run("Edit", edit.clone()).is_err());
        assert_eq!(
            run("Read", json!({"path":"test.txt","line_offset":-1})).unwrap()["content"],
            "2\tline"
        );
        write(&path, "first\r\nnew\r\n").unwrap();
        assert!(run("Edit", edit.clone()).is_err());
        run("Read", json!({"path":"test.txt"})).unwrap();
        run("Edit", edit).unwrap();
        assert_eq!(read_to_string(path).unwrap(), "fixed\r\nnew\r\n");
        for dest in ["../escape", ".env", "credentials", ".git/config"] {
            assert!(run("Write", json!({"path":dest,"content":"no"})).is_err());
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root, root.join("alias")).unwrap();
            assert!(run("Read", json!({"path":"alias/test.txt"})).is_err());
        }
        run("Write", json!({"path":"src/main.rs","content":"rust"})).unwrap();
        assert_eq!(
            run("Grep", json!({"pattern":"RUst","-i":true,"type":"rust"})).unwrap()["content"],
            "src/main.rs"
        );
        assert_eq!(
            run("Glob", json!({"pattern":"**/*.{txt,rs}"})).unwrap()["total_found"],
            2
        );
    }

    #[test]
    fn patch_preflight_and_ordered_changes() {
        let dir = tempfile::tempdir().unwrap();
        let files = Files::new(Arc::new(Workspace::new(&[dir.path().into()], &[]).unwrap()));
        let apply = |s: &str| {
            crate::patch::apply(
                &files,
                &json!({"patch":format!("*** Begin Patch\n{s}\n*** End Patch")}).to_string(),
                &CancellationToken::new(),
                &mut vec![],
            )
        };
        let p = dir.path().join("a");
        assert!(apply("*** Add File: a\n+ok\n*** Update File: absent\n@@\n-x\n+y").is_err());
        assert!(!p.exists());
        apply("*** Add File: a\n+one\n+two").unwrap();
        let err = apply(
            "*** Add File: skipped\n+text\n*** Update File: a\n@@\n-one\n+1\n@@\n-missing\n+2",
        )
        .unwrap_err();
        assert!(err.contains("\"a\"") && err.contains("hunk 2"), "{err}");
        assert_eq!(read_to_string(&p).unwrap(), "one\ntwo\n");
        assert!(!dir.path().join("skipped").exists());
        apply("*** Update File: a   \n@@\n-two\n+two ").unwrap();
        assert_eq!(read_to_string(&p).unwrap(), "one\ntwo \n");
        let change =
            apply("*** Update File: a\n*** Move to: b\n@@ one\n-two\n+three\n*** End of File")
                .unwrap();
        assert_eq!(change["changes"][0]["action"], "move");
        assert_eq!(
            read_to_string(dir.path().join("b")).unwrap(),
            "one\nthree\n"
        );
        assert!(!p.exists());
        apply("*** Delete File: b").unwrap();
        assert!(!dir.path().join("b").exists());
    }
}

#[test]
fn nullable_arguments_match_declaration() {
    serde_json::from_value::<Read>(crate::nullable_args("Read")).unwrap();
}
