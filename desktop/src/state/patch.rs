use serde_json::Value;
use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileOp {
    Edit,
    Write,
    Delete,
    Move,
}

/// Index the original tool argument once. Only visible rows need styled strings.
#[derive(Debug, Clone, PartialEq)]
pub struct PatchFile {
    pub op: FileOp,
    pub path: String,
    pub move_to: Option<String>,
    pub body: Range<usize>,
    pub rows: usize,
    pub added: usize,
    pub removed: usize,
}

impl PatchFile {
    pub fn parse(patch: &str) -> Vec<Self> {
        let mut files: Vec<Self> = Vec::new();
        let mut offset = 0;
        let mut started = false;
        for raw in patch.split_inclusive('\n') {
            offset += raw.len();
            let line = raw.trim_end_matches(['\r', '\n']);
            let marker = line.trim();
            if !started {
                started = marker == "*** Begin Patch";
                continue;
            }
            if marker == "*** End Patch" {
                return files;
            }
            let header = [
                ("*** Update File: ", FileOp::Edit),
                ("*** Add File: ", FileOp::Write),
                ("*** Delete File: ", FileOp::Delete),
            ]
            .into_iter()
            .find_map(|(prefix, op)| marker.strip_prefix(prefix).map(|path| (op, path)));
            if let Some((op, path)) = header {
                files.push(Self {
                    op,
                    path: path.into(),
                    move_to: None,
                    body: offset..offset,
                    rows: 0,
                    added: 0,
                    removed: 0,
                });
                continue;
            }
            let Some(file) = files.last_mut() else {
                return Vec::new();
            };
            if file.op == FileOp::Edit
                && file.rows == 0
                && let Some(to) = line.trim_end().strip_prefix("*** Move to: ")
            {
                file.op = FileOp::Move;
                file.move_to = Some(to.into());
                file.body = offset..offset;
                continue;
            }
            file.body.end = offset;
            if line.trim_end() != "*** End of File" {
                file.rows += 1;
                file.added += usize::from(line.starts_with('+'));
                file.removed += usize::from(line.starts_with('-'));
            }
        }
        // Incomplete or unrecognized input stays accessible in the generic tool card.
        Vec::new()
    }
}

/// The daemon reports only committed changes, including on partial failure.
pub fn applied_change(change: &Value) -> Option<(&str, FileOp)> {
    let path = change.get("path")?.as_str()?;
    match change.get("action")?.as_str()? {
        "add" => Some((path, FileOp::Write)),
        "update" => Some((path, FileOp::Edit)),
        "delete" => Some((path, FileOp::Delete)),
        "move" => Some((change.get("move_to")?.as_str()?, FileOp::Move)),
        _ => None,
    }
}
