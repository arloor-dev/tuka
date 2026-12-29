//! Workspace-scoped Rust tools. Build one registry per agent profile.
#![deny(unsafe_code)]

pub mod artifacts;
pub mod attachments;
pub mod control;
mod files;
mod fs;
pub mod git;
pub mod hostenv;
pub mod mcp;
mod patch;
mod search;
mod shell;
pub mod workspace;

use std::{
    path::PathBuf,
    sync::{Arc, OnceLock},
};
use tuka_runtime::{Access, Definition, Error, Registry, Result};

pub use shell::{AuthorizedCommand, Background, CommandGrant, CommandLogs};

/// Snapshotted public signatures. Never derive a new schema from the Rust
/// handler type or mutate a declaration in response to a policy decision.
pub fn declaration(name: &str) -> Result<Definition> {
    static TABLE: OnceLock<Vec<Definition>> = OnceLock::new();
    let all = TABLE.get_or_init(|| {
        serde_json::from_str(include_str!("declarations.json")).expect("bundled tool declarations")
    });
    let mut definition = all
        .iter()
        .find(|d| d.name == name)
        .ok_or(Error::Config)?
        .clone();
    if name == "shell" {
        definition.description = definition
            .description
            .replace("zsh on darwin", shell::LABEL);
    }
    Ok(definition)
}

#[derive(Clone)]
pub struct CodingTools {
    pub desktop: bool,
    pub roots: Vec<PathBuf>,
    pub denied: Vec<PathBuf>,
    pub commands: Vec<CommandGrant>,
}

/// Reads only the final path of each committed mutation, through the same
/// directory capabilities the tools used. No workspace walk or shell command.
pub struct FileVerifier(Arc<fs::Workspace>);

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct FileCheck {
    pub path: String,
    pub matches: Option<bool>,
}

impl FileVerifier {
    /// Baseline an explicit, bounded text set. Missing files may be created
    /// later. No traversal, repository hooks, filters or Git configuration.
    pub async fn capture(
        &self,
        paths: &[String],
    ) -> Result<std::collections::BTreeMap<String, Option<String>>> {
        if paths.is_empty() || paths.len() > 64 {
            return Err(Error::Input);
        }
        let ws = self.0.clone();
        let paths = paths.to_vec();
        tokio::task::spawn_blocking(move || {
            let mut total = 0;
            let mut files = std::collections::BTreeMap::new();
            for path in paths {
                let key = ws.key(&path).map_err(|_| Error::Denied)?;
                let path = ws
                    .absolute(&key)
                    .into_os_string()
                    .into_string()
                    .map_err(|_| Error::Input)?;
                if path.chars().any(char::is_control)
                    || path.len() > 4096
                    || files.contains_key(&path)
                {
                    return Err(Error::Input);
                }
                let body = if ws.exists(&key).map_err(|_| Error::Denied)? {
                    let text = ws.text(&key, (1 << 20) - total).map_err(|_| Error::Input)?;
                    total += text.len();
                    Some(text)
                } else {
                    None
                };
                files.insert(path, body);
            }
            Ok(files)
        })
        .await
        .map_err(|_| Error::Conflict)?
    }
    pub async fn check(
        &self,
        expected: std::collections::BTreeMap<String, Option<[u8; 32]>>,
    ) -> Result<Vec<FileCheck>> {
        if expected.is_empty() {
            return Ok(vec![]);
        }
        let ws = self.0.clone();
        tokio::task::spawn_blocking(move || {
            expected
                .into_iter()
                .map(|(path, after)| {
                    let matches = (|| {
                        let key = ws.key(&path).ok()?;
                        if !ws.exists(&key).ok()? {
                            return Some(after.is_none());
                        }
                        let Some(after) = after else {
                            return Some(false);
                        };
                        Some(fs::digest(&ws.read(&key, fs::MAX_TEXT).ok()?) == after)
                    })();
                    FileCheck { path, matches }
                })
                .collect()
        })
        .await
        .map_err(|_| Error::Conflict)
    }
}

impl CodingTools {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            desktop: false,
            roots: vec![root.into()],
            denied: vec![],
            commands: vec![],
        }
    }
    pub fn register(self, registry: &mut Registry, codex: bool) -> Result<FileVerifier> {
        self.register_with_background(registry, codex, None)
    }
    pub fn register_with_background(
        self,
        registry: &mut Registry,
        codex: bool,
        background: Option<Arc<dyn Background>>,
    ) -> Result<FileVerifier> {
        let workspace = Arc::new(
            fs::Workspace::coding(&self.roots, &self.denied, self.desktop)
                .map_err(|_| Error::Denied)?,
        );
        let mut files = files::Files::new(workspace.clone());
        files.background = background.clone();
        let files = Arc::new(files);
        for (name, access) in [
            ("Read", Access::Read),
            ("Write", Access::Write),
            ("Edit", Access::Write),
            ("Grep", Access::Read),
            ("Glob", Access::Read),
        ] {
            registry.register(
                declaration(name)?,
                access,
                access == Access::Read,
                files.clone(),
            )?;
        }
        if codex {
            registry.register(declaration("apply_patch")?, Access::Write, false, files)?;
        }
        registry.register(
            declaration("shell")?,
            Access::Command,
            false,
            Arc::new(shell::Shell::new(
                workspace.clone(),
                self.commands,
                background,
            )?),
        )?;
        Ok(FileVerifier(workspace))
    }
}

pub mod skills;
pub mod vision;
pub struct CurrentTime;
fn local_zone(now: &chrono::DateTime<chrono::Local>) -> (String, String) {
    let tz = std::env::var("TZ").ok().filter(|s| !s.is_empty());
    let name = tz.as_deref().unwrap_or("Local").to_string();
    let abbr = tz
        .or_else(|| iana_time_zone::get_timezone().ok())
        .and_then(|s| s.trim_start_matches(':').parse::<chrono_tz::Tz>().ok())
        .map(|tz| now.with_timezone(&tz).format("%Z").to_string())
        .unwrap_or_default();
    (name, abbr)
}
impl CurrentTime {
    pub fn calendar() -> String {
        use chrono::Datelike;
        let now = chrono::Local::now();
        let (name, abbr) = local_zone(&now);
        let offset = format!("UTC{}", now.format("%:z"));
        let zone = match (name != "Local" && name != abbr, abbr.is_empty()) {
            (true, false) => format!("{name}（{abbr}，{offset}）"),
            (true, true) => format!("{name}（{offset}）"),
            (false, false) => format!("{abbr}（{offset}）"),
            (false, true) => offset,
        };
        let day = [
            "星期日",
            "星期一",
            "星期二",
            "星期三",
            "星期四",
            "星期五",
            "星期六",
        ][now.weekday().num_days_from_sunday() as usize];
        format!("当前日期：{}（{day}）；时区：{zone}", now.format("%F"))
    }
}

#[tuka_runtime::async_trait]
impl tuka_runtime::Tool for CurrentTime {
    async fn invoke(&self, _: &tuka_runtime::ToolContext<'_>) -> tuka_runtime::ToolResult {
        use chrono::{Local, SecondsFormat};
        let now = Local::now();
        let (name, abbr) = local_zone(&now);
        tuka_runtime::ToolResult::json(serde_json::json!({
            "local_time":now.to_rfc3339_opts(SecondsFormat::Secs,true),
            "utc":now.to_utc().to_rfc3339_opts(SecondsFormat::Secs,true),
            "date":now.format("%F").to_string(),
            "timezone":name,
            "zone_abbreviation":abbr,
            "utc_offset":now.format("%:z").to_string(),
            "unix_seconds":now.timestamp()
        }))
    }
}
pub mod notebook;
pub mod questions;
pub mod web;

#[cfg(test)]
fn nullable_args(name: &str) -> serde_json::Value {
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("../../../testdata/harness/migration.json")).unwrap();
    let args = &cases["nullable"][name];
    let schema = declaration(name).unwrap().parameters;
    for (key, value) in args.as_object().unwrap() {
        if value.is_null() {
            assert!(
                schema["properties"][key]["type"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|t| t == "null")
            );
        }
    }
    args.clone()
}
