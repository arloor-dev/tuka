//! A checkout is eligible only through an actual gitlink in the parent's
//! index or HEAD. Never run submodule commands or act on .gitmodules URLs.
use super::*;
use std::{
    collections::{BTreeMap, HashSet},
    fmt::Write,
};

#[derive(Default)]
struct Link {
    parent: PathBuf,
    name: String,
    old: String,
    index: String,
}
fn hash(value: &str) -> Result<String> {
    if !matches!(value.len(), 40 | 64) || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::Protocol);
    }
    Ok(if value.bytes().all(|v| v == b'0') {
        String::new()
    } else {
        value.into()
    })
}
fn short(value: &str) -> &str {
    value.get(..7).unwrap_or_default()
}

impl Link {
    fn annotate(&self, repo: &Repo, v: &mut Value) {
        v["isSubmodule"] = json!(true);
        v["parentRoot"] = json!(self.parent);
        v["submoduleRelPath"] = json!(self.name);
        v["name"] = json!(self.name);
        let current = repo.head.as_deref().unwrap_or_default();
        let staged = self.index != self.old;
        let unstaged = !self.index.is_empty() && !current.is_empty() && current != self.index;
        if staged || unstaged {
            let mut pointer = json!({"oldSha":short(&self.old),"newSha":short(if staged{&self.index}else{current}),"staged":staged});
            if staged && unstaged {
                pointer["worktreeSha"] = json!(short(current))
            }
            v["pointerChange"] = pointer;
            v["dirty"] = json!(true);
        }
    }
    async fn diff(&self, git: &Path, child: Option<&Repo>) -> Result<Value> {
        let current = child.and_then(|r| r.head.as_deref()).unwrap_or_default();
        let mut out = String::new();
        for (label, old, new) in [
            ("已暂存", self.old.as_str(), self.index.as_str()),
            ("未暂存", self.index.as_str(), current),
        ] {
            if old == new || label == "未暂存" && (old.is_empty() || new.is_empty()) {
                continue;
            }
            if out.is_empty() {
                let _ = writeln!(out, "diff --git a/{0} b/{0}", self.name);
            }
            let _ = writeln!(out, "@@ {label} · 子模块指针 @@");
            if !old.is_empty() {
                let _ = writeln!(out, "-Subproject commit {old}");
            }
            if !new.is_empty() {
                let _ = writeln!(out, "+Subproject commit {new}");
            }
            if let Some(sub) = child
                && !old.is_empty()
                && !new.is_empty()
            {
                let range = format!("{old}..{new}");
                for (heading, args) in [
                    (
                        "提交记录".to_string(),
                        vec![
                            "log",
                            "--no-show-signature",
                            "--oneline",
                            "--no-decorate",
                            &range,
                            "--",
                        ],
                    ),
                    (
                        format!("变更文件统计 ({}..{})", short(old), short(new)),
                        vec![
                            "diff",
                            "--no-ext-diff",
                            "--no-textconv",
                            "--stat",
                            &range,
                            "--",
                        ],
                    ),
                ] {
                    if let Ok(buf) = sub.run(git, &args, DIFF_LIMIT).await
                        && !buf.is_empty()
                    {
                        let _ = writeln!(
                            out,
                            "@@ {heading} @@\n{}",
                            String::from_utf8_lossy(&buf).trim_end()
                        );
                    }
                }
            }
        }
        Ok(super::diff_value(&self.name, &out.into_bytes()))
    }
}

impl Reader {
    async fn links(&self, ws: &Workspace, repo: &Repo) -> Result<BTreeMap<PathBuf, Link>> {
        let mut names = BTreeMap::<String, Link>::new();
        if repo.root.join(".gitmodules").is_file() {
            let data = repo
                .run(&self.binary, &["ls-files", "-z", "--stage"], STATUS_LIMIT)
                .await?;
            for item in data
                .split(|b| *b == 0)
                .filter(|b| b.starts_with(b"160000 "))
            {
                let Some((meta, name)) = std::str::from_utf8(item)
                    .ok()
                    .and_then(|s| s.split_once('\t'))
                else {
                    continue;
                };
                if !meta.ends_with(" 0") {
                    continue;
                }
                let oid = hash(meta.split(' ').nth(1).ok_or(Error::Protocol)?)?;
                names.insert(
                    name.into(),
                    Link {
                        old: oid.clone(),
                        index: oid,
                        ..Default::default()
                    },
                );
            }
        }
        let raw = repo
            .run(
                &self.binary,
                &[
                    "diff",
                    "--cached",
                    "--raw",
                    "--no-abbrev",
                    "--no-renames",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--ignore-submodules=dirty",
                    "-z",
                ],
                STATUS_LIMIT,
            )
            .await?;
        let mut records = raw.split(|b| *b == 0);
        while let (Some(meta), Some(path)) = (records.next(), records.next()) {
            let Ok(name) = std::str::from_utf8(path) else {
                continue;
            };
            let mut fields = std::str::from_utf8(meta)
                .map_err(|_| Error::Protocol)?
                .split(' ');
            let old = fields.next() == Some(":160000");
            let new = fields.next() == Some("160000");
            if !old && !new {
                continue;
            }
            let a = fields.next().ok_or(Error::Protocol)?;
            let b = fields.next().ok_or(Error::Protocol)?;
            names.insert(
                name.into(),
                Link {
                    old: if old { hash(a)? } else { String::new() },
                    index: if new { hash(b)? } else { String::new() },
                    ..Default::default()
                },
            );
        }
        let mut valid = BTreeMap::new();
        for (name, mut link) in names {
            let Ok(key) = scoped(ws, repo, &name) else {
                continue;
            };
            let root = repo.root.join(&name);
            if ws.directory(&key).is_err() && !matches!(ws.exists(&key), Ok(false)) {
                continue;
            }
            link.name = name;
            link.parent = repo.root.clone();
            valid.insert(root, link);
        }
        Ok(valid)
    }

    pub(super) async fn inspect(
        &self,
        sources: &Sources,
        requested: &str,
        file: Option<&str>,
    ) -> Result<Value> {
        let ws = Workspace::bound(&sources.roots, &sources.denied, sources.desktop)
            .map_err(|_| Error::Denied)?;
        let mut roots = vec![];
        for path in &sources.roots {
            let Some(root) = path
                .ancestors()
                .take(if sources.desktop { usize::MAX } else { 1 })
                .find(|p| p.join(".git").symlink_metadata().is_ok())
            else {
                continue;
            };
            if !roots.contains(&root.to_owned()) {
                roots.push(root.to_owned())
            }
        }
        let mut pending: Vec<_> = roots.iter().rev().map(|p| (p.clone(), 0usize)).collect();
        let mut seen = HashSet::new();
        let mut links = BTreeMap::<PathBuf, Link>::new();
        let mut result = vec![];
        while let Some((root, depth)) = pending.pop() {
            if !seen.insert(root.clone()) {
                continue;
            }
            let selected = if requested.is_empty() {
                roots.first() == Some(&root)
            } else {
                root == Path::new(requested)
            };
            if file.is_some() && !selected && !Path::new(requested).starts_with(&root) {
                continue;
            }
            let extended = sources.desktop;
            let path = root.clone();
            let Some(repo) = tokio::task::spawn_blocking(move || Repo::open(&path, extended))
                .await
                .map_err(|_| Error::Storage)??
            else {
                continue;
            };
            if extended && depth < 2 {
                for (child, link) in self.links(&ws, &repo).await?.into_iter().rev() {
                    if selected && file == Some(link.name.as_str()) {
                        let sub = Repo::open(&child, true).ok().flatten();
                        return link.diff(&self.binary, sub.as_ref()).await;
                    }
                    if !roots.contains(&child) && child.join(".git").symlink_metadata().is_ok() {
                        pending.push((child.clone(), depth + 1))
                    }
                    links.insert(child, link);
                }
            }
            if let Some(name) = file {
                if selected {
                    return self.diff(&ws, &repo, name).await;
                }
            } else {
                let state = self.status(&ws, &repo).await?;
                result.push((repo, state));
            }
        }
        if file.is_some() {
            return Err(Error::Input);
        }
        let mut repos = vec![];
        let mut dirty = false;
        let (mut added, mut removed) = (0, 0);
        for (repo, mut state) in result {
            if let Some(link) = links.get(&repo.root) {
                link.annotate(&repo, &mut state);
                if state["dirty"] != true && !roots.contains(&repo.root) {
                    continue;
                }
            }
            dirty |= state["dirty"] == true;
            added += state["totalAdded"].as_u64().unwrap_or(0);
            removed += state["totalRemoved"].as_u64().unwrap_or(0);
            repos.push(state);
        }
        let Some(first) = repos.first() else {
            return Ok(json!({"isRepo":false,"files":[],"repos":[]}));
        };
        Ok(
            json!({"isRepo":true,"root":first["root"],"branch":first["branch"],"ahead":first["ahead"],"behind":first["behind"],"files":first["files"],"repos":repos,"dirty":dirty,"totalAdded":added,"totalRemoved":removed}),
        )
    }
}
