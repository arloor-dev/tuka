//! Host-resolved resource identities. Resolving symlinks, platform case rules
//! and sandbox policy is mandatory before registering a task.
use crate::{Error, Result, message::TaskId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    pub reads: BTreeSet<String>,
    pub writes: BTreeSet<String>,
    pub exclusive: BTreeSet<String>,
}

fn under(path: &str, root: &str) -> bool {
    path == root || path.strip_prefix(root).is_some_and(|s| s.starts_with('/'))
}

impl Scope {
    pub fn validate(&self, granted: &Self) -> Result<()> {
        for (paths, allowed) in [
            (&self.reads, &granted.reads),
            (&self.writes, &granted.writes),
        ] {
            for path in paths {
                if path.contains(['\0', '\\', ':'])
                    || path.split('/').any(|x| matches!(x, "" | "." | ".."))
                    || !allowed.iter().any(|base| under(path, base))
                {
                    return Err(Error::Denied);
                }
            }
        }
        if !self.exclusive.is_subset(&granted.exclusive) {
            return Err(Error::Denied);
        }
        Ok(())
    }
    pub fn conflicts(&self, rhs: &Self) -> bool {
        let overlaps = |l: &Self, r: &Self| {
            l.writes.iter().any(|a| {
                r.reads
                    .iter()
                    .chain(&r.writes)
                    .any(|b| under(a, b) || under(b, a))
            })
        };
        !self.exclusive.is_disjoint(&rhs.exclusive) || overlaps(self, rhs) || overlaps(rhs, self)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Origin {
    Existing,
    Own,
    Sibling,
    External,
    Unknown,
}

/// Attribute a change only with corresponding host audit evidence.
pub fn origin(task: &TaskId, initial: bool, writer: Option<&TaskId>, outside: bool) -> Origin {
    match (initial, writer, outside) {
        (_, Some(_), true) => Origin::Unknown,
        (_, _, true) => Origin::External,
        (_, Some(t), false) if t == task => Origin::Own,
        (_, Some(_), false) => Origin::Sibling,
        (true, None, false) => Origin::Existing,
        _ => Origin::Unknown,
    }
}

/// Contains only authorized public revision identifiers. No parent prompt,
/// child history, credentials or implementation-side reasoning.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Review {
    pub plan: String,
    pub contract: String,
    pub files: BTreeMap<String, String>,
}
impl Review {
    pub fn current(&self, now: &Self) -> bool {
        !self.files.is_empty()
            && self.plan == now.plan
            && self.contract == now.contract
            && self.files.iter().all(|(k, v)| now.files.get(k) == Some(v))
    }
}
