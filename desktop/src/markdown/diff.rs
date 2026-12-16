#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffLineKind {
    Context,
    Added,
    Removed,
    Hunk,
    Meta,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub text: String,
}

/// The total includes the context lines on both sides, even for a short preview.
#[derive(Debug, Clone)]
pub struct InlineDiff {
    pub lines: Vec<DiffLine>,
    pub total: usize,
    pub added: usize,
    pub removed: usize,
}

impl InlineDiff {
    pub fn build(old_str: &str, new_str: &str, limit: usize) -> Self {
        let old_lines: Vec<&str> = old_str.lines().collect();
        let new_lines: Vec<&str> = new_str.lines().collect();

        let mut prefix = 0usize;
        while prefix < old_lines.len()
            && prefix < new_lines.len()
            && old_lines[prefix] == new_lines[prefix]
        {
            prefix += 1;
        }

        let mut suffix = 0usize;
        while suffix + prefix < old_lines.len()
            && suffix + prefix < new_lines.len()
            && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
        {
            suffix += 1;
        }

        let old_mid = &old_lines[prefix..old_lines.len() - suffix];
        let new_mid = &new_lines[prefix..new_lines.len() - suffix];
        let removed = old_mid.len();
        let added = new_mid.len();

        let before = &old_lines[prefix.saturating_sub(2)..prefix];
        let after = &old_lines[old_lines.len() - suffix..][..suffix.min(2)];
        let total = before.len() + removed + added + after.len();
        let mut lines = Vec::with_capacity(total.min(limit));
        for (source, kind, marker) in [
            (before, DiffLineKind::Context, "  "),
            (old_mid, DiffLineKind::Removed, "- "),
            (new_mid, DiffLineKind::Added, "+ "),
            (after, DiffLineKind::Context, "  "),
        ] {
            for line in source.iter().take(limit - lines.len()) {
                let mut text = format!("{marker}{line}");
                if text.contains('\t') {
                    text = text.replace('\t', "    ");
                }
                lines.push(DiffLine { kind, text });
            }
        }
        Self {
            lines,
            total,
            added,
            removed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_matches_full_prefix_including_context_and_full_counts() {
        for (old, new) in [
            ("a\nb\nc\nd\ne".to_owned(), "a\nb\nx\ny\nd\ne".to_owned()),
            ("same".into(), "same".into()),
            ("".into(), "new\n".repeat(99)),
            ("old\r\n".repeat(1000), "new\tline\n".repeat(1000)),
        ] {
            let full = InlineDiff::build(&old, &new, usize::MAX);
            assert_eq!(full.lines.len(), full.total);
            for limit in [0, 1, 3, 12] {
                let preview = InlineDiff::build(&old, &new, limit);
                assert_eq!(preview.lines, full.lines[..limit.min(full.total)]);
                assert_eq!(
                    (preview.total, preview.added, preview.removed),
                    (full.total, full.added, full.removed)
                );
            }
        }
    }
}
