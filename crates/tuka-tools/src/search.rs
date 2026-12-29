use crate::{
    files::parse,
    fs::{MAX_TEXT, Result, Workspace, protected},
};
use globset::GlobBuilder;
use ignore::{WalkBuilder, types::TypesBuilder};
use regex::{Regex, RegexBuilder};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashSet},
    path::Path,
    time::{Duration, Instant},
};
use tuka_runtime::CancellationToken;

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Query {
    pattern: String,
    path: String,
    glob: String,
    output_mode: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(rename = "-B")]
    before: Option<usize>,
    #[serde(rename = "-A")]
    after: Option<usize>,
    #[serde(rename = "-C")]
    context: Option<usize>,
    #[serde(rename = "-i")]
    ignore_case: bool,
    #[serde(rename = "-n")]
    numbers: Option<bool>,
    multiline: bool,
    offset: usize,
    head_limit: Option<usize>,
    include_ignored: bool,
}

impl Default for Query {
    fn default() -> Self {
        Self {
            pattern: String::new(),
            path: String::new(),
            glob: String::new(),
            kind: String::new(),
            output_mode: "files_with_matches".into(),
            numbers: None,
            before: None,
            after: None,
            context: None,
            ignore_case: false,
            multiline: false,
            offset: 0,
            head_limit: None,
            include_ignored: false,
        }
    }
}

struct Matches {
    rows: Vec<String>,
    files: HashSet<String>,
    n: usize,
    total: usize,
    bytes: usize,
    truncated: bool,
}

impl Matches {
    fn push(&mut self, q: &Query, path: &str, text: String) {
        self.total += 1;
        if self.total <= q.offset {
            return;
        }
        let limit = q.head_limit.unwrap_or(250);
        if limit > 0 && self.rows.len() >= limit || self.bytes.saturating_add(text.len()) > 20 << 20
        {
            self.truncated = true;
            return;
        }
        self.bytes += text.len() + 1;
        self.files.insert(path.to_owned());
        self.rows.push(text);
    }
    fn add(
        &mut self,
        q: &Query,
        regex: &Regex,
        path: &str,
        text: &str,
        deadline: Instant,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let mut selected = BTreeSet::new();
        let mut n = 0;
        let mut cursor = 0;
        let mut line = 0;
        for m in regex.find_iter(text) {
            if n % 256 == 0 && (cancel.is_cancelled() || Instant::now() >= deadline) {
                return Err("search interrupted");
            }
            if m.start() == text.len() && (text.is_empty() || text.ends_with('\n')) {
                break;
            }
            n += 1;
            if q.output_mode == "files_with_matches" {
                self.push(q, path, path.into());
                return Ok(());
            }
            if q.output_mode == "content" {
                line += text[cursor..m.start()]
                    .bytes()
                    .filter(|&b| b == b'\n')
                    .count();
                cursor = m.start();
                let end = line
                    + m.as_str()
                        .trim_end_matches('\n')
                        .bytes()
                        .filter(|&b| b == b'\n')
                        .count();
                if end > line + 100_000 || selected.len() > 100_000 {
                    return Err("too many selected lines; narrow search");
                }
                selected.extend(line..=end);
            }
        }
        if n == 0 {
            return Ok(());
        }
        if q.output_mode == "count_matches" {
            self.n += n;
            self.files.insert(path.to_owned());
            self.push(q, path, format!("{path}:{n}"));
            return Ok(());
        }
        let before = q.context.or(q.before).unwrap_or_default();
        let after = q.context.or(q.after).unwrap_or_default();
        let mut prev = None;
        for (i, value) in text.lines().enumerate() {
            if i % 256 == 0 && (cancel.is_cancelled() || Instant::now() >= deadline) {
                return Err("search interrupted");
            }
            if selected
                .range(i.saturating_sub(after)..=i.saturating_add(before))
                .next()
                .is_none()
            {
                continue;
            }
            if (before > 0 || after > 0) && prev.is_some_and(|n| n + 1 < i) {
                self.push(q, path, "--".into());
            }
            let sep = if selected.contains(&i) { ":" } else { "-" };
            let payload = if q.numbers.unwrap_or(true) {
                format!("{path}{sep}{}{sep}{value}", i + 1)
            } else {
                format!("{path}:{value}")
            };
            self.push(q, path, payload);
            prev = Some(i);
        }
        Ok(())
    }
}

pub(crate) fn search(
    ws: &Workspace,
    op: &str,
    raw: &str,
    cancel: &CancellationToken,
) -> Result<Value> {
    let q: Query = parse(raw)?;
    if q.pattern.is_empty()
        || q.pattern.len() > 65536
        || !matches!(
            q.output_mode.as_str(),
            "files_with_matches" | "content" | "count_matches"
        )
    {
        return Err("invalid search query");
    }
    let key = ws.key(&q.path)?;
    let base = ws.absolute(&key);
    if ws.directory(&key).is_err() && (op == "Glob" || !ws.exists(&key)?) {
        return Err("search path is unavailable");
    }
    let is_glob = op == "Glob";
    let pattern = if is_glob { &q.pattern } else { &q.glob };
    let filter = if !pattern.is_empty() {
        Some(
            GlobBuilder::new(pattern)
                .literal_separator(true)
                .build()
                .map_err(|_| "invalid glob")?
                .compile_matcher(),
        )
    } else {
        None
    };
    let regex = if is_glob {
        None
    } else {
        Some(
            RegexBuilder::new(&q.pattern)
                .case_insensitive(q.ignore_case)
                .multi_line(true)
                .crlf(true)
                .dot_matches_new_line(q.multiline)
                .size_limit(8 << 20)
                .build()
                .map_err(|_| "invalid regular expression")?,
        )
    };
    let mut walker = WalkBuilder::new(&base);
    walker
        .hidden(false)
        .require_git(false)
        .git_global(false)
        .parents(false)
        .follow_links(false)
        .git_ignore(!q.include_ignored)
        .git_exclude(!q.include_ignored)
        .ignore(!q.include_ignored)
        .filter_entry(|e| e.depth() == 0 || !protected(e.file_name()))
        .sort_by_file_name(Ord::cmp);
    if !q.kind.is_empty() {
        let mut types = TypesBuilder::new();
        types.add_defaults().select(&q.kind);
        walker.types(types.build().map_err(|_| "unknown file type")?);
    }
    let mut matches = Matches {
        rows: vec![],
        files: HashSet::new(),
        n: 0,
        total: 0,
        bytes: 0,
        truncated: false,
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut entries = vec![];
    let mut bytes = 0;
    for entry in walker.build().flatten() {
        if cancel.is_cancelled() || Instant::now() >= deadline {
            return Err("search interrupted");
        }
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path();
        let Some(raw) = path.to_str() else { continue };
        let Ok(key) = ws.key(raw) else { continue };
        let relative = path.strip_prefix(&base).unwrap_or(path);
        if let Some(filter) = &filter
            && !filter.is_match(relative)
            && (pattern.contains('/') || !filter.is_match(Path::new(entry.file_name())))
        {
            continue;
        }
        let display = if key.root != 0 {
            path
        } else if is_glob {
            relative
        } else {
            &key.path
        };
        let name = display.to_string_lossy();
        if let Some(regex) = &regex {
            let Ok(text) = ws.text(&key, MAX_TEXT) else {
                continue;
            };
            bytes += text.len();
            if bytes > 512 << 20 {
                return Err("search exceeds limit; narrow search");
            }
            matches.add(&q, regex, &name, &text, deadline, cancel)?;
        } else {
            let Ok(meta) = entry.metadata() else { continue };
            entries.push((std::cmp::Reverse(meta.modified().ok()), name.into_owned()));
            if entries.len() > 100_000 {
                return Err("too many files; narrow search");
            }
        }
    }
    if is_glob {
        entries.sort();
        let n = entries.len();
        let mut msg = if n == 0 {
            format!("No matches found for pattern {:?}.", q.pattern)
        } else {
            format!("Found {n} matches for pattern {:?}.", q.pattern)
        };
        if n > 100 {
            msg += " Only the first 100 matches are returned; use a more specific pattern."
        }
        return Ok(
            json!({"files":entries.into_iter().take(100).map(|(_,p)|p).collect::<Vec<_>>(),"total_found":n,"truncated":n>100,"message":msg}),
        );
    }
    if matches.n > 0 {
        matches.rows.insert(
            0,
            format!(
                "Found {} total occurrences across {} files.",
                matches.n,
                matches.files.len()
            ),
        );
    }
    if matches.rows.is_empty() {
        matches.rows.push("No matches found".into())
    }
    if matches.truncated {
        matches.rows.push(format!(
            "Results truncated (total: {}). Use offset={} to see more.",
            matches.total,
            q.offset.saturating_add(matches.rows.len())
        ));
    }
    let mut result = json!({"mode":q.output_mode,"num_files":matches.files.len(),"content":matches.rows.join("\n"),"truncated":matches.truncated});
    if matches.n > 0 {
        result["num_matches"] = json!(matches.n);
    }
    Ok(result)
}

#[test]
fn nullable_arguments_match_declaration() {
    serde_json::from_value::<Query>(crate::nullable_args("Grep")).unwrap();
}
