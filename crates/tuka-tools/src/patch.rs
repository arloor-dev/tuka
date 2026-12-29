//! Codex patch grammar as used by Tuka. All source hunks and destinations
//! are checked before the first write. Publication is per file, in order.
use crate::{
    files::{Files, parse},
    fs::{Digest32, FileKey, Result, digest},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashSet, time::Instant};
use tuka_runtime::CancellationToken;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Patch {
    patch: String,
}

struct Operation<'a> {
    path: &'a str,
    action: &'static str,
    source: FileKey,
    original: Option<Digest32>,
    destination: Option<(&'a str, FileKey, Option<Digest32>)>,
    content: String,
}

#[derive(Default)]
struct Hunk<'a> {
    anchor: &'a str,
    before: Vec<&'a str>,
    after: Vec<&'a str>,
    context: Vec<(usize, usize)>,
    eof: bool,
}

fn hunks<'a>(input: &[&'a str]) -> Result<Vec<Hunk<'a>>> {
    let mut result = vec![];
    let mut hunk = Hunk::default();
    let mut started = false;
    for &line in input {
        let marker = line.trim_end();
        if marker == "@@" || marker.starts_with("@@ ") {
            if started {
                if hunk.before.is_empty() && hunk.after.is_empty() {
                    return Err("empty patch hunk");
                }
                result.push(hunk);
            }
            hunk = Hunk {
                anchor: marker.strip_prefix("@@ ").unwrap_or(""),
                ..Hunk::default()
            };
        } else if marker == "*** End of File" {
            if hunk.before.is_empty() && hunk.after.is_empty() {
                return Err("empty EOF hunk");
            }
            hunk.eof = true;
        } else if hunk.eof {
            if !marker.is_empty() {
                return Err("expected @@ after EOF");
            }
        } else if let Some(text) = line.strip_prefix('+') {
            hunk.after.push(text);
        } else if let Some(text) = line.strip_prefix('-') {
            hunk.before.push(text);
        } else if line.is_empty() || line.starts_with(' ') {
            let text = line.strip_prefix(' ').unwrap_or("");
            hunk.context.push((hunk.before.len(), hunk.after.len()));
            hunk.before.push(text);
            hunk.after.push(text);
        } else {
            return Err("invalid patch hunk");
        }
        started = true;
    }
    if hunk.before.is_empty() && hunk.after.is_empty() {
        return Err("empty update");
    }
    result.push(hunk);
    Ok(result)
}

fn punctuation(s: &str) -> String {
    s.trim()
        .chars()
        .map(|c| match c {
            '‐'..='―' | '−' => '-',
            '‘'..='‛' => '\'',
            '“'..='‟' => '"',
            '\u{00a0}' | '\u{2002}'..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}' => ' ',
            _ => c,
        })
        .collect()
}

fn locate(
    lines: &[(&str, &str)],
    expected: &[&str],
    start: usize,
    eof: bool,
    budget: &mut usize,
) -> Result<Option<usize>> {
    if expected.is_empty() {
        return Ok(Some(start));
    }
    let Some(last) = lines.len().checked_sub(expected.len()) else {
        return Ok(None);
    };
    let first = if eof { start.max(last) } else { start };
    for pass in 0..4 {
        'position: for i in first..=last {
            for ((actual, _), want) in lines[i..].iter().zip(expected) {
                let cost = if pass == 0 && actual.len() != want.len() {
                    1
                } else {
                    1 + actual.len() + want.len()
                };
                *budget = budget
                    .checked_sub(cost)
                    .ok_or("patch context search limit exceeded")?;
                let ok = match pass {
                    0 => actual == want,
                    1 => actual.trim_end() == want.trim_end(),
                    2 => actual.trim() == want.trim(),
                    _ => punctuation(actual) == punctuation(want),
                };
                if !ok {
                    continue 'position;
                }
            }
            return Ok(Some(i));
        }
    }
    Ok(None)
}

fn update(path: &str, mut original: &str, body: &[&str]) -> std::result::Result<String, String> {
    let mut lines = vec![];
    while !original.is_empty() {
        if lines.len() > 1_000_000 {
            return Err("too many lines in patch source".into());
        }
        let p = original.find(['\r', '\n']).unwrap_or(original.len());
        let n = if original[p..].starts_with("\r\n") {
            2
        } else {
            usize::from(p < original.len())
        };
        lines.push((&original[..p], &original[p..p + n]));
        original = &original[p + n..];
    }
    let ending = lines
        .first()
        .map(|l| l.1)
        .filter(|e| !e.is_empty())
        .unwrap_or("\n");
    let mut budget = 64 << 20;
    let mut cursor = 0;
    let mut replacements = vec![];
    for (index, mut h) in hunks(body)?.into_iter().enumerate() {
        let number = index + 1;
        if !h.anchor.is_empty() {
            cursor = locate(&lines, &[h.anchor], cursor, false, &mut budget)?
                .ok_or_else(|| format!("patch anchor not found in {path:?} (hunk {number})"))?
                + 1;
        }
        if h.before.is_empty() {
            replacements.push((lines.len(), 0, h.after));
            continue;
        }
        let mut found = locate(&lines, &h.before, cursor, h.eof, &mut budget)?;
        if found.is_none() && h.before.last() == Some(&"") {
            h.before.pop();
            if h.after.last() == Some(&"") {
                h.after.pop();
            }
            found = locate(&lines, &h.before, cursor, h.eof, &mut budget)?;
        }
        let found = found
            .ok_or_else(|| format!("expected patch lines not found in {path:?} (hunk {number})"))?;
        let (mut old, mut new) = (0, 0);
        for (a, b) in h.context {
            if a >= h.before.len() || b >= h.after.len() {
                break;
            }
            if old != a || new != b {
                replacements.push((found + old, a - old, h.after[new..b].to_vec()));
            }
            old = a + 1;
            new = b + 1;
        }
        if old != h.before.len() || new != h.after.len() {
            replacements.push((found + old, h.before.len() - old, h.after[new..].to_vec()));
        }
        cursor = found + h.before.len();
    }
    replacements.sort_by_key(|r| r.0);
    let mut result = String::new();
    let mut copied = 0;
    replacements.push((lines.len(), 0, vec![]));
    for (start, count, added) in replacements {
        if start < copied || start + count > lines.len() {
            return Err("overlapping patch hunks".into());
        }
        for (text, eol) in &lines[copied..start] {
            result.push_str(text);
            result.push_str(if eol.is_empty() { ending } else { eol });
        }
        for line in added {
            result.push_str(line);
            result.push_str(ending);
        }
        copied = start + count;
    }
    Ok(result)
}

// Only file headers ignore surrounding whitespace. Hunk bodies retain
// their prefixes and trailing whitespace, including on added lines.
fn file_header(line: &str) -> Option<(&'static str, &str)> {
    let line = line.trim();
    [
        ("*** Add File: ", "add"),
        ("*** Delete File: ", "delete"),
        ("*** Update File: ", "update"),
    ]
    .into_iter()
    .find_map(|(prefix, action)| line.strip_prefix(prefix).map(|path| (action, path)))
}

fn prepare<'a>(
    files: &Files,
    text: &'a str,
    cancel: &CancellationToken,
) -> std::result::Result<Vec<Operation<'a>>, String> {
    let lines: Vec<_> = text.trim().lines().collect();
    let mut input = lines.as_slice();
    if input.len() >= 4
        && matches!(input[0], "<<EOF" | "<<'EOF'" | "<<\"EOF\"")
        && input.last() == Some(&"EOF")
    {
        input = &input[1..input.len() - 1];
    }
    if input.first().map(|s| s.trim()) != Some("*** Begin Patch")
        || input.last().map(|s| s.trim()) != Some("*** End Patch")
    {
        return Err("invalid patch markers".into());
    }
    input = &input[1..input.len() - 1];
    let ws = &files.workspace;
    let mut seen = HashSet::new();
    let mut plan = vec![];
    let mut bytes = 0;
    let mut resolve = |raw: &str| -> Result<(FileKey, Option<String>)> {
        let key = ws.key(raw)?;
        if key.root != 0 || key.path.as_os_str().is_empty() || !seen.insert(key.clone()) {
            return Err("invalid or overlapping patch target");
        }
        let previous = if ws.exists(&key)? {
            Some(ws.text(&key, 8 << 20)?)
        } else {
            None
        };
        Ok((key, previous))
    };
    while let Some((header, rest)) = input.split_first() {
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        if plan.len() >= 128 {
            return Err("too many patch operations".into());
        }
        let (action, path) = file_header(header).ok_or("invalid patch header")?;
        let count = rest
            .iter()
            .position(|s| file_header(s).is_some())
            .unwrap_or(rest.len());
        let (mut body, remaining) = rest.split_at(count);
        input = remaining;
        let (key, previous) = resolve(path)?;
        let original = previous.as_ref().map(|s| digest(s.as_bytes()));
        let mut operation = Operation {
            path,
            action,
            source: key,
            original,
            destination: None,
            content: String::new(),
        };
        if action == "add" {
            for line in body {
                operation
                    .content
                    .push_str(line.strip_prefix('+').ok_or("expected + in add hunk")?);
                operation.content.push('\n');
            }
        } else {
            let source = previous.ok_or_else(|| format!("patch source missing: {path:?}"))?;
            if action == "delete" {
                if !body.is_empty() {
                    return Err("unexpected lines in delete".into());
                }
            } else {
                if let Some(dest) = body
                    .first()
                    .and_then(|s| s.trim_end().strip_prefix("*** Move to: "))
                {
                    let (target, prior) = resolve(dest)?;
                    operation.action = "move";
                    operation.destination =
                        Some((dest, target, prior.map(|s| digest(s.as_bytes()))));
                    body = &body[1..];
                }
                operation.content = update(path, &source, body)?;
            }
        }
        bytes += operation.content.len();
        if bytes > 32 << 20 || operation.content.len() > 8 << 20 {
            return Err("patch output too large".into());
        }
        plan.push(operation);
    }
    if plan.is_empty() {
        return Err("no files to modify".into());
    }
    Ok(plan)
}

pub(crate) fn apply(
    files: &Files,
    raw: &str,
    cancel: &CancellationToken,
    edits: &mut Vec<tuka_runtime::FileChange>,
) -> std::result::Result<Value, String> {
    let Patch { patch } = parse(raw)?;
    if patch.len() > 1 << 20 || patch.contains('\0') {
        return Err("patch too large or contains NUL".into());
    }
    let plan = prepare(files, &patch, cancel)?;
    let start = Instant::now();
    let mut changes = vec![];
    let mut summary = "Success. Updated the following files:\n".to_owned();
    let mut failure = None;
    for op in plan {
        let result = (|| {
            if cancel.is_cancelled() {
                return Err("cancelled");
            }
            let ws = &files.workspace;
            files.invalidate(&op.source)?;
            let mut change = json!({"action":op.action,"path":op.path});
            let (code, path) = if let Some((dest, key, prior)) = op.destination {
                let expected = op.original.ok_or("missing source")?;
                if digest(&ws.read(&op.source, 8 << 20)?) != expected {
                    return Err("move source changed");
                }
                files.invalidate(&key)?;
                edits.push(ws.replace(&key, op.content.as_bytes(), prior)?);
                match ws.remove(&op.source, expected) {
                    Ok(edit) => edits.push(edit),
                    Err(e) => {
                        changes.push(json!({"action":"add","path":dest}));
                        return Err(e);
                    }
                }
                change["move_to"] = json!(dest);
                ("M", dest)
            } else if op.action == "delete" {
                edits.push(ws.remove(&op.source, op.original.ok_or("missing source")?)?);
                ("D", op.path)
            } else {
                edits.push(ws.replace(&op.source, op.content.as_bytes(), op.original)?);
                (if op.action == "add" { "A" } else { "M" }, op.path)
            };
            summary += &format!("{code} {path}\n");
            changes.push(change);
            Ok(())
        })();
        if let Err(e) = result {
            failure = Some(e);
            break;
        }
    }
    let elapsed = (start.elapsed().as_secs_f64() * 10.).round() / 10.;
    let mut out = json!({"changes":changes,"message":""});
    let (key, code, text) = match failure {
        Some(e) => ("error", 1, format!("{e}\n")),
        None => ("message", 0, summary),
    };
    out[key] = json!(format!(
        "Exit code: {code}\nWall time: {elapsed} seconds\nOutput:\n{text}"
    ));
    Ok(out)
}
