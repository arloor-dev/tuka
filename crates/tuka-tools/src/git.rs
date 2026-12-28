//! Workspace Git viewer. The Desktop discovers repositories from selected
//! directories. File and submodule access stays inside the authorized roots.
mod repository;
mod submodules;
use crate::{fs::Workspace, skills::Sources};
use repository::Repo;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::sync::Semaphore;
use tuka_runtime::{Error, Result};

const DIFF_LIMIT: usize = 128 << 10;
const STATUS_LIMIT: usize = 8 << 20;

pub struct Reader {
    binary: PathBuf,
    capacity: Semaphore,
}
impl Reader {
    pub fn new(path: &Path, roots: &[PathBuf]) -> Result<Self> {
        let binary = path.canonicalize().map_err(|_| Error::Config)?;
        if !path.is_absolute() || !binary.is_file() || roots.iter().any(|r| binary.starts_with(r)) {
            return Err(Error::Denied);
        }
        Ok(Self {
            binary,
            capacity: Semaphore::new(2),
        })
    }
    pub async fn view(
        &self,
        sources: &Sources,
        requested: &str,
        file: Option<&str>,
    ) -> Result<Value> {
        let _permit = self
            .capacity
            .try_acquire()
            .map_err(|_| Error::RateLimit(None))?;
        tokio::time::timeout(
            Duration::from_secs(4),
            self.inspect(sources, requested, file),
        )
        .await
        .map_err(|_| Error::Timeout)?
    }

    async fn status(&self, ws: &Workspace, repo: &Repo) -> Result<Value> {
        let bytes = repo
            .run(
                &self.binary,
                &[
                    "status",
                    "--porcelain=v1",
                    "-z",
                    "--untracked-files=all",
                    "--ignore-submodules=all",
                ],
                STATUS_LIMIT,
            )
            .await?;
        let names = bytes.split(|b| *b == 0);
        let mut names = names.filter(|s| !s.is_empty());
        let mut changes = vec![];
        let (mut added, mut removed) = (0usize, 0usize);
        let mut stats = HashMap::new();
        let targets = if repo.unborn {
            vec![Some("--cached"), None]
        } else {
            vec![Some("HEAD")]
        };
        for target in targets {
            let mut args = vec![
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--ignore-submodules=all",
                "--numstat",
                "-z",
            ];
            args.extend(target);
            let numbers = repo.run(&self.binary, &args, STATUS_LIMIT).await?;
            for line in numbers.split(|b| *b == 0).filter(|b| !b.is_empty()) {
                let Ok(text) = std::str::from_utf8(line) else {
                    continue;
                };
                let mut parts = text.splitn(3, '\t');
                let a = parts
                    .next()
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(0);
                let d = parts
                    .next()
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(0);
                if let Some(path) = parts.next() {
                    let entry = stats.entry(path.to_owned()).or_insert([0, 0]);
                    entry[0] += a;
                    entry[1] += d;
                }
            }
        }
        while let Some(line) = names.next() {
            if line.len() < 4 || line[2] != b' ' {
                return Err(Error::Protocol);
            }
            let xy = &line[..2];
            let old = if xy.contains(&b'R') || xy.contains(&b'C') {
                Some(names.next().ok_or(Error::Protocol)?)
            } else {
                None
            };
            let Ok(path) = std::str::from_utf8(&line[3..]) else {
                continue;
            };
            let Ok(key) = allowed(ws, repo, path) else {
                continue;
            };
            let status = if xy == b"??" {
                "?"
            } else if xy.contains(&b'U') || matches!(xy, b"DD" | b"AA") {
                "U"
            } else if old.is_some() {
                "R"
            } else if xy[0] == b'A' {
                "A"
            } else if xy.contains(&b'D') {
                "D"
            } else {
                "M"
            };
            let [mut a, d] = stats.get(path).copied().unwrap_or_default();
            if status == "?"
                && let Ok(body) = ws.text(&key, 256 << 10)
            {
                a = body.lines().count();
            }
            let mut item = json!({"path":path,"status":status,"staged":!matches!(xy[0],b' '|b'?'),"added":a,"removed":d});
            if let Some(Ok(old)) = old.map(std::str::from_utf8)
                && allowed(ws, repo, old).is_ok()
            {
                item["originalPath"] = json!(old);
            }
            added += a;
            removed += d;
            changes.push(item);
        }
        changes.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
        changes.truncate(200);
        let mut tracking = [0u64; 2];
        if !repo.unborn
            && let Some(upstream) = &repo.upstream
        {
            let range = format!("HEAD...{upstream}");
            let raw = repo
                .run(
                    &self.binary,
                    &["rev-list", "--left-right", "--count", &range],
                    100,
                )
                .await?;
            for (i, value) in String::from_utf8_lossy(&raw)
                .split_whitespace()
                .take(2)
                .enumerate()
            {
                tracking[i] = value.parse().map_err(|_| Error::Protocol)?;
            }
        }
        Ok(
            json!({"root":repo.root,"branch":repo.branch,"name":repo.root.file_name().and_then(|s|s.to_str()).unwrap_or_default(),
            "dirty":!changes.is_empty(),"files":changes,"totalAdded":added,"totalRemoved":removed,"ahead":tracking[0],"behind":tracking[1]}),
        )
    }

    async fn diff(&self, ws: &Workspace, repo: &Repo, path: &str) -> Result<Value> {
        let key = allowed(ws, repo, path)?;
        let exists = ws.exists(&key).map_err(|_| Error::Denied)?;
        if exists {
            ws.read(&key, crate::fs::MAX_TEXT)
                .map_err(|_| Error::Denied)?;
        }
        let mut bytes = vec![];
        let targets = if repo.unborn {
            vec![Some("--cached"), None]
        } else {
            vec![Some("HEAD")]
        };
        for target in targets {
            let mut args = vec![
                "diff",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--ignore-submodules=all",
            ];
            args.extend(target);
            args.extend(["--", path]);
            bytes.extend(repo.run(&self.binary, &args, DIFF_LIMIT).await?);
        }
        if bytes.is_empty() && exists {
            let result = repo
                .run(
                    &self.binary,
                    &[
                        "status",
                        "--porcelain=v1",
                        "-z",
                        "--ignore-submodules=all",
                        "--untracked-files=all",
                        "--",
                        path,
                    ],
                    8192,
                )
                .await?;
            if result == format!("?? {path}\0").as_bytes() {
                let raw = ws
                    .read(&key, crate::fs::MAX_TEXT)
                    .map_err(|_| Error::Denied)?;
                if let Ok(text) = std::str::from_utf8(&raw)
                    && !text.contains('\0')
                {
                    let mut body = format!(
                        "diff --git a/{path} b/{path}\nnew file mode 100644\n--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{} @@\n",
                        text.lines().count()
                    );
                    for line in text.lines() {
                        body.push('+');
                        body.push_str(line);
                        body.push('\n');
                        if body.len() > DIFF_LIMIT {
                            break;
                        }
                    }
                    bytes = body.into_bytes();
                } else {
                    bytes = format!("Binary file {path} ({} bytes)", raw.len()).into_bytes()
                }
            }
        }
        Ok(diff_value(path, &bytes))
    }
}
fn diff_value(path: &str, bytes: &[u8]) -> Value {
    let truncated = bytes.len() > DIFF_LIMIT;
    let mut diff = String::from_utf8_lossy(&bytes[..DIFF_LIMIT.min(bytes.len())]).into_owned();
    if truncated {
        diff.push_str("\n... (diff truncated)")
    }
    json!({"path":path,"diff":diff,"truncated":truncated})
}
fn scoped(ws: &Workspace, repo: &Repo, path: &str) -> Result<crate::fs::FileKey> {
    if path.is_empty()
        || path.len() > 4096
        || path.chars().any(char::is_control)
        || path.split('/').any(|p| matches!(p, "" | "." | ".."))
        || path.contains([':', '\\'])
    {
        return Err(Error::Input);
    }
    let key = ws
        .key(repo.root.join(path).to_str().ok_or(Error::Input)?)
        .map_err(|_| Error::Denied)?;
    Ok(key)
}
fn allowed(ws: &Workspace, repo: &Repo, path: &str) -> Result<crate::fs::FileKey> {
    let key = scoped(ws, repo, path)?;
    ws.exists(&key).map_err(|_| Error::Denied)?;
    Ok(key)
}
#[cfg(all(unix, test))]
mod tests {
    use super::*;
    use std::{fs, process::Command};
    #[tokio::test]
    async fn linked_checkout_and_submodule_keep_separate_indexes() {
        let sandbox = tempfile::tempdir().unwrap();
        let temp = sandbox.path().canonicalize().unwrap();
        let git = Path::new("/usr/bin/git");
        let run = |dir: &Path, args: &[&str]| {
            let out = Command::new(git)
                .env_clear()
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("HOME", &temp)
                .current_dir(dir)
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.invalid",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{args:?} {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        let root = temp.join("parent");
        let sub = root.join("sub");
        let branch = temp.join("linked");
        run(&temp, &["init", "--quiet", "parent"]);
        run(&root, &["init", "--quiet", "sub"]);
        fs::write(sub.join("file"), "a\n").unwrap();
        run(&sub, &["add", "file"]);
        run(&sub, &["commit", "-qm", "a"]);
        fs::write(
            root.join(".gitmodules"),
            "[submodule \"sub\"]\n\tpath = sub\n\turl = ../sub\n",
        )
        .unwrap();
        run(&root, &["add", ".gitmodules", "sub"]);
        run(&root, &["commit", "-qm", "parent"]);
        run(&root, &["submodule", "absorbgitdirs", "sub"]);
        run(&root, &["worktree", "add", "-b", "other", "../linked"]);
        fs::write(branch.join("other"), "new\n").unwrap();
        fs::write(sub.join("file"), "b\n").unwrap();
        let sources = Sources {
            desktop: true,
            roots: vec![root.clone(), branch],
            ..Default::default()
        };
        let reader = Reader::new(git, &sources.roots).unwrap();
        let view = reader.view(&sources, "", None).await.unwrap();
        assert_eq!(view["repos"][1]["submoduleRelPath"], "sub", "{view}");
        assert_eq!(view["repos"][2]["branch"], "other", "{view}");
        assert_eq!(view["totalAdded"], 2, "{view}");
        let changed = reader
            .view(&sources, sub.to_str().unwrap(), Some("file"))
            .await
            .unwrap();
        assert!(changed["diff"].as_str().unwrap().contains("+b"));
        run(&sub, &["commit", "-qam", "b"]);
        let view = reader.view(&sources, "", None).await.unwrap();
        assert_eq!(view["repos"][1]["pointerChange"]["staged"], false, "{view}");
        let pointer = reader.view(&sources, "", Some("sub")).await.unwrap();
        assert!(
            pointer["diff"]
                .as_str()
                .unwrap()
                .contains("+Subproject commit")
        );
    }
    #[tokio::test]
    async fn scoped_view_uses_real_index_without_repository_filters() {
        let sandbox = tempfile::tempdir().unwrap();
        let root = sandbox.path().canonicalize().unwrap();
        let git = Path::new("/usr/bin/git");
        let run = |args: &[&str]| {
            let result = Command::new(git)
                .env_clear()
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("HOME", &root)
                .current_dir(&root)
                .args(args)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
        };
        run(&["init", "--quiet", "--initial-branch=topic"]);
        fs::write(root.join("a[1].txt"), "old\n").unwrap();
        run(&["add", "."]);
        run(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--quiet",
            "-m",
            "fixture",
        ]);
        fs::write(root.join("a[1].txt"), "edited\n").unwrap();
        run(&["add", "--all"]);
        fs::write(root.join("a[1].txt"), "changed again\n").unwrap();
        fs::write(root.join(".gitattributes"), "*.txt filter=project\n").unwrap();
        run(&["config", "filter.project.clean", "touch filter-ran && cat"]);
        fs::write(root.join("new"), "fresh\n").unwrap();
        fs::write(root.join(".env"), "protected").unwrap();
        let index = fs::read(root.join(".git/index")).unwrap();
        let sources = Sources {
            roots: vec![root.clone()],
            ..Sources::default()
        };
        let reader = Reader::new(git, &sources.roots).unwrap();
        let state = reader.view(&sources, "", None).await.unwrap();
        assert_eq!(state["branch"], "topic", "{state}");
        assert_eq!(state["files"][1]["staged"], true, "{state}");
        assert_eq!(state["files"][1]["removed"], 1);
        assert_eq!(state["files"][2]["status"], "?");
        assert!(!state.to_string().contains(".env"));
        let diff = reader.view(&sources, "", Some("a[1].txt")).await.unwrap();
        assert!(
            diff["diff"].as_str().unwrap().contains("+changed again"),
            "{diff}"
        );
        let new = reader.view(&sources, "", Some("new")).await.unwrap();
        assert!(new["diff"].as_str().unwrap().contains("+fresh"));
        assert!(reader.view(&sources, "", Some(".env")).await.is_err());
        assert!(reader.view(&sources, "", Some("../outside")).await.is_err());
        assert!(!root.join("filter-ran").exists());
        assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
    }
}
