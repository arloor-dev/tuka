//! Align sparse call/result positions. Message boundaries include non-tool
//! blocks. IDs and names need only support equality, so an adapter may intern
//! them locally and retain all actual text, signatures and media in the host.
use std::collections::{HashMap, HashSet};
use std::hash::Hash;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Call,
    Result { aborted: bool },
}

#[derive(Clone, Copy)]
pub struct Token<K> {
    pub message: usize,
    pub part: usize,
    pub width: usize,
    pub id: K,
    pub name: K,
    pub kind: Kind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Receipt {
    Missing,
    From(usize),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Edit {
    pub remove: bool,
    /// Before an orphan: restore a call, or label the result when signatures
    /// are mandatory. A later real result may displace an aborted placeholder.
    pub recover: bool,
    /// Add a receipt after this token's call batch, in declaration order.
    pub append: Option<Receipt>,
}

/// One edit per token, in the original order. An all-default plan allows
/// callers to reuse the input without copying or regrouping any messages.
pub fn align<K: Copy + Eq + Hash>(items: &[Token<K>], signed: bool) -> Vec<Edit> {
    let mut edits = vec![Edit::default(); items.len()];
    let mut latest: HashMap<K, usize> = HashMap::new();
    let mut calls = Vec::new();
    let mut results: Vec<Option<usize>> = vec![None; items.len()];
    let mut before = HashSet::new();
    for (index, item) in items.iter().enumerate() {
        match item.kind {
            Kind::Call => {
                if latest.get(&item.id).is_some_and(|&prev| {
                    items[prev].message == item.message && results[prev].is_none()
                }) {
                    edits[index].remove = true;
                    continue;
                }
                latest.insert(item.id, index);
                calls.push(index);
            }
            Kind::Result { aborted } => {
                let slot = *latest.entry(item.id).or_insert_with(|| {
                    before.insert(item.message);
                    edits[index].recover = true;
                    edits[index].remove = signed;
                    index
                });
                if let Some(old) = results[slot] {
                    if !matches!(items[old].kind, Kind::Result { aborted: true })
                        || aborted
                        || edits[old].remove
                    {
                        edits[index].remove = true;
                        continue;
                    }
                    edits[old].remove = true;
                }
                results[slot] = Some(index);
            }
        }
    }
    for batch in calls.chunk_by(|a, b| items[*a].message == items[*b].message) {
        let mut next = (items[batch[0]].message.saturating_add(1), 0);
        let ordered = batch.iter().all(|&call| {
            let Some(pos) = results[call] else {
                return false;
            };
            let result = &items[pos];
            if (result.message, result.part) != next
                || result.name != items[call].name
                || before.contains(&result.message)
            {
                return false;
            }
            next.1 += 1;
            if next.1 == result.width {
                next = (next.0.saturating_add(1), 0);
            }
            true
        });
        if !ordered {
            for &call in batch {
                edits[call].append = Some(match results[call] {
                    Some(pos) => {
                        edits[pos].remove = true;
                        Receipt::From(pos)
                    }
                    None => Receipt::Missing,
                });
            }
        }
    }
    edits
}
