//! Session-bound workspace context. Discovery reads bounded headers, never
//! resource trees. Full instructions and resources remain live capabilities.
use crate::{
    declaration,
    fs::{self, checked_file, descend, protected, regular},
};
use cap_fs_ext::DirExt;
use cap_std::{ambient_authority, fs::Dir};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};
use tuka_runtime::{Access, Error, Registry, Result, Tool, ToolContext, ToolResult, async_trait};

const HEADER: usize = 64 << 10;
const LIMIT: usize = 10 << 20;

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sources {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub desktop: bool,
    pub roots: Vec<PathBuf>,
    pub home: Option<PathBuf>,
    pub bundled: Option<PathBuf>,
    /// Only directory links under local skill roots may resolve here.
    /// This never expands the workspace file or shell grants.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub link_roots: Vec<PathBuf>,
    pub denied: Vec<PathBuf>,
    pub excluded_builtins: BTreeSet<String>,
    pub required_builtins: BTreeSet<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Rule {
    pub path: PathBuf,
    pub scope: String,
    pub content: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Metadata {
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub license: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub compatibility: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
    #[serde(
        default,
        rename = "allowed-tools",
        alias = "allowedTools",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub allowed_tools: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Skill {
    header: Metadata,
    source: usize,
    directory: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target: Option<PathBuf>,
}

/// Persisted alongside session state, never in an untrusted tool argument.
#[derive(Clone, Serialize, Deserialize)]
pub struct Snapshot {
    binding: Sources,
    mark: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    original_prompt: Option<String>,
    pub rules: Vec<Rule>,
    skills: BTreeMap<String, Skill>,
    pub warnings: Vec<String>,
}

#[derive(Deserialize)]
struct Header {
    name: String,
    description: String,
    #[serde(default)]
    license: String,
    #[serde(default)]
    compatibility: String,
    #[serde(default)]
    metadata: BTreeMap<String, Value>,
    #[serde(default, rename = "allowed-tools", alias = "allowed_tools")]
    allowed: Value,
}

fn allowed_tools(value: Value) -> Option<Vec<String>> {
    match value {
        Value::Null => Some(vec![]),
        Value::Array(list) => list
            .into_iter()
            .map(|s| s.as_str().map(str::to_owned))
            .collect(),
        Value::String(s) => {
            let mut words = Vec::new();
            let mut start = 0;
            let mut depth = 0usize;
            for (pos, ch) in s.char_indices() {
                match ch {
                    '(' => depth += 1,
                    ')' => depth = depth.checked_sub(1)?,
                    _ if depth == 0 && (ch == ',' || ch.is_whitespace()) => {
                        if start < pos {
                            words.push(s[start..pos].to_owned());
                        }
                        start = pos + ch.len_utf8();
                    }
                    _ => (),
                }
            }
            if start < s.len() {
                words.push(s[start..].to_owned())
            }
            (depth == 0).then_some(words)
        }
        _ => None,
    }
}

fn parse(text: &str) -> Option<(Metadata, &str)> {
    let text = text.strip_prefix("---\n")?;
    let (header, body) = text
        .split_once("\n---\n")
        .or_else(|| text.strip_suffix("\n---").map(|h| (h, "")))?;
    if header.len() > HEADER {
        return None;
    }
    let h: Header = serde_saphyr::from_str(header).ok()?;
    if h.name.is_empty()
        || h.name.len() > 64
        || h.name.starts_with('-')
        || h.name.ends_with('-')
        || h.name.contains("--")
        || !h
            .name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        || h.description.is_empty()
        || h.description.chars().count() > 1024
        || h.compatibility.chars().count() > 500
    {
        return None;
    }
    let metadata = h
        .metadata
        .into_iter()
        .map(|(k, v)| {
            let text = match v {
                Value::String(s) => s,
                Value::Object(_) | Value::Array(_) => serde_saphyr::to_string(&v)
                    .unwrap_or_default()
                    .trim()
                    .to_owned(),
                _ => v.to_string(),
            };
            (k, text)
        })
        .collect();
    Some((
        Metadata {
            name: h.name,
            description: h.description,
            license: h.license,
            compatibility: h.compatibility,
            metadata,
            allowed_tools: allowed_tools(h.allowed)?,
        },
        body,
    ))
}

struct Location {
    root: PathBuf,
    nested: PathBuf,
    builtin: bool,
}

impl Location {
    fn path(&self) -> PathBuf {
        self.root.join(&self.nested)
    }
    fn open(&self) -> fs::Result<Dir> {
        if self.root.canonicalize().as_ref().ok() != Some(&self.root) {
            return Err("source binding changed");
        }
        let dir = Dir::open_ambient_dir(&self.root, ambient_authority())
            .map_err(|_| "source unavailable")?;
        descend(&dir, &self.nested, false)
    }
}

impl Sources {
    fn linked(&self, path: &Path, expected: Option<&Path>) -> fs::Result<(Dir, PathBuf)> {
        let target = path.canonicalize().map_err(|_| "skill link unavailable")?;
        if expected.is_some_and(|p| p != target)
            || self.blocked(&target)
            || self
                .home
                .as_ref()
                .is_some_and(|home| target.starts_with(home.join(".codex/skills/.system")))
        {
            return Err("skill link target changed or protected");
        }
        let root = self
            .link_roots
            .iter()
            .filter(|r| target.starts_with(r))
            .max_by_key(|r| r.components().count())
            .ok_or("skill link outside allowed roots")?;
        let relative = target
            .strip_prefix(root)
            .map_err(|_| "invalid skill link")?;
        if root.canonicalize().as_ref().ok() != Some(root) {
            return Err("skill link root changed");
        }
        let dir = Dir::open_ambient_dir(root, ambient_authority())
            .map_err(|_| "skill link root unavailable")?;
        Ok((descend(&dir, relative, false)?, target))
    }
    fn locations(&self) -> Vec<Location> {
        let mut locations = vec![];
        if let Some(root) = &self.bundled {
            locations.push(Location {
                root: root.clone(),
                nested: PathBuf::new(),
                builtin: true,
            });
        }
        for (root, user) in self
            .home
            .iter()
            .map(|r| (r, true))
            .chain(self.roots.iter().map(|r| (r, false)))
        {
            for kind in [".codex", ".agents", ".tuka"] {
                let nested = Path::new(kind).join("skills");
                if user && kind != ".codex" {
                    locations.push(Location {
                        root: root.clone(),
                        nested: nested.join(".system"),
                        builtin: false,
                    });
                }
                locations.push(Location {
                    root: root.clone(),
                    nested,
                    builtin: false,
                });
            }
        }
        locations
    }

    /// Reopen a frozen snapshot without reading rules or enumerating skills.
    /// A different workspace must not silently inherit a session's history.
    pub fn persisted(
        &self,
        session: &tuka_runtime::Session,
        documents: &dyn tuka_runtime::Documents,
    ) -> Result<Snapshot> {
        let mark = session.snapshot_marker();
        // Keep each generation addressable after rollback. A foreground
        // summary does not change the binding of its own active turn.
        const KEY: &str = "workspace.v1";
        let key = if mark.is_empty() {
            KEY.to_owned()
        } else {
            format!("{KEY}/{mark}")
        };
        if let Some(doc) = documents.get(session.scope(), &key)? {
            let old: Snapshot = serde_json::from_slice(&doc.body).map_err(|_| Error::Storage)?;
            let mut old = old;
            old.binding.desktop = self.desktop;
            if old.binding != *self || old.mark != mark {
                return Err(Error::Conflict);
            }
            return Ok(old);
        }
        if !mark.is_empty() {
            let initial = documents
                .get(session.scope(), KEY)?
                .ok_or(Error::Conflict)?;
            let previous: Snapshot =
                serde_json::from_slice(&initial.body).map_err(|_| Error::Storage)?;
            let mut previous = previous;
            previous.binding.desktop = self.desktop;
            if previous.binding != *self {
                return Err(Error::Conflict);
            }
            // Older native directories only stored the latest generation.
            if previous.mark == mark {
                return Ok(previous);
            }
        }
        if session.prefix().is_some() {
            return Err(Error::Conflict);
        }
        let mut marks = session
            .entries()
            .iter()
            .filter(|e| match &e.change {
                tuka_runtime::Change::Summary { .. } => true,
                tuka_runtime::Change::Saved(old) => old.order.is_some() && old.checkpoint.is_some(),
                _ => false,
            })
            .map(|e| &e.id.0)
            .peekable();
        let public_mark = if marks.peek().is_some() {
            let mut n = 0;
            let last = marks.inspect(|_| n += 1).last().ok_or(Error::Storage)?;
            format!("{n}:{last}")
        } else {
            String::new()
        };
        let old = if mark.is_empty() && self.desktop {
            documents
                .get(session.scope(), "workspace.saved")?
                .and_then(|doc| self.restore_public(&doc.body, &public_mark))
        } else {
            None
        };
        let snapshot = match old {
            Some(s) => s,
            None => self.freeze(None, mark)?,
        };
        let mut data = serde_json::to_value(&snapshot).map_err(|_| Error::Storage)?;
        if self.desktop {
            data["public"] = snapshot.public_context(&public_mark)?;
        }
        let body = serde_json::to_vec(&data).map_err(|_| Error::Storage)?;
        documents.put(session.scope(), &key, 0, &body)?;
        Ok(snapshot)
    }

    // Restore metadata from the original owner's frozen session. A path in
    // SQLite is never a grant. Rebind each record to an authorized source.
    fn restore_public(&self, bytes: &[u8], mark: &str) -> Option<Snapshot> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Workspace {
            bound_roots: Option<Vec<PathBuf>>,
            #[serde(default)]
            roots: Vec<PathBuf>,
            #[serde(default)]
            missing: Vec<PathBuf>,
            #[serde(default)]
            compaction_mark: String,
            prompt: String,
            skills: Vec<Value>,
        }
        let ws: Workspace = serde_json::from_slice(bytes).ok()?;
        let same = match ws.bound_roots {
            Some(roots) => roots == self.roots,
            None => {
                self.roots.len() == ws.roots.len() + ws.missing.len()
                    && self
                        .roots
                        .iter()
                        .filter(|p| ws.roots.contains(p))
                        .eq(&ws.roots)
                    && self
                        .roots
                        .iter()
                        .filter(|p| ws.missing.contains(p))
                        .eq(&ws.missing)
            }
        };
        if !same || ws.compaction_mark != mark {
            return None;
        }
        let locations = self.locations();
        let mut skills = BTreeMap::new();
        for item in ws.skills {
            let path = Path::new(item["path"].as_str()?);
            let folder = path.parent()?;
            let directory = folder.file_name()?.to_str()?.to_owned();
            let header: Metadata = serde_json::from_value(item.clone()).ok()?;
            let source = locations
                .iter()
                .position(|base| base.path().join(&directory).join("SKILL.md") == path);
            let target = source.and_then(|i| {
                if locations[i].builtin || self.link_roots.is_empty() || !folder.is_symlink() {
                    return None;
                }
                self.linked(folder, None).ok().map(|(_, p)| p)
            });
            skills.insert(
                header.name.clone(),
                Skill {
                    header,
                    source: source.unwrap_or(usize::MAX),
                    directory,
                    target,
                },
            );
        }
        Some(Snapshot {
            binding: self.clone(),
            mark: String::new(),
            rules: vec![],
            skills,
            warnings: vec![],
            original_prompt: Some(ws.prompt),
        })
    }

    /// Host calls at BeforeRun, and again after a committed compaction. No
    /// check of mtimes, skill directories or guidance is done on a cache hit.
    pub fn freeze(&self, previous: Option<Snapshot>, mark: &str) -> Result<Snapshot> {
        if let Some(old) = previous
            && old.binding == *self
            && old.mark == mark
        {
            return Ok(old);
        }
        for root in self
            .roots
            .iter()
            .chain(self.home.iter())
            .chain(self.bundled.iter())
            .chain(self.link_roots.iter())
            .chain(self.denied.iter())
        {
            if !root.is_absolute() || root.canonicalize().as_ref().ok() != Some(root) {
                return Err(Error::Config);
            }
        }
        if self
            .roots
            .iter()
            .chain(&self.link_roots)
            .any(|root| !self.desktop && fs::broad_root(root) || self.blocked(root))
        {
            return Err(Error::Denied);
        }
        let mut snapshot = Snapshot {
            binding: self.clone(),
            mark: mark.to_string(),
            original_prompt: None,
            rules: vec![],
            skills: BTreeMap::new(),
            warnings: vec![],
        };
        self.rules(&mut snapshot);
        let mut local = BTreeMap::new();
        for (source, location) in self.locations().iter().enumerate() {
            if self.blocked(&location.path()) {
                continue;
            }
            let Ok(dir) = location.open() else { continue };
            let mut children = dir
                .entries()
                .map_err(|_| Error::Storage)?
                .flatten()
                .map(|d| d.file_name())
                .collect::<Vec<_>>();
            children.sort();
            for child in children {
                let Some(folder) = child.to_str() else {
                    continue;
                };
                if folder.starts_with('.') || protected(&child) {
                    continue;
                }
                let path = location.path().join(folder);
                if self.blocked(&path) {
                    continue;
                }
                let (sub, target) = match dir.open_dir_nofollow(folder) {
                    Ok(d) => (d, None),
                    Err(_)
                        if !location.builtin
                            && !self.link_roots.is_empty()
                            && dir.symlink_metadata(folder).is_ok_and(|m| m.is_symlink()) =>
                    {
                        let Ok((d, target)) = self.linked(&path, None) else {
                            continue;
                        };
                        (d, Some(target))
                    }
                    Err(_) => continue,
                };
                let Ok((file, _)) = regular(&sub, OsStr::new("SKILL.md"), LIMIT) else {
                    continue;
                };
                let mut bytes = vec![];
                if file.take(HEADER as u64).read_to_end(&mut bytes).is_err() {
                    continue;
                }
                let text = String::from_utf8_lossy(&bytes).replace("\r\n", "\n");
                let Some((header, _)) = parse(&text) else {
                    snapshot
                        .warnings
                        .push(format!("Invalid SKILL.md in {}", path.display()));
                    continue;
                };
                let name = header.name.clone();
                let skill = Skill {
                    header,
                    source,
                    directory: folder.to_string(),
                    target,
                };
                if location.builtin {
                    if !self.excluded_builtins.contains(&name) {
                        snapshot.skills.insert(name, skill);
                    }
                } else {
                    local.insert(name, skill);
                }
            }
        }
        if self
            .required_builtins
            .iter()
            .any(|s| !snapshot.skills.contains_key(s))
        {
            return Err(Error::Config);
        }
        if local.len() > 256 {
            snapshot
                .warnings
                .push("Skill catalog limited to 256 entries".into());
        }
        snapshot.skills.extend(local.into_iter().take(256));
        Ok(snapshot)
    }
    fn blocked(&self, path: &Path) -> bool {
        self.denied.iter().any(|p| path.starts_with(p))
    }
    fn rules(&self, snapshot: &mut Snapshot) {
        let mut seen = BTreeSet::new();
        let mut total = 0usize;
        let mut add = |dir: &Path, relative: &str, scope: &str| {
            let path = dir.join(relative);
            if self.blocked(&path) || !seen.insert(path.clone()) {
                return;
            }
            let Ok(root) = Dir::open_ambient_dir(dir, ambient_authority()) else {
                return;
            };
            let rel = Path::new(relative);
            let Ok(parent) = descend(&root, rel.parent().unwrap_or(Path::new("")), false) else {
                return;
            };
            let Some(name) = rel.file_name() else { return };
            let Ok((bytes, _)) = checked_file(&parent, name, HEADER) else {
                return;
            };
            if total + bytes.len() > 4 * HEADER {
                snapshot.warnings.push(format!(
                    "instruction context limit exceeded: {}",
                    path.display()
                ));
                return;
            }
            total += bytes.len();
            snapshot.rules.push(Rule {
                path,
                scope: scope.to_owned(),
                content: String::from_utf8_lossy(&bytes).into_owned(),
            });
        };
        if let Some(home) = &self.home {
            add(home, ".agents/AGENTS.md", "user");
            add(home, ".tuka/TUKA.md", "user");
        }
        for root in &self.roots {
            for dir in root.ancestors().collect::<Vec<_>>().into_iter().rev() {
                for name in ["AGENTS.md", "TUKA.md", ".tuka/TUKA.md"] {
                    add(dir, name, &dir.to_string_lossy());
                }
            }
        }
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('\'', "&#39;")
        .replace('"', "&#34;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

impl Snapshot {
    /// Client metadata only. Instruction text and unrequested skill bodies
    /// stay out of the workspace response.
    pub fn context(&self) -> Value {
        let locations = self.binding.locations();
        let instructions = self
            .rules
            .iter()
            .map(|r| json!({"path":r.path,"scope":r.scope}))
            .collect::<Vec<_>>();
        let skills = self
            .skills
            .values()
            .filter_map(|s| {
                let path = locations
                    .get(s.source)?
                    .path()
                    .join(&s.directory)
                    .join("SKILL.md");
                Some(json!({"name":s.header.name,"description":s.header.description,"path":path}))
            })
            .collect::<Vec<_>>();
        json!({"instructions":instructions,"skills":skills,"warnings":self.warnings,"roots":self.roots(),
            "workingDirectory":self.roots().first(),"workspaceRoots":self.roots()})
    }

    pub fn checkpoint(&self) -> &str {
        &self.mark
    }

    pub fn roots(&self) -> &[PathBuf] {
        &self.binding.roots
    }
    /// Same workspace part and ordering as workspace.Context.Prompt.
    pub fn workspace_instruction(&self) -> String {
        if let Some(saved) = &self.original_prompt {
            return saved.clone();
        }
        let mut out = String::from("\n\n## Local coding workspace\n");
        if let Some((first, others)) = self.binding.roots.split_first() {
            out += &format!("Default working directory (cwd): {}\n", first.display());
            if !others.is_empty() {
                out += "\nAdditional project directories (use absolute paths):\n";
                for root in others {
                    out += &format!("- {}\n", root.display());
                }
            }
            out += "Relative file paths and shell working directories resolve against cwd only.\n";
            out += "These directories are task context, not a write allowlist.\n";
        }
        out += "Before editing a subdirectory, check for local AGENTS.md / TUKA.md / .tuka/TUKA.md (deeper scope wins; TUKA.md overrides AGENTS.md; user request takes precedence).\n";
        for rule in &self.rules {
            out += &format!(
                "\n### Instructions: {} (scope: {})\n{}\n",
                rule.path.display(),
                rule.scope,
                rule.content
            );
        }
        for warning in &self.warnings {
            out += &format!("\nContext warning: {}\n", warning);
        }
        out
    }

    fn public_context(&self, mark: &str) -> Result<Value> {
        let mut skills = vec![];
        let locations = self.binding.locations();
        for s in self.skills.values() {
            let mut header = serde_json::to_value(&s.header).map_err(|_| Error::Storage)?;
            if let Some(allowed) = header
                .as_object_mut()
                .and_then(|v| v.remove("allowed-tools"))
            {
                header["allowedTools"] = allowed;
            }
            if let Some(loc) = locations.get(s.source) {
                header["path"] = json!(loc.path().join(&s.directory).join("SKILL.md"));
            } else {
                // Its root is unavailable on this host. Keep the original
                // public context intact for a future launch on that host.
                return Ok(Value::Null);
            }
            skills.push(header);
        }
        Ok(
            json!({"boundRoots":self.binding.roots,"compactionMark":mark,
            "prompt":self.workspace_instruction(),"skills":skills}),
        )
    }

    pub fn catalog(&self) -> impl Iterator<Item = &Metadata> {
        self.skills.values().map(|s| &s.header)
    }
    pub fn xml(&self) -> String {
        let mut xml = "<available_skills>\n".to_string();
        for meta in self.catalog() {
            xml += &format!(
                "<skill>\n<name>\n{}\n</name>\n<description>\n{}\n</description>\n</skill>\n",
                escape(&meta.name),
                escape(&meta.description)
            );
        }
        xml += "</available_skills>";
        xml
    }
    fn locate(&self, name: &str) -> fs::Result<(&Skill, Dir, PathBuf, bool)> {
        let sk = self.skills.get(name).ok_or("skill not found")?;
        let locations = self.binding.locations();
        let source = locations.get(sk.source).ok_or("invalid skill source")?;
        let path = source.path().join(&sk.directory);
        if Path::new(&sk.directory).file_name() != Some(OsStr::new(&sk.directory))
            || sk.directory.starts_with('.')
            || protected(OsStr::new(&sk.directory))
            || self.binding.blocked(&path)
        {
            return Err("invalid skill path");
        }
        let parent = source.open()?;
        if let Some(target) = &sk.target {
            if source.builtin
                || !parent
                    .symlink_metadata(&sk.directory)
                    .is_ok_and(|m| m.is_symlink())
            {
                return Err("skill link changed");
            }
            let (dir, base) = self.binding.linked(&path, Some(target))?;
            return Ok((sk, dir, base, false));
        }
        let dir = parent
            .open_dir_nofollow(&sk.directory)
            .map_err(|_| "skill directory unavailable")?;
        Ok((sk, dir, path, source.builtin))
    }

    pub fn instructions(&self, name: &str) -> fs::Result<Value> {
        let (skill, dir, path, builtin) = self.locate(name)?;
        let bytes = checked_file(&dir, OsStr::new("SKILL.md"), LIMIT)?.0;
        let text = String::from_utf8(bytes)
            .map_err(|_| "invalid skill text")?
            .replace("\r\n", "\n");
        let (header, body) = parse(&text).ok_or("invalid frontmatter")?;
        if header.name != name {
            return Err("skill identity changed");
        }
        let instructions = if builtin {
            body.to_owned()
        } else {
            format!(
                "{}\n\n---\nLocal skill directory (accessible via shell): `{}`\n",
                body.trim(),
                path.display()
            )
        };
        Ok(json!({"skill_name":name,"instructions":instructions,"frontmatter":skill.header}))
    }

    pub fn resource(&self, name: &str, raw: &str) -> fs::Result<Value> {
        if raw.contains(['\\', '\0'])
            || !matches!(
                raw.split('/').next(),
                Some("references" | "assets" | "scripts")
            )
            || raw
                .split('/')
                .any(|s| s.is_empty() || s == "." || s == ".." || protected(OsStr::new(s)))
        {
            return Err("invalid skill resource path");
        }
        let (_, dir, base, _) = self.locate(name)?;
        // Validate the live skill on the same handle used for the resource.
        let bytes = checked_file(&dir, OsStr::new("SKILL.md"), LIMIT)?.0;
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| "invalid skill text")?
            .replace("\r\n", "\n");
        let (header, _) = parse(&text).ok_or("invalid frontmatter")?;
        if header.name != name {
            return Err("skill identity changed");
        }
        let path = Path::new(raw);
        if self.binding.blocked(&base.join(path)) {
            return Err("protected resource");
        }
        let parent = descend(&dir, path.parent().ok_or("invalid path")?, false)?;
        let bytes = checked_file(&parent, path.file_name().ok_or("invalid file")?, LIMIT)?.0;
        Ok(json!({"skill_name":name,"path":raw,"content":String::from_utf8_lossy(&bytes)}))
    }

    pub fn register(self: Arc<Self>, registry: &mut Registry) -> Result<()> {
        for name in ["list_skills", "load_skill", "load_skill_resource"] {
            registry.register(declaration(name)?, Access::Read, true, self.clone())?;
        }
        Ok(())
    }
}

#[async_trait]
impl Tool for Snapshot {
    async fn invoke(&self, context: &ToolContext<'_>) -> ToolResult {
        let Ok(args) = serde_json::from_str::<Value>(&context.call.arguments) else {
            return ToolResult::error("invalid arguments");
        };
        let arg = |key: &str| args[key].as_str().unwrap_or("");
        let result = match context.call.name.as_str() {
            "list_skills" => Ok(json!({"result":self.xml()})),
            "load_skill" => self.instructions(arg("name")),
            "load_skill_resource" => self.resource(arg("skill_name"), arg("resource_path")),
            _ => Err("unknown skill operation"),
        };
        match result {
            Ok(value) => ToolResult::json(value),
            Err(e) => ToolResult::error(e),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{create_dir_all, write};
    #[test]
    #[cfg(unix)]
    fn shared_directory_link_is_bound_to_approved_target() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let project = dir.join("project");
        let links = dir.join("skill-packs");
        let catalog = project.join(".agents/skills");
        create_dir_all(&catalog).unwrap();
        for name in ["one", "two"] {
            let root = links.join(name);
            create_dir_all(root.join("references")).unwrap();
            write(
                root.join("SKILL.md"),
                format!("---\nname: shared\ndescription: {name}\n---\n{name}"),
            )
            .unwrap();
            write(root.join("references/test"), name).unwrap();
        }
        let link = catalog.join("shared");
        symlink(links.join("one"), &link).unwrap();
        let mut source = Sources {
            roots: vec![project],
            ..Default::default()
        };
        assert_eq!(source.freeze(None, "").unwrap().catalog().count(), 0);
        source.link_roots.push(links.clone());
        let frozen = source.freeze(None, "").unwrap();
        assert_eq!(
            frozen.resource("shared", "references/test").unwrap()["content"],
            "one"
        );
        std::fs::remove_file(&link).unwrap();
        symlink(links.join("two"), &link).unwrap();
        assert!(frozen.instructions("shared").is_err());
        let updated = source.freeze(Some(frozen), "new").unwrap();
        assert_eq!(
            updated.resource("shared", "references/test").unwrap()["content"],
            "two"
        );
    }

    #[test]
    fn snapshot_does_not_grant_live_permissions_or_rewrite_prefix() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let home = base.join("home");
        let project = base.join("project");
        let source = Sources {
            roots: vec![project.clone()],
            home: Some(home.clone()),
            ..Sources::default()
        };
        for (path, name, desc) in [
            (
                home.join(".codex/skills/.system/private"),
                "private",
                "excluded",
            ),
            (home.join(".agents/skills/shared"), "shared", "user"),
            (project.join(".codex/skills/shared"), "shared", "fallback"),
            (
                project.join(".tuka/skills/shared"),
                "shared",
                "project & priority",
            ),
        ] {
            create_dir_all(&path).unwrap();
            write(path.join("SKILL.md"),format!("---\nname: {name}\ndescription: {desc}\nallowed-tools: Read, Bash(go test:*)\nmetadata:\n  requirements:\n    bins: [git]\n---\ninitial")).unwrap();
        }
        let dir = project.join(".tuka/skills/shared");
        write(project.join("AGENTS.md"), "old").unwrap();
        let first = source.freeze(None, "").unwrap();
        assert_eq!(first.catalog().count(), 1);
        assert!(first.xml().contains("project &amp; priority"));
        assert_eq!(
            first.catalog().next().unwrap().allowed_tools,
            ["Read", "Bash(go test:*)"]
        );
        let old = serde_json::to_vec(&first).unwrap();
        write(project.join("AGENTS.md"), "new").unwrap();
        write(
            dir.join("SKILL.md"),
            "---\nname: shared\ndescription: updated\n---\nfresh",
        )
        .unwrap();
        create_dir_all(dir.join("references")).unwrap();
        write(dir.join("references/a"), "resource").unwrap();
        let second = source
            .freeze(Some(serde_json::from_slice(&old).unwrap()), "")
            .unwrap();
        assert_eq!(second.xml(), first.xml());
        assert!(
            second.instructions("shared").unwrap()["instructions"]
                .as_str()
                .unwrap()
                .starts_with("fresh")
        );
        assert_eq!(
            second.resource("shared", "references/a").unwrap()["content"],
            "resource"
        );
        assert!(second.resource("shared", "references/../SKILL.md").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(project.join("AGENTS.md"), dir.join("references/escape"))
                .unwrap();
            assert!(second.resource("shared", "references/escape").is_err());
        }
        let refreshed = source.freeze(Some(second), "compact-1").unwrap();
        assert!(refreshed.xml().contains("updated"));
        assert_eq!(refreshed.rules.last().unwrap().content, "new");
    }
}
