//! Explicit, fresh read-only coding review. Only the supplied review task,
//! scoped diffs and versions cross from the writer, never its conversation.
use super::{CodingAgent, CodingReport, Task, coding_scope};
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use similar::TextDiff;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};
use tuka_runtime::{
    CancellationToken, Change, Error, Permissions, Result, Scope, Session, Turn, message::Content,
    user_message,
};

pub struct Baseline {
    scope: Scope,
    start: usize,
    files: BTreeMap<String, Option<String>>,
    task: Task,
}
#[derive(Serialize)]
pub struct InspectedFile {
    pub path: String,
    pub before: Option<String>,
    pub after: Option<String>,
    /// At least one change could not be accounted for by file-tool receipts.
    pub unattributed: bool,
    /// Compared with the file again after the independent session exited.
    pub current: Option<bool>,
}
#[derive(Serialize)]
pub struct Inspection {
    pub files: Vec<InspectedFile>,
    pub outside_scope: Vec<String>,
    pub reviewer: CodingReport,
    /// Coverage and freshness only. No inference of approval from model prose.
    pub complete: bool,
}
fn digest(text: &Option<String>) -> Option<[u8; 32]> {
    text.as_ref().map(|s| Sha256::digest(s.as_bytes()).into())
}
fn hex(text: &Option<String>) -> Option<String> {
    text.as_ref()
        .map(|s| format!("{:x}", Sha256::digest(s.as_bytes())))
}

impl CodingAgent {
    pub async fn baseline(&self, writer: &Session, task: Task) -> Result<Baseline> {
        if !task.verify_commands.is_empty()
            || task.task.trim().is_empty()
            || task.task.len() > 1 << 20
        {
            return Err(Error::Input);
        }
        let files = self.verifier.capture(&task.scope_paths).await?;
        Ok(Baseline {
            scope: writer.scope().clone(),
            start: writer.entries().len(),
            files,
            task,
        })
    }

    pub async fn inspect(
        &self,
        writer: &Session,
        baseline: Baseline,
        cancel: CancellationToken,
    ) -> Result<Inspection> {
        if writer.scope() != &baseline.scope || writer.entries().len() <= baseline.start {
            return Err(Error::Conflict);
        }
        let mut expected = baseline
            .files
            .iter()
            .map(|(p, v)| (p.clone(), digest(v)))
            .collect::<BTreeMap<_, _>>();
        let mut unattributed = BTreeSet::new();
        let mut outside_scope = BTreeSet::new();
        for entry in &writer.entries()[baseline.start..] {
            if let Change::Results { edits, .. } = &entry.change {
                for edit in edits.iter().flat_map(|call| &call.files) {
                    if let Some(hash) = expected.get_mut(&edit.path) {
                        if *hash != edit.before {
                            unattributed.insert(edit.path.clone());
                        }
                        *hash = edit.after;
                    } else {
                        outside_scope.insert(edit.path.clone());
                    }
                }
            }
        }
        let current = self.verifier.capture(&baseline.task.scope_paths).await?;
        let original = baseline.files;
        let (mut files, patches, hashes) = tokio::task::spawn_blocking(move || {
            let mut files = vec![];
            let mut patches = vec![];
            let mut hashes = BTreeMap::new();
            let start = std::time::Instant::now();
            for (path, before) in original {
                let after = current.get(&path).ok_or(Error::Conflict)?;
                let version = digest(after);
                hashes.insert(path.clone(), version);
                let file = InspectedFile {
                    before: hex(&before),
                    after: hex(after),
                    unattributed: unattributed.contains(&path) || expected[&path] != version,
                    path,
                    current: None,
                };
                // Include the old and new identities even for an empty create
                // or delete, which cannot be represented as a text hunk.
                let diff = TextDiff::configure()
                    .timeout(Duration::from_millis(500).saturating_sub(start.elapsed()))
                    .diff_lines(
                        before.as_deref().unwrap_or(""),
                        after.as_deref().unwrap_or(""),
                    )
                    .unified_diff()
                    .to_string();
                patches.push(
                    json!({"path":file.path,"before":file.before,"after":file.after,"diff":diff}),
                );
                files.push(file);
            }
            Ok::<_, Error>((files, patches, hashes))
        })
        .await
        .map_err(|_| Error::Conflict)??;
        let data = json!({"files":patches}).to_string();
        if data.len() > 2 << 20 {
            return Err(Error::Input);
        }
        let mut input = user_message(baseline.task.message()?);
        input.blocks.push(Content::Text(data).into());
        let mut session = Session::new(coding_scope(&writer.scope().user))?;
        let policy = Permissions::default();
        let mut turn = Turn::new(input, &policy);
        turn.cancel = cancel;
        let reviewer = self.execute(&mut session, turn, &[]).await?;
        let checks = self.verifier.check(hashes).await?;
        for (file, check) in files.iter_mut().zip(checks) {
            if file.path != check.path {
                return Err(Error::Conflict);
            }
            file.current = check.matches;
        }
        let complete = !reviewer.partial
            && outside_scope.is_empty()
            && files
                .iter()
                .all(|f| f.current == Some(true) && !f.unattributed);
        Ok(Inspection {
            reviewer,
            files,
            complete,
            outside_scope: outside_scope.into_iter().collect(),
        })
    }
}
