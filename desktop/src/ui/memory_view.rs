use crate::api::client::ApiClient;
use crate::api::types::{
    MemoryConsolidationAction, MemoryConsolidationOverview, MemoryConsolidationRun,
    MemoryEntryView,
};
use crate::markdown::incremental::IncrementalMarkdownDoc;
use crate::ui::a11y::{a11y_heading, a11y_label, a11y_status, is_activation_key, named_id};
use crate::ui::image_cache::TukaImageCache;
use crate::ui::image_viewer::OnPreviewImage;
use crate::ui::markdown_view::render_markdown_doc;
use crate::ui::settings_view::SettingsInputs;
use crate::ui::sidebar_model::parse_rfc3339_unix_secs;
use crate::ui::spinner::Spinner;
use crate::ui::theme::typography;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Context, Entity, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Role, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled, Window, div, px, relative,
};
use gpui_base::Selectable as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState, Textarea, TextareaState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::switch::Switch;
use gpui_component::tooltip::Tooltip;
use gpui_component::{
    ActiveTheme, Disableable as _, Icon, Sizable as _, StyledExt, h_flex, v_flex,
};
use gpui_kit_assets::IconName;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

pub const MEMORY_MAX_FILES: usize = 200;
const NAME_MAX_BYTES: usize = 200;
const SUMMARY_MAX_BYTES: usize = 1024;
const SCOPE_MAX_BYTES: usize = 256;
const FILE_MAX_BYTES: usize = 32 * 1024;
const FILE_WARN_BYTES: usize = 24 * 1024;
const PATH_STEM_MAX_BYTES: usize = 120;

pub const MEMORY_CATEGORIES: &[(&str, &str, &str)] = &[
    ("preference", "偏好", "回答风格、语言、习惯等"),
    ("feedback", "反馈", "对助手表现的纠正或长期要求"),
    ("fact", "事实", "关于你的稳定背景信息"),
    ("project", "项目", "特定项目或场景，须填写具体范围"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryForm {
    pub name: String,
    pub summary: String,
    pub category: String,
    pub scope: String,
    pub body: String,
}

impl Default for MemoryForm {
    fn default() -> Self {
        Self {
            name: String::new(),
            summary: String::new(),
            category: "preference".into(),
            scope: "global".into(),
            body: String::new(),
        }
    }
}

impl MemoryForm {
    pub fn is_blank(&self) -> bool {
        self.name.trim().is_empty()
            && self.summary.trim().is_empty()
            && self.body.trim().is_empty()
            && (self.scope.trim().is_empty() || self.scope.trim() == "global")
    }

    pub fn normalized_eq(&self, other: &Self) -> bool {
        self.name.trim() == other.name.trim()
            && self.summary.trim() == other.summary.trim()
            && self.category.trim() == other.category.trim()
            && self.scope.trim() == other.scope.trim()
            && self.body.trim() == other.body.trim()
    }
}

#[derive(Debug, Clone)]
pub enum MemoryEditTarget {
    New {
        previous_path: Option<String>,
    },
    Existing {
        entry: Box<MemoryEntryView>,
        revision: String,
        saved: MemoryForm,
    },
}

pub enum MemoryDocState {
    Empty,
    Loading {
        entry: MemoryEntryView,
    },
    LoadError {
        entry: MemoryEntryView,
        message: String,
    },
    Viewing {
        entry: MemoryEntryView,
        revision: String,
        form: MemoryForm,
        doc: IncrementalMarkdownDoc,
    },
    Editing {
        target: MemoryEditTarget,
        previewing: bool,
        preview_doc: IncrementalMarkdownDoc,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryFormField {
    Name,
    Summary,
    Category,
    Scope,
    Body,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryValidationError {
    pub field: MemoryFormField,
    pub message: String,
}

impl std::fmt::Display for MemoryValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

pub struct MemoryWorkspaceState {
    pub doc: MemoryDocState,
    pub category_filter: String,
    pub category_draft: String,
    pub saving: bool,
    pub refreshing: bool,
    pub consolidating: bool,
    pub consolidation_rolling_back: bool,
    pub consolidation_overview: Option<MemoryConsolidationOverview>,
    pub consolidation_dismissed_run_id: Option<String>,
    pub consolidation_details_open: bool,
    pub consolidation_rollback_conflict: Option<String>,
    pub conflict_notice: Option<String>,
    pub list_scroll: ScrollHandle,
    pub preview_scroll: ScrollHandle,
    /// Cached edit metrics refreshed on InputEvent::Change / state transitions so render()
    /// never clones up to 32 KiB of body text or rebuilds YAML frontmatter every frame.
    pub edit_dirty: bool,
    pub edit_byte_len: usize,
    pub edit_scope_invalid: bool,
    /// Paths matched by backend full-text `/memories/search` for the current non-empty query.
    pub remote_search_query: String,
    pub remote_search_paths: HashSet<String>,
    pub remote_search_version: u64,
    /// Cached filtered/sorted indices into `TukaApp::memories` and per-category totals.
    pub visible_indices: Vec<usize>,
    pub category_counts: [usize; 4],
    cached_memories_version: u64,
    cached_filter: String,
    cached_query: String,
    cached_remote_search_version: u64,
    cache_initialized: bool,
}

impl Default for MemoryWorkspaceState {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryWorkspaceState {
    pub fn new() -> Self {
        Self {
            doc: MemoryDocState::Empty,
            category_filter: "all".into(),
            category_draft: "preference".into(),
            saving: false,
            refreshing: false,
            consolidating: false,
            consolidation_rolling_back: false,
            consolidation_overview: None,
            consolidation_dismissed_run_id: None,
            consolidation_details_open: false,
            consolidation_rollback_conflict: None,
            conflict_notice: None,
            list_scroll: ScrollHandle::new(),
            preview_scroll: ScrollHandle::new(),
            edit_dirty: false,
            edit_byte_len: 0,
            edit_scope_invalid: false,
            remote_search_query: String::new(),
            remote_search_paths: HashSet::new(),
            remote_search_version: 0,
            visible_indices: Vec::new(),
            category_counts: [0; 4],
            cached_memories_version: 0,
            cached_filter: String::new(),
            cached_query: String::new(),
            cached_remote_search_version: 0,
            cache_initialized: false,
        }
    }

    pub fn is_editing(&self) -> bool {
        matches!(self.doc, MemoryDocState::Editing { .. })
    }

    pub fn is_creating(&self) -> bool {
        matches!(
            self.doc,
            MemoryDocState::Editing {
                target: MemoryEditTarget::New { .. },
                ..
            }
        )
    }

    pub fn active_path(&self) -> Option<&str> {
        match &self.doc {
            MemoryDocState::Empty => None,
            MemoryDocState::Loading { entry }
            | MemoryDocState::LoadError { entry, .. }
            | MemoryDocState::Viewing { entry, .. } => Some(entry.path.as_str()),
            MemoryDocState::Editing {
                target: MemoryEditTarget::Existing { entry, .. },
                ..
            } => Some(entry.path.as_str()),
            MemoryDocState::Editing {
                target: MemoryEditTarget::New { .. },
                ..
            } => None,
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.edit_dirty
    }

    pub fn recompute_edit_metrics(&mut self, inputs: &SettingsInputs, cx: &App) {
        match &self.doc {
            MemoryDocState::Editing {
                target: MemoryEditTarget::New { .. },
                ..
            } => {
                let current = memory_form_from_inputs(inputs, &self.category_draft, cx);
                self.edit_dirty = !current.is_blank();
                self.edit_byte_len = estimate_memory_content_len(&current);
                self.edit_scope_invalid = self.category_draft == "project"
                    && (current.scope.is_empty() || current.scope == "global");
            }
            MemoryDocState::Editing {
                target: MemoryEditTarget::Existing { saved, .. },
                ..
            } => {
                let current = memory_form_from_inputs(inputs, &self.category_draft, cx);
                self.edit_dirty = !current.normalized_eq(saved);
                self.edit_byte_len = estimate_memory_content_len(&current);
                self.edit_scope_invalid = self.category_draft == "project"
                    && (current.scope.is_empty() || current.scope == "global");
            }
            _ => {
                self.edit_dirty = false;
                self.edit_byte_len = 0;
                self.edit_scope_invalid = false;
            }
        }
    }

    pub fn clear_remote_search(&mut self) {
        if !self.remote_search_query.is_empty() || !self.remote_search_paths.is_empty() {
            self.remote_search_query.clear();
            self.remote_search_paths.clear();
            self.remote_search_version = self.remote_search_version.wrapping_add(1);
        }
    }

    pub fn set_remote_search_results(&mut self, query: String, paths: HashSet<String>) {
        if self.remote_search_query != query || self.remote_search_paths != paths {
            self.remote_search_query = query;
            self.remote_search_paths = paths;
            self.remote_search_version = self.remote_search_version.wrapping_add(1);
        }
    }

    pub fn ensure_list_cache(
        &mut self,
        entries: &[MemoryEntryView],
        memories_version: u64,
        query: &str,
    ) {
        let trimmed_query = query.trim();
        let needs_counts = !self.cache_initialized || self.cached_memories_version != memories_version;
        let needs_visible = needs_counts
            || self.cached_filter != self.category_filter
            || self.cached_query != trimmed_query
            || self.cached_remote_search_version != self.remote_search_version;
        if !needs_visible {
            return;
        }
        if needs_counts {
            let mut counts = [0usize; 4];
            for entry in entries {
                if let Some(pos) = MEMORY_CATEGORIES
                    .iter()
                    .position(|(value, _, _)| *value == entry.category.as_str())
                {
                    counts[pos] += 1;
                }
            }
            self.category_counts = counts;
            self.cached_memories_version = memories_version;
        }
        let extra = if !trimmed_query.is_empty()
            && self.remote_search_query == trimmed_query
            && !self.remote_search_paths.is_empty()
        {
            Some(&self.remote_search_paths)
        } else {
            None
        };
        self.visible_indices =
            sort_and_filter_memory_indices(entries, &self.category_filter, trimmed_query, extra);
        self.cached_filter.clear();
        self.cached_filter.push_str(&self.category_filter);
        self.cached_query.clear();
        self.cached_query.push_str(trimmed_query);
        self.cached_remote_search_version = self.remote_search_version;
        self.cache_initialized = true;
    }

    pub fn reset(&mut self, inputs: &SettingsInputs, window: &mut Window, cx: &mut App) {
        self.doc = MemoryDocState::Empty;
        self.category_draft = "preference".into();
        self.conflict_notice = None;
        self.consolidating = false;
        self.consolidation_rolling_back = false;
        self.consolidation_overview = None;
        self.consolidation_dismissed_run_id = None;
        self.consolidation_details_open = false;
        self.consolidation_rollback_conflict = None;
        self.edit_dirty = false;
        self.edit_byte_len = 0;
        self.edit_scope_invalid = false;
        clear_memory_inputs(inputs, window, cx);
    }

    pub fn latest_visible_consolidation(&self) -> Option<&MemoryConsolidationRun> {
        let run = self.consolidation_overview.as_ref()?.runs.first()?;
        if self.consolidation_dismissed_run_id.as_deref() == Some(run.id.as_str()) {
            return None;
        }
        Some(run)
    }

    pub fn latest_rollback_run(&self) -> Option<&MemoryConsolidationRun> {
        self.consolidation_overview
            .as_ref()?
            .runs
            .iter()
            .find(|r| r.can_rollback)
    }

    pub fn sync_entry_metadata(&mut self, updated: &MemoryEntryView) {
        match &mut self.doc {
            MemoryDocState::Loading { entry }
            | MemoryDocState::LoadError { entry, .. }
            | MemoryDocState::Viewing { entry, .. }
                if entry.path == updated.path =>
            {
                *entry = updated.clone();
            }
            MemoryDocState::Editing {
                target: MemoryEditTarget::Existing { entry, .. },
                ..
            } if entry.path == updated.path => {
                **entry = updated.clone();
            }
            _ => {}
        }
    }
}

pub fn memory_category_label(category: &str) -> &str {
    MEMORY_CATEGORIES
        .iter()
        .find(|(value, _, _)| *value == category)
        .map(|(_, label, _)| *label)
        .unwrap_or(category)
}

fn memory_category_hint(category: &str) -> &'static str {
    MEMORY_CATEGORIES
        .iter()
        .find(|(value, _, _)| *value == category)
        .map(|(_, _, hint)| *hint)
        .unwrap_or("")
}

fn memory_category_accent(category: &str, cx: &App) -> Hsla {
    let theme = cx.theme();
    match category {
        "preference" => theme.primary,
        "feedback" => theme.warning,
        "fact" => theme.info,
        "project" => theme.success,
        _ => theme.muted_foreground,
    }
}

pub fn memory_body(content: &str) -> String {
    let normalized = content.replace("\r\n", "\n");
    let Some(rest) = normalized.strip_prefix("---\n") else {
        return normalized.trim().to_string();
    };
    if let Some(end) = rest.find("\n---\n") {
        return rest[end + 5..].trim().to_string();
    }
    if rest.ends_with("\n---") {
        return String::new();
    }
    String::new()
}

fn unquote_yaml_scalar(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        serde_json::from_str(trimmed).unwrap_or_else(|_| trimmed[1..trimmed.len() - 1].to_string())
    } else if trimmed.len() >= 2 && trimmed.starts_with('\'') && trimmed.ends_with('\'') {
        trimmed[1..trimmed.len() - 1].replace("''", "'")
    } else {
        trimmed.to_string()
    }
}

fn parse_memory_content_with_flags(content: &str) -> (MemoryForm, bool, bool) {
    let normalized = content.replace("\r\n", "\n");
    let mut form = MemoryForm {
        body: memory_body(&normalized),
        ..MemoryForm::default()
    };
    let Some(rest) = normalized.strip_prefix("---\n") else {
        return (form, false, false);
    };
    let front = if let Some(end) = rest.find("\n---\n") {
        &rest[..end]
    } else if let Some(stripped) = rest.strip_suffix("\n---") {
        stripped
    } else {
        return (form, false, false);
    };

    // Parse simple top-level scalar lines (including folded continuation lines from yaml.v3).
    let mut current_key: Option<&str> = None;
    let mut current_buf = String::new();
    let mut has_category = false;
    let mut has_scope = false;
    let flush = |key: &mut Option<&str>,
                 buf: &mut String,
                 form: &mut MemoryForm,
                 has_category: &mut bool,
                 has_scope: &mut bool| {
        if let Some(k) = key.take() {
            let value = unquote_yaml_scalar(buf);
            match k {
                "name" => form.name = value,
                "summary" => form.summary = value,
                "category" if !value.is_empty() => {
                    form.category = value;
                    *has_category = true;
                }
                "scope" => {
                    form.scope = value;
                    *has_scope = true;
                }
                _ => {}
            }
            buf.clear();
        }
    };

    for line in front.lines() {
        if line.starts_with(' ') || line.starts_with('\t') {
            if current_key.is_some() {
                if !current_buf.is_empty() {
                    current_buf.push(' ');
                }
                current_buf.push_str(line.trim());
            }
            continue;
        }
        flush(
            &mut current_key,
            &mut current_buf,
            &mut form,
            &mut has_category,
            &mut has_scope,
        );
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        if matches!(key, "name" | "summary" | "category" | "scope") {
            let v = value.trim();
            if matches!(v, ">" | ">-" | "|" | "|-") {
                current_key = Some(key);
                current_buf.clear();
            } else {
                current_key = Some(key);
                current_buf.push_str(v);
            }
        }
    }
    flush(
        &mut current_key,
        &mut current_buf,
        &mut form,
        &mut has_category,
        &mut has_scope,
    );
    (form, has_category, has_scope)
}

#[cfg(test)]
pub fn parse_memory_content(content: &str) -> MemoryForm {
    parse_memory_content_with_flags(content).0
}

/// Builds a `MemoryForm` prioritizing freshly read file frontmatter over list metadata,
/// falling back to `entry` only for fields omitted in the file itself.
pub fn memory_form_from_file(entry: Option<&MemoryEntryView>, content: &str) -> MemoryForm {
    let (mut form, has_category, has_scope) = parse_memory_content_with_flags(content);
    if let Some(entry) = entry {
        if form.name.trim().is_empty() && !entry.name.is_empty() {
            form.name = entry.name.clone();
        }
        if form.summary.trim().is_empty() && !entry.summary.is_empty() {
            form.summary = entry.summary.clone();
        }
        if !has_category && !entry.category.is_empty() {
            form.category = entry.category.clone();
        }
        if (!has_scope || form.scope.trim().is_empty()) && !entry.scope.is_empty() {
            form.scope = entry.scope.clone();
        }
    }
    form
}

fn yaml_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| format!("\"{value}\""))
}

pub fn build_memory_content(form: &MemoryForm) -> String {
    format!(
        "---\nname: {}\nsummary: {}\ncategory: {}\nscope: {}\n---\n\n{}\n",
        yaml_string(form.name.trim()),
        yaml_string(form.summary.trim()),
        form.category.trim(),
        yaml_string(form.scope.trim()),
        form.body.trim()
    )
}

/// Generates a cross-platform safe `notes/<slug>.md` path under the daemon's 200-byte limit.
pub fn memory_path_for_name(
    name: &str,
    taken: impl IntoIterator<Item = impl AsRef<str>>,
) -> String {
    let used: HashSet<String> = taken
        .into_iter()
        .map(|path| path.as_ref().to_string())
        .collect();

    let mut base = String::new();
    let mut last_hyphen = false;
    for ch in name.trim().chars() {
        let invalid = ch.is_ascii_control()
            || ch.is_whitespace()
            || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|');
        let next = if invalid { '-' } else { ch };
        if next == '-' {
            if base.is_empty() || last_hyphen {
                continue;
            }
            last_hyphen = true;
            base.push('-');
        } else if base.is_empty() && next == '.' {
            continue;
        } else {
            if base.len() + next.len_utf8() > PATH_STEM_MAX_BYTES {
                break;
            }
            last_hyphen = false;
            base.push(next);
        }
    }
    while base.ends_with('-') || base.ends_with('.') {
        base.pop();
    }
    if base.is_empty() {
        base = "note".into();
    }
    let mut candidate = format!("notes/{base}.md");
    let mut suffix = 2usize;
    while used.contains(&candidate) {
        candidate = format!("notes/{base}-{suffix}.md");
        suffix += 1;
    }
    candidate
}

fn estimate_memory_content_len(form: &MemoryForm) -> usize {
    // Exact byte count of `build_memory_content` without allocating the full body buffer.
    // "---\nname: " (10) + "\nsummary: " (10) + "\ncategory: " (11) + "\nscope: " (8) + "\n---\n\n" (6) + "\n" (1) = 46
    46 + yaml_string(form.name.trim()).len()
        + yaml_string(form.summary.trim()).len()
        + form.category.trim().len()
        + yaml_string(form.scope.trim()).len()
        + form.body.trim().len()
}

pub fn validate_memory_form(form: &MemoryForm) -> Result<(), MemoryValidationError> {
    let err = |field, message: &str| MemoryValidationError {
        field,
        message: message.into(),
    };
    if form.name.trim().is_empty() {
        return Err(err(MemoryFormField::Name, "请填写记忆名称"));
    }
    if form.summary.trim().is_empty() {
        return Err(err(
            MemoryFormField::Summary,
            "请填写一句话摘要（供 AI 优先检索）",
        ));
    }
    if form.scope.trim().is_empty() {
        return Err(err(
            MemoryFormField::Scope,
            "请填写生效范围（通用记忆填 global，项目类填项目名）",
        ));
    }
    if form.body.trim().is_empty() {
        return Err(err(MemoryFormField::Body, "请填写记忆正文内容"));
    }
    if form.name.trim().len() > NAME_MAX_BYTES {
        return Err(err(MemoryFormField::Name, "名称过长（最多 200 字节）"));
    }
    if form.summary.trim().len() > SUMMARY_MAX_BYTES {
        return Err(err(
            MemoryFormField::Summary,
            "摘要过长（最多 1024 字节）",
        ));
    }
    if form.scope.trim().len() > SCOPE_MAX_BYTES {
        return Err(err(MemoryFormField::Scope, "范围过长（最多 256 字节）"));
    }
    if !matches!(
        form.category.as_str(),
        "preference" | "feedback" | "fact" | "project"
    ) {
        return Err(err(MemoryFormField::Category, "请选择有效的记忆类别"));
    }
    if form.category == "project" && form.scope.trim() == "global" {
        return Err(err(
            MemoryFormField::Scope,
            "项目类记忆需要填写具体范围，不能使用 global",
        ));
    }
    if estimate_memory_content_len(form) > FILE_MAX_BYTES - 512 {
        return Err(err(
            MemoryFormField::Body,
            "内容过长，单条记忆最多约 32 KiB",
        ));
    }
    Ok(())
}

fn compare_memory_entries(a: &MemoryEntryView, b: &MemoryEntryView) -> std::cmp::Ordering {
    let a_secs = parse_rfc3339_unix_secs(&a.updated_at).map(|(s, _, _)| s);
    let b_secs = parse_rfc3339_unix_secs(&b.updated_at).map(|(s, _, _)| s);
    b_secs
        .cmp(&a_secs)
        .then_with(|| b.updated_at.cmp(&a.updated_at))
        .then_with(|| a.path.cmp(&b.path))
}

pub fn sort_and_filter_memory_indices(
    entries: &[MemoryEntryView],
    category_filter: &str,
    query: &str,
    extra_matched_paths: Option<&HashSet<String>>,
) -> Vec<usize> {
    let keyword = query.trim().to_lowercase();
    let mut visible: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| category_filter == "all" || entry.category == category_filter)
        .filter(|(_, entry)| {
            keyword.is_empty()
                || extra_matched_paths.is_some_and(|paths| paths.contains(&entry.path))
                || [
                    entry.name.as_str(),
                    entry.summary.as_str(),
                    entry.scope.as_str(),
                    entry.path.as_str(),
                ]
                .iter()
                .any(|field| field.to_lowercase().contains(&keyword))
        })
        .map(|(idx, _)| idx)
        .collect();
    visible.sort_by(|&ai, &bi| compare_memory_entries(&entries[ai], &entries[bi]));
    visible
}

#[cfg(test)]
pub fn sort_and_filter_memories<'a>(
    entries: &'a [MemoryEntryView],
    category_filter: &str,
    query: &str,
) -> Vec<&'a MemoryEntryView> {
    sort_and_filter_memory_indices(entries, category_filter, query, None)
        .into_iter()
        .map(|idx| &entries[idx])
        .collect()
}

pub fn pick_next_memory_after_delete(
    entries: &[MemoryEntryView],
    deleted_path: &str,
    category_filter: &str,
    query: &str,
    extra_matched_paths: Option<&HashSet<String>>,
) -> Option<String> {
    let visible: Vec<&MemoryEntryView> =
        sort_and_filter_memory_indices(entries, category_filter, query, extra_matched_paths)
            .into_iter()
            .map(|idx| &entries[idx])
            .collect();
    let pos = visible.iter().position(|entry| entry.path == deleted_path);
    match pos {
        Some(idx) => {
            if idx + 1 < visible.len() {
                Some(visible[idx + 1].path.clone())
            } else if idx > 0 {
                Some(visible[idx - 1].path.clone())
            } else {
                None
            }
        }
        None => visible.first().map(|entry| entry.path.clone()),
    }
}

pub fn memory_form_from_inputs(inputs: &SettingsInputs, category: &str, cx: &App) -> MemoryForm {
    MemoryForm {
        name: inputs.memory_name.read(cx).value().trim().to_string(),
        summary: inputs.memory_summary.read(cx).value().trim().to_string(),
        category: if category.trim().is_empty() {
            "preference".into()
        } else {
            category.trim().to_string()
        },
        scope: inputs.memory_scope.read(cx).value().trim().to_string(),
        body: inputs.memory_editor.read(cx).value().to_string(),
    }
}

fn set_input_if_changed(
    input: &Entity<InputState>,
    value: &str,
    window: &mut Window,
    cx: &mut App,
) {
    input.update(cx, |state, cx| {
        if state.value().as_ref() != value {
            state.set_value(value.to_string(), window, cx);
        }
    });
}

fn set_textarea_if_changed(
    input: &Entity<TextareaState>,
    value: &str,
    window: &mut Window,
    cx: &mut App,
) {
    input.update(cx, |state, cx| {
        if state.value().as_ref() != value {
            state.set_value(value.to_string(), window, cx);
        }
    });
}

pub fn hydrate_memory_inputs(
    inputs: &SettingsInputs,
    form: &MemoryForm,
    window: &mut Window,
    cx: &mut App,
) {
    set_input_if_changed(&inputs.memory_name, &form.name, window, cx);
    set_input_if_changed(&inputs.memory_summary, &form.summary, window, cx);
    set_input_if_changed(&inputs.memory_scope, &form.scope, window, cx);
    set_textarea_if_changed(&inputs.memory_editor, &form.body, window, cx);
}

pub fn clear_memory_inputs(inputs: &SettingsInputs, window: &mut Window, cx: &mut App) {
    set_input_if_changed(&inputs.memory_name, "", window, cx);
    set_input_if_changed(&inputs.memory_summary, "", window, cx);
    set_input_if_changed(&inputs.memory_scope, "global", window, cx);
    set_textarea_if_changed(&inputs.memory_editor, "", window, cx);
}

pub struct MemoryPanelProps<'a> {
    pub enabled: bool,
    pub auto_consolidate: bool,
    pub idle_dirty: bool,
    pub settings_saving: bool,
    pub entries: &'a [MemoryEntryView],
    pub visible_entries: &'a [&'a MemoryEntryView],
    pub search_query: &'a str,
    pub source_session_titles: &'a HashMap<String, String>,
    pub workspace: &'a MemoryWorkspaceState,
    pub inputs: &'a SettingsInputs,
    pub api: &'a ApiClient,
    pub workspace_root: &'a str,
    pub memory_dir: Option<&'a str>,
    pub open_dir_label: &'a str,
    pub image_cache: Entity<TukaImageCache>,
    pub on_preview_image: Option<OnPreviewImage>,
    pub format_relative_time: fn(&str) -> String,
}

type MemoryAction<T> = Rc<dyn Fn(&mut T, &mut Window, &mut Context<T>)>;
type MemoryCallback<T, V> = Rc<dyn Fn(&mut T, V, &mut Window, &mut Context<T>)>;

pub struct MemoryPanelCallbacks<T: 'static> {
    pub on_toggle_enabled: MemoryCallback<T, bool>,
    pub on_toggle_auto_consolidate: MemoryCallback<T, bool>,
    pub on_save_idle: MemoryAction<T>,
    pub on_trigger_consolidation: MemoryAction<T>,
    pub on_show_consolidation_history: MemoryAction<T>,
    pub on_toggle_consolidation_details: MemoryAction<T>,
    pub on_dismiss_consolidation_banner: MemoryAction<T>,
    pub on_rollback_consolidation: MemoryCallback<T, (String, bool)>,
    pub on_refresh: MemoryAction<T>,
    pub on_open_memory_dir: MemoryCallback<T, String>,
    pub on_select_entry: MemoryCallback<T, String>,
    pub on_step_selection: MemoryCallback<T, isize>,
    pub on_retry_load: MemoryCallback<T, String>,
    pub on_filter_category: MemoryCallback<T, String>,
    pub on_reset_filters: MemoryAction<T>,
    pub on_create: MemoryAction<T>,
    pub on_start_edit: MemoryAction<T>,
    pub on_cancel_edit: MemoryAction<T>,
    pub on_toggle_edit_preview: MemoryCallback<T, bool>,
    pub on_set_category: MemoryCallback<T, String>,
    pub on_save: MemoryAction<T>,
    pub on_reload_conflict: MemoryAction<T>,
    pub on_delete: MemoryAction<T>,
    pub on_copy_current_body: MemoryAction<T>,
    pub on_copy_current_path: MemoryAction<T>,
    pub on_open_source_session: MemoryCallback<T, String>,
}

pub fn render_memory_panel<T: 'static>(
    props: MemoryPanelProps<'_>,
    callbacks: MemoryPanelCallbacks<T>,
    cx: &mut Context<T>,
) -> AnyElement {
    let is_dark = cx.theme().mode.is_dark();
    let canvas_bg = crate::ui::theme::warm_canvas_bg(is_dark);
    let config_bar = render_memory_config_bar(&props, &callbacks, cx);
    let consolidation_banner = if props.enabled {
        render_memory_consolidation_banner(&props, &callbacks, cx)
    } else {
        None
    };

    let body: AnyElement = if !props.enabled {
        render_memory_disabled_state(&props, &callbacks, cx)
    } else {
        let list_pane = render_memory_sidebar(&props, &callbacks, cx);
        let detail_pane = render_memory_detail(&props, &callbacks, cx);
        h_flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .w_full()
            .child(list_pane)
            .child(
                v_flex()
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .min_h_0()
                    .bg(canvas_bg)
                    .child(detail_pane),
            )
            .into_any_element()
    };

    v_flex()
        .id("memory-workspace")
        .accessibility_id("tuka.settings.memory")
        .flex_1()
        .h_full()
        .min_h_0()
        .min_w_0()
        .w_full()
        .bg(canvas_bg)
        .child(config_bar)
        .when_some(consolidation_banner, |el, banner| el.child(banner))
        .child(body)
        .into_any_element()
}

fn render_memory_config_bar<T: 'static>(
    props: &MemoryPanelProps<'_>,
    callbacks: &MemoryPanelCallbacks<T>,
    cx: &mut Context<T>,
) -> AnyElement {
    let is_dark = cx.theme().mode.is_dark();
    let theme = cx.theme();
    let bg = theme.background;
    let border = theme.border.opacity(0.7);
    let muted = theme.muted_foreground;
    let quiet = crate::ui::theme::quiet_text(is_dark);

    let on_toggle = callbacks.on_toggle_enabled.clone();
    let on_toggle_auto = callbacks.on_toggle_auto_consolidate.clone();
    let on_save_idle = callbacks.on_save_idle.clone();
    let on_consolidate = callbacks.on_trigger_consolidation.clone();
    let on_show_history = callbacks.on_show_consolidation_history.clone();
    let on_refresh = callbacks.on_refresh.clone();

    let mut right_actions = h_flex().flex_shrink_0().items_center().gap_2().child(
        div()
            .text_size(typography::META)
            .text_color(quiet)
            .child("本机存储 · 飞书私聊共享"),
    );

    if props.enabled {
        let consolidating = props.workspace.consolidating;
        let can_consolidate = !consolidating
            && !props.workspace.consolidation_rolling_back
            && !props.workspace.saving
            && !props.workspace.is_editing()
            && props.entries.len() >= 2;
        let consolidate_tip = if consolidating {
            "正在后台整理长期记忆…"
        } else if props.workspace.is_editing() {
            "请先保存或取消当前编辑后再整理"
        } else if props.entries.len() < 2 {
            "至少需要 2 篇记忆笔记才可整理"
        } else {
            "全局聚类合并重叠记忆、修正冲突并归档一次性过程记录（支持一键撤销）"
        };
        let mut consolidate_btn = Button::new("memory-consolidate")
            .accessibility_id("tuka.settings.memory.consolidate")
            .accessibility_label("整理长期记忆")
            .tooltip(consolidate_tip)
            .secondary()
            .xsmall()
            .disabled(!can_consolidate)
            .on_click(cx.listener(move |this, _, window, cx| {
                on_consolidate(this, window, cx);
            }));
        if consolidating {
            consolidate_btn = consolidate_btn
                .child(Spinner::new().xsmall())
                .label("整理中");
        } else {
            consolidate_btn = consolidate_btn
                .icon(Icon::new(IconName::Sparkles).xsmall())
                .label("整理记忆");
        }
        right_actions = right_actions.child(consolidate_btn);

        if !consolidating
            && props.workspace.latest_visible_consolidation().is_none()
            && props.workspace.latest_rollback_run().is_some()
        {
            right_actions = right_actions.child(
                Button::new("memory-consolidation-history")
                    .accessibility_id("tuka.settings.memory.consolidation.history")
                    .tooltip("查看上次可撤销的记忆整理记录")
                    .ghost()
                    .xsmall()
                    .label("整理记录")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        on_show_history(this, window, cx);
                    })),
            );
        }

        let mut refresh_btn = Button::new("memory-refresh")
            .accessibility_id("tuka.settings.memory.refresh")
            .accessibility_label("刷新长期记忆列表")
            .tooltip("刷新列表")
            .ghost()
            .xsmall()
            .disabled(props.workspace.refreshing || props.workspace.saving)
            .on_click(cx.listener(move |this, _, window, cx| {
                on_refresh(this, window, cx);
            }));
        if props.workspace.refreshing {
            refresh_btn = refresh_btn.child(Spinner::new().xsmall()).label("刷新中");
        } else {
            refresh_btn = refresh_btn
                .icon(Icon::new(IconName::RefreshCw).xsmall())
                .label("刷新");
        }
        right_actions = right_actions.child(refresh_btn);
    }

    if let Some(dir) = props.memory_dir
        && !dir.trim().is_empty()
    {
        let on_open_dir = callbacks.on_open_memory_dir.clone();
        let dir_owned = dir.to_string();
        right_actions = right_actions.child(
            Button::new("memory-open-dir")
                .accessibility_id("tuka.settings.memory.open-dir")
                .secondary()
                .xsmall()
                .icon(Icon::new(IconName::FolderOpen).xsmall())
                .label(props.open_dir_label)
                .on_click(cx.listener(move |this, _, window, cx| {
                    on_open_dir(this, dir_owned.clone(), window, cx);
                })),
        );
    }

    h_flex()
        .id("memory-config-bar")
        .accessibility_id("tuka.settings.memory.config")
        .w_full()
        .flex_shrink_0()
        .items_center()
        .justify_between()
        .gap_3()
        .flex_wrap()
        .px_5()
        .py_2()
        .bg(bg)
        .border_b_1()
        .border_color(border)
        .child(
            h_flex()
                .items_center()
                .gap_3()
                .flex_wrap()
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Switch::new("memory-enabled-switch")
                                .accessibility_label("启用长期记忆与后台提炼")
                                .checked(props.enabled)
                                .disabled(props.settings_saving)
                                .on_click(cx.listener(move |this, checked: &bool, window, cx| {
                                    on_toggle(this, *checked, window, cx);
                                })),
                        )
                        .child(
                            a11y_label("memory-enabled-label", "启用长期记忆与后台提炼")
                                .text_xs()
                                .font_medium(),
                        ),
                )
                .child(div().w(px(1.)).h(px(14.)).bg(border))
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            a11y_label("memory-idle-label", "静默提炼等待")
                                .text_xs()
                                .text_color(muted),
                        )
                        .child(
                            div().w(px(64.)).child(
                                Input::new(&props.inputs.memory_idle_seconds)
                                    .accessibility_id("tuka.settings.memory.idle-seconds")
                                    .aria_label("静默提炼等待秒数，范围 15 到 3600 秒")
                                    .xsmall(),
                            ),
                        )
                        .child(div().text_xs().text_color(muted).child("秒"))
                        .child(
                            Button::new("memory-idle-save")
                                .accessibility_id("tuka.settings.memory.idle-seconds.save")
                                .accessibility_label("保存静默提炼等待秒数")
                                .xsmall()
                                .when(props.idle_dirty, |b| b.primary())
                                .when(!props.idle_dirty, |b| b.secondary())
                                .label("应用")
                                .disabled(props.settings_saving || !props.idle_dirty)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_save_idle(this, window, cx);
                                })),
                        ),
                )
                .when(props.enabled, |el| {
                    el.child(div().w(px(1.)).h(px(14.)).bg(border)).child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Switch::new("memory-auto-consolidate-switch")
                                    .accessibility_label("自动定期整理长期记忆")
                                    .checked(props.auto_consolidate)
                                    .disabled(props.settings_saving)
                                    .on_click(cx.listener(
                                        move |this, checked: &bool, window, cx| {
                                            on_toggle_auto(this, *checked, window, cx);
                                        },
                                    )),
                            )
                            .child(
                                a11y_label("memory-auto-consolidate-label", "自动定期整理")
                                    .text_xs()
                                    .text_color(muted),
                            ),
                    )
                }),
        )
        .child(right_actions)
        .into_any_element()
}

fn consolidation_action_badge(kind: &str) -> (&'static str, &'static str) {
    match kind {
        "merge" => ("合并", "merge"),
        "prune" => ("归档", "prune"),
        _ => ("精简", "refine"),
    }
}

fn format_consolidation_action_target(action: &MemoryConsolidationAction) -> String {
    match action.kind.as_str() {
        "merge" => {
            let sources = if !action.source_names.is_empty() {
                action.source_names.join("、")
            } else {
                action.source_paths.join("、")
            };
            let target = if !action.target_name.is_empty() {
                action.target_name.as_str()
            } else {
                action.target_path.as_str()
            };
            if sources.is_empty() {
                target.to_string()
            } else {
                format!("{sources} → {target}")
            }
        }
        "prune" => {
            if !action.source_names.is_empty() {
                action.source_names.join("、")
            } else {
                action.source_paths.join("、")
            }
        }
        _ => {
            if !action.target_name.is_empty() {
                action.target_name.clone()
            } else {
                action.target_path.clone()
            }
        }
    }
}

fn render_memory_consolidation_banner<T: 'static>(
    props: &MemoryPanelProps<'_>,
    callbacks: &MemoryPanelCallbacks<T>,
    cx: &mut Context<T>,
) -> Option<AnyElement> {
    let is_dark = cx.theme().mode.is_dark();
    let theme = cx.theme();
    let primary = theme.primary;
    let border = theme.border.opacity(0.65);
    let muted = theme.muted_foreground;
    let danger = theme.danger;

    if props.workspace.consolidating {
        let bg = primary.opacity(if is_dark { 0.14 } else { 0.06 });
        return Some(
            h_flex()
                .id("memory-consolidation-running")
                .accessibility_id("tuka.settings.memory.consolidation.running")
                .w_full()
                .flex_shrink_0()
                .items_center()
                .gap_2()
                .px_5()
                .py_2()
                .bg(bg)
                .border_b_1()
                .border_color(border)
                .child(Spinner::new().xsmall())
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.foreground)
                        .child("正在后台整理长期记忆（聚类合并重叠笔记、核对事实冲突、归档一次性过程）…"),
                )
                .into_any_element(),
        );
    }

    let run = props.workspace.latest_visible_consolidation()?;
    let rollback_target = if run.can_rollback {
        Some(run)
    } else {
        props.workspace.latest_rollback_run()
    };
    let detail_run = if !run.actions.is_empty() {
        Some(run)
    } else {
        rollback_target.filter(|rb| !rb.actions.is_empty())
    };
    let is_failed = run.status == "failed";
    let is_rolled_back = run.status == "rolled_back";
    let is_conflict = rollback_target.is_some_and(|rb| {
        props.workspace.consolidation_rollback_conflict.as_deref() == Some(rb.id.as_str())
    });
    let bg = if is_failed {
        danger.opacity(if is_dark { 0.14 } else { 0.07 })
    } else if is_rolled_back {
        theme.secondary.opacity(0.5)
    } else {
        primary.opacity(if is_dark { 0.12 } else { 0.05 })
    };

    let time_label = if !run.finished_at.is_empty() {
        (props.format_relative_time)(&run.finished_at)
    } else {
        String::new()
    };
    let trigger_label = if run.trigger == "auto" {
        "自动整理"
    } else {
        "记忆整理"
    };
    let headline = if is_rolled_back {
        format!("已撤销{trigger_label}：{}", run.summary)
    } else if is_failed {
        run.summary.clone()
    } else if time_label.is_empty() {
        format!("{trigger_label}：{}", run.summary)
    } else {
        format!("{trigger_label}（{time_label}）：{}", run.summary)
    };

    let on_toggle_details = callbacks.on_toggle_consolidation_details.clone();
    let on_dismiss = callbacks.on_dismiss_consolidation_banner.clone();
    let on_rollback = callbacks.on_rollback_consolidation.clone();

    let mut action_row = h_flex().flex_shrink_0().items_center().gap_1p5();
    if detail_run.is_some() {
        let expanded = props.workspace.consolidation_details_open;
        action_row = action_row.child(
            Button::new("memory-consolidation-details-toggle")
                .accessibility_id("tuka.settings.memory.consolidation.details")
                .ghost()
                .xsmall()
                .icon(
                    Icon::new(if expanded {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .xsmall(),
                )
                .label(if expanded { "收起明细" } else { "查看明细" })
                .on_click(cx.listener(move |this, _, window, cx| {
                    on_toggle_details(this, window, cx);
                })),
        );
    }
    if let Some(rb) = rollback_target {
        let rolling_back = props.workspace.consolidation_rolling_back;
        let force = is_conflict;
        let is_previous_run = rb.id != run.id;
        let run_id_for_btn = rb.id.clone();
        let mut rb_btn = Button::new("memory-consolidation-rollback")
            .accessibility_id("tuka.settings.memory.consolidation.rollback")
            .xsmall()
            .disabled(rolling_back || props.workspace.saving || props.workspace.is_editing())
            .on_click(cx.listener(move |this, _, window, cx| {
                on_rollback(this, (run_id_for_btn.clone(), force), window, cx);
            }));
        if force {
            rb_btn = rb_btn.danger();
        } else {
            rb_btn = rb_btn.secondary();
        }
        if rolling_back {
            rb_btn = rb_btn.child(Spinner::new().xsmall()).label("撤销中");
        } else if force {
            rb_btn = rb_btn.label("强制撤销");
        } else if is_previous_run {
            rb_btn = rb_btn.label("撤销上次整理");
        } else {
            rb_btn = rb_btn.label("撤销本次整理");
        }
        action_row = action_row.child(rb_btn);
    }
    action_row = action_row.child(
        Button::new("memory-consolidation-dismiss")
            .accessibility_id("tuka.settings.memory.consolidation.dismiss")
            .accessibility_label("关闭整理结果提示")
            .ghost()
            .xsmall()
            .icon(Icon::new(IconName::X).xsmall())
            .on_click(cx.listener(move |this, _, window, cx| {
                on_dismiss(this, window, cx);
            })),
    );

    let mut container = v_flex()
        .id("memory-consolidation-banner")
        .accessibility_id("tuka.settings.memory.consolidation.banner")
        .w_full()
        .flex_shrink_0()
        .bg(bg)
        .border_b_1()
        .border_color(border)
        .px_5()
        .py_2()
        .gap_2()
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    h_flex()
                        .min_w_0()
                        .flex_1()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(if is_failed {
                                IconName::CircleAlert
                            } else {
                                IconName::Sparkles
                            })
                            .xsmall()
                            .text_color(if is_failed { danger } else { primary }),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .text_xs()
                                .text_color(theme.foreground)
                                .truncate()
                                .child(headline),
                        ),
                )
                .child(action_row),
        );

    if props.workspace.consolidation_details_open
        && let Some(shown_run) = detail_run
    {
        let mut details = v_flex()
            .id("memory-consolidation-details")
            .w_full()
            .gap_1p5()
            .pt_1p5()
            .border_t_1()
            .border_color(border);
        if shown_run.id != run.id {
            details = details.child(
                div()
                    .text_size(typography::META)
                    .text_color(muted)
                    .child(format!("上次可撤销整理明细：{}", shown_run.summary)),
            );
        }
        for (idx, action) in shown_run.actions.iter().enumerate() {
            let (badge_label, _) = consolidation_action_badge(&action.kind);
            let target_text = format_consolidation_action_target(action);
            let detail_note = if !action.summary.is_empty() {
                action.summary.as_str()
            } else {
                action.reason.as_str()
            };
            let badge_bg = match action.kind.as_str() {
                "prune" => danger.opacity(if is_dark { 0.22 } else { 0.12 }),
                "merge" => primary.opacity(if is_dark { 0.22 } else { 0.12 }),
                _ => theme.secondary,
            };
            let badge_fg = match action.kind.as_str() {
                "prune" => danger,
                "merge" => primary,
                _ => muted,
            };
            details = details.child(
                h_flex()
                    .id(("memory-consolidation-action", idx))
                    .w_full()
                    .items_baseline()
                    .gap_2()
                    .child(
                        div()
                            .flex_shrink_0()
                            .px_1p5()
                            .py(px(1.))
                            .rounded_sm()
                            .bg(badge_bg)
                            .text_size(typography::META)
                            .font_medium()
                            .text_color(badge_fg)
                            .child(badge_label),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .font_medium()
                            .text_color(theme.foreground)
                            .child(target_text),
                    )
                    .when(!detail_note.is_empty(), |el| {
                        el.child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .text_xs()
                                .text_color(muted)
                                .truncate()
                                .child(format!("— {detail_note}")),
                        )
                    }),
            );
        }
        container = container.child(details);
    }

    Some(container.into_any_element())
}

fn render_memory_disabled_state<T: 'static>(
    props: &MemoryPanelProps<'_>,
    callbacks: &MemoryPanelCallbacks<T>,
    cx: &mut Context<T>,
) -> AnyElement {
    let is_dark = cx.theme().mode.is_dark();
    let theme = cx.theme();
    let canvas_bg = crate::ui::theme::warm_canvas_bg(is_dark);
    let card_bg = theme.background;
    let card_border = crate::ui::theme::subtle_card_border(is_dark);
    let primary = theme.primary;
    let muted = theme.muted_foreground;
    let on_toggle = callbacks.on_toggle_enabled.clone();

    v_flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .items_center()
        .justify_center()
        .p_8()
        .bg(canvas_bg)
        .child(
            v_flex()
                .id("memory-disabled-card")
                .w_full()
                .max_w(px(460.))
                .items_center()
                .gap_4()
                .p_7()
                .rounded_xl()
                .bg(card_bg)
                .border_1()
                .border_color(card_border)
                .shadow_xs()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(px(44.))
                        .h(px(44.))
                        .rounded_full()
                        .bg(primary.opacity(if is_dark { 0.18 } else { 0.10 }))
                        .child(Icon::new(IconName::Brain).text_color(primary)),
                )
                .child(
                    v_flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            a11y_heading("memory-disabled-title", 2, "长期记忆未启用")
                                .text_size(typography::PAGE_TITLE)
                                .font_semibold(),
                        )
                        .child(
                            a11y_status(
                                "memory-disabled-desc",
                                "开启后，Tuka 会将偏好、事实与项目背景保存为本地 Markdown 笔记，并在桌面端与已绑定飞书私聊之间共享。",
                                "开启后，Tuka 会将偏好、事实与项目背景保存为本地 Markdown 笔记，并在桌面端与已绑定飞书私聊之间共享。",
                            )
                            .text_size(typography::CARD_BODY)
                            .text_color(muted)
                            .text_center(),
                        ),
                )
                .child(
                    Button::new("memory-enable-cta")
                        .accessibility_id("tuka.settings.memory.enable")
                        .accessibility_label("启用长期记忆与后台提炼")
                        .primary()
                        .icon(Icon::new(IconName::Sparkles).small())
                        .label(if props.settings_saving {
                            "开启中…"
                        } else {
                            "开启长期记忆"
                        })
                        .disabled(props.settings_saving)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_toggle(this, true, window, cx);
                        })),
                ),
        )
        .into_any_element()
}

fn render_memory_sidebar<T: 'static>(
    props: &MemoryPanelProps<'_>,
    callbacks: &MemoryPanelCallbacks<T>,
    cx: &mut Context<T>,
) -> gpui::Stateful<gpui::Div> {
    let is_dark = cx.theme().mode.is_dark();
    let theme = cx.theme();
    let background = theme.background;
    let border = theme.border.opacity(0.75);
    let muted = theme.muted_foreground;
    let quiet = crate::ui::theme::quiet_text(is_dark);
    let warning = theme.warning;
    let on_create = callbacks.on_create.clone();
    let visible = props.visible_entries;
    let query = props.search_query;

    let count = props.entries.len();
    let at_limit = count >= MEMORY_MAX_FILES;
    let near_limit = count >= 180;
    let count_color = if near_limit { warning } else { quiet };
    let filtered = props.workspace.category_filter != "all" || !query.is_empty();
    let count_text = if filtered {
        format!("匹配 {}/{count}", visible.len())
    } else {
        format!("{count}/{MEMORY_MAX_FILES}")
    };

    let mut header = v_flex()
        .flex_shrink_0()
        .gap_2()
        .px_3()
        .pt_3()
        .pb_2p5()
        .border_b_1()
        .border_color(border.opacity(0.6))
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .min_w_0()
                        .child(
                            a11y_heading("memory-list-title", 2, "记忆笔记")
                                .text_size(typography::CARD_TITLE)
                                .font_semibold(),
                        )
                        .child(
                            div()
                                .px_1p5()
                                .py_px()
                                .rounded_full()
                                .bg(crate::ui::theme::subtle_pill_bg(is_dark))
                                .text_size(typography::META)
                                .text_color(count_color)
                                .child(count_text),
                        ),
                )
                .child(
                    Button::new("memory-create")
                        .accessibility_id("tuka.settings.memory.create")
                        .accessibility_label("新建记忆")
                        .tooltip(if at_limit {
                            "已达 200 条记忆上限，请先删除或合并旧记忆"
                        } else {
                            "新建一条记忆"
                        })
                        .primary()
                        .xsmall()
                        .icon(Icon::new(IconName::Plus).xsmall())
                        .label("新建")
                        .disabled(props.workspace.saving || at_limit)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_create(this, window, cx);
                        })),
                ),
        );

    if !props.entries.is_empty() {
        let mut chips = h_flex().w_full().gap_1().flex_wrap();
        chips = chips.child(render_filter_chip(
            "all",
            "全部".into(),
            props.workspace.category_filter == "all",
            callbacks,
            cx,
        ));
        for (idx, (value, label, _)) in MEMORY_CATEGORIES.iter().enumerate() {
            let cat_count = props.workspace.category_counts[idx];
            let active = props.workspace.category_filter == *value;
            let text = if cat_count > 0 {
                format!("{label} {cat_count}")
            } else {
                (*label).to_string()
            };
            chips = chips.child(render_filter_chip(value, text, active, callbacks, cx));
        }

        header = header
            .child(
                Input::new(&props.inputs.memory_search)
                    .role(Role::SearchInput)
                    .accessibility_id("tuka.settings.memory.search")
                    .aria_label("搜索记忆名称、摘要、范围或正文")
                    .small()
                    .prefix(Icon::new(IconName::Search).xsmall().text_color(muted))
                    .cleanable(true),
            )
            .child(chips);
    }

    let mut list = v_flex()
        .id("memory-files-list")
        .accessibility_id("tuka.settings.memory.list")
        .role(Role::List)
        .aria_label("记忆列表")
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .gap_1()
        .p_2();

    if props.workspace.is_creating() {
        let draft_title = props.inputs.memory_name.read(cx).value();
        let draft_title = if draft_title.trim().is_empty() {
            "未命名记忆".to_string()
        } else {
            draft_title.trim().to_string()
        };
        list = list.child(render_creating_draft_row(
            draft_title,
            &props.workspace.category_draft,
            cx,
        ));
    }

    if props.entries.is_empty() && !props.workspace.is_creating() {
        let on_create_empty = callbacks.on_create.clone();
        list = list.child(
            v_flex()
                .id("memory-files-empty")
                .gap_2p5()
                .px_3()
                .py_6()
                .items_center()
                .child(
                    a11y_status(
                        "memory-files-empty-title",
                        "还没有长期记忆",
                        "还没有长期记忆",
                    )
                    .text_sm()
                    .font_semibold(),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .text_center()
                        .child("在对话里说「记住……」，或手动添加一条长期偏好。"),
                )
                .child(
                    Button::new("memory-create-empty")
                        .accessibility_id("tuka.settings.memory.create-empty")
                        .secondary()
                        .small()
                        .icon(Icon::new(IconName::Plus).xsmall())
                        .label("添加第一条记忆")
                        .disabled(props.workspace.saving || at_limit)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_create_empty(this, window, cx);
                        })),
                ),
        );
    } else if visible.is_empty() && !props.workspace.is_creating() {
        let on_reset = callbacks.on_reset_filters.clone();
        list = list.child(
            v_flex()
                .id("memory-files-filtered-empty")
                .gap_2()
                .p_4()
                .items_center()
                .child(
                    a11y_status(
                        "memory-files-filtered-empty-title",
                        "没有匹配的记忆",
                        "没有匹配的记忆",
                    )
                    .text_sm()
                    .text_color(muted),
                )
                .when(!query.is_empty(), |col| {
                    col.child(
                        div()
                            .text_xs()
                            .text_color(quiet)
                            .text_center()
                            .child("试试缩短关键词或重置当前筛选条件"),
                    )
                })
                .child(
                    Button::new("memory-reset-filters-sidebar")
                        .accessibility_id("tuka.settings.memory.reset-filters")
                        .secondary()
                        .xsmall()
                        .label("重置筛选")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_reset(this, window, cx);
                        })),
                ),
        );
    } else {
        let active_path = props.workspace.active_path();
        let entry_count = visible.len();
        for (idx, entry) in visible.iter().copied().enumerate() {
            let active = active_path == Some(entry.path.as_str());
            let rel_time = (props.format_relative_time)(&entry.updated_at);
            list = list.child(render_memory_row(
                idx,
                entry_count,
                entry,
                rel_time,
                active,
                callbacks,
                cx,
            ));
        }
    }

    v_flex()
        .id("memory-list-pane")
        .w(px(296.))
        .flex_shrink_0()
        .h_full()
        .min_h_0()
        .border_r_1()
        .border_color(border)
        .bg(background)
        .child(header)
        .child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(
                    div()
                        .id("memory-files-scroll")
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(&props.workspace.list_scroll)
                        .child(list),
                )
                .vertical_scrollbar(&props.workspace.list_scroll),
        )
}

fn render_filter_chip<T: 'static>(
    value: &str,
    label: String,
    selected: bool,
    callbacks: &MemoryPanelCallbacks<T>,
    cx: &mut Context<T>,
) -> AnyElement {
    let on_filter = callbacks.on_filter_category.clone();
    let next_value = if selected && value != "all" {
        "all".to_string()
    } else {
        value.to_string()
    };
    Button::new(named_id(format!("mem-filter:{value}")))
        .accessibility_id(format!("tuka.settings.memory.filter.{value}"))
        .accessibility_label(label.clone())
        .xsmall()
        .label(label)
        .when(selected, |btn| btn.secondary().selected(true))
        .when(!selected, |btn| btn.ghost())
        .on_click(cx.listener(move |this, _, window, cx| {
            on_filter(this, next_value.clone(), window, cx);
        }))
        .into_any_element()
}

fn render_creating_draft_row<T: 'static>(
    title: String,
    category: &str,
    cx: &Context<T>,
) -> AnyElement {
    let is_dark = cx.theme().mode.is_dark();
    let primary = cx.theme().primary;
    let popover = cx.theme().popover;
    let warning = cx.theme().warning;
    let category_label = memory_category_label(category);
    let cat_accent = memory_category_accent(category, cx);

    v_flex()
        .id("memory-creating-draft-row")
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .gap_1()
        .px_2p5()
        .py_2()
        .rounded(px(10.))
        .border_1()
        .border_color(primary.opacity(0.45))
        .bg(popover)
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_1p5()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(typography::SIDEBAR_ITEM)
                        .font_semibold()
                        .truncate()
                        .child(title),
                )
                .child(render_meta_chip("新建中", warning, is_dark)),
        )
        .child(
            h_flex()
                .gap_1()
                .items_center()
                .child(render_meta_chip(category_label, cat_accent, is_dark)),
        )
        .into_any_element()
}

fn render_memory_row<T: 'static>(
    idx: usize,
    entry_count: usize,
    entry: &MemoryEntryView,
    rel_time: String,
    active: bool,
    callbacks: &MemoryPanelCallbacks<T>,
    cx: &mut Context<T>,
) -> AnyElement {
    let is_dark = cx.theme().mode.is_dark();
    let card_border = crate::ui::theme::subtle_card_border(is_dark);
    let quiet = crate::ui::theme::quiet_text(is_dark);
    let transparent = cx.theme().transparent;
    let popover = cx.theme().popover;
    let secondary = cx.theme().secondary;
    let foreground = cx.theme().foreground;
    let muted = cx.theme().muted_foreground;
    let ring = cx.theme().ring;

    let on_select_click = callbacks.on_select_entry.clone();
    let on_select_key = callbacks.on_select_entry.clone();
    let on_step_key = callbacks.on_step_selection.clone();
    let path = entry.path.clone();
    let path_key = path.clone();

    let title = if entry.name.is_empty() {
        entry.path.clone()
    } else {
        entry.name.clone()
    };
    let category_label = memory_category_label(&entry.category);
    let cat_accent = memory_category_accent(&entry.category, cx);
    let summary = entry.summary.clone();
    let show_scope = entry.scope != "global" && !entry.scope.is_empty();

    let mut row = v_flex()
        .id(named_id(format!("mem-item:{}", entry.path)))
        .accessibility_id(format!("tuka.settings.memory.entry.{idx}"))
        .role(Role::ListItem)
        .aria_label(title.clone())
        .aria_selected(active)
        .aria_position_in_set(idx + 1)
        .aria_size_of_set(entry_count)
        .focusable()
        .tab_stop(true)
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .gap_1()
        .px_2p5()
        .py_2()
        .rounded(px(10.))
        .border_1()
        .border_color(if active { card_border } else { transparent })
        .focus_visible(move |s| s.border_color(ring))
        .bg(if active { popover } else { transparent })
        .hover(move |s| {
            if active {
                s.bg(popover)
            } else {
                s.bg(secondary.opacity(0.65))
            }
        })
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, window, cx| {
            on_select_click(this, path.clone(), window, cx);
        }))
        .on_key_down(cx.listener(move |this, event, window, cx| {
            if is_activation_key(event) {
                cx.stop_propagation();
                on_select_key(this, path_key.clone(), window, cx);
            } else if !event.keystroke.modifiers.modified()
                && matches!(event.keystroke.key.as_str(), "up" | "down")
            {
                cx.stop_propagation();
                let delta = if event.keystroke.key.as_str() == "down" {
                    1
                } else {
                    -1
                };
                on_step_key(this, delta, window, cx);
            }
        }))
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap_1p5()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(typography::SIDEBAR_ITEM)
                        .font_weight(if active {
                            gpui::FontWeight::SEMIBOLD
                        } else {
                            gpui::FontWeight::MEDIUM
                        })
                        .text_color(foreground)
                        .truncate()
                        .child(title),
                )
                .when(!rel_time.is_empty(), |row| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .text_size(typography::META)
                            .text_color(quiet)
                            .child(rel_time),
                    )
                }),
        );

    if !summary.is_empty() {
        row = row.child(
            div()
                .w_full()
                .min_w_0()
                .pr_1()
                .text_size(typography::META)
                .text_color(muted)
                .truncate()
                .child(summary),
        );
    }

    row = row.child(
        h_flex()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .items_center()
            .gap_1()
            .child(render_meta_chip(category_label, cat_accent, is_dark))
            .when(show_scope, |row| {
                row.child(render_meta_chip_capped(
                    &entry.scope,
                    muted,
                    is_dark,
                    Some(px(160.)),
                ))
            }),
    );

    row.into_any_element()
}

fn render_meta_chip(text: impl Into<SharedString>, accent: Hsla, is_dark: bool) -> AnyElement {
    render_meta_chip_capped(text, accent, is_dark, None)
}

fn render_meta_chip_capped(
    text: impl Into<SharedString>,
    accent: Hsla,
    is_dark: bool,
    max_width: Option<Pixels>,
) -> AnyElement {
    let mut chip = div()
        .px_1p5()
        .py_px()
        .rounded_full()
        .bg(accent.opacity(if is_dark { 0.18 } else { 0.10 }))
        .text_size(typography::META)
        .font_medium()
        .text_color(accent);
    if let Some(max_w) = max_width {
        chip = chip.min_w_0().max_w(max_w).truncate();
    } else {
        chip = chip.flex_shrink_0();
    }
    chip.child(text.into()).into_any_element()
}

fn render_memory_detail<T: 'static>(
    props: &MemoryPanelProps<'_>,
    callbacks: &MemoryPanelCallbacks<T>,
    cx: &mut Context<T>,
) -> AnyElement {
    if !props.entries.is_empty()
        && props.visible_entries.is_empty()
        && !props.workspace.is_editing()
    {
        return render_filtered_empty_detail(callbacks, cx);
    }
    match &props.workspace.doc {
        MemoryDocState::Empty => render_empty_detail(props, callbacks, cx),
        MemoryDocState::Loading { entry } => render_loading_detail(entry, props, cx),
        MemoryDocState::LoadError { entry, message } => {
            render_error_detail(entry, message, props, callbacks, cx)
        }
        MemoryDocState::Viewing {
            entry,
            revision,
            form,
            doc,
        } => render_viewing_detail(entry, revision, form, doc, props, callbacks, cx),
        MemoryDocState::Editing {
            target,
            previewing,
            preview_doc,
        } => render_editing_detail(target, *previewing, preview_doc, props, callbacks, cx),
    }
}

fn render_filtered_empty_detail<T: 'static>(
    callbacks: &MemoryPanelCallbacks<T>,
    cx: &mut Context<T>,
) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let on_reset = callbacks.on_reset_filters.clone();
    v_flex()
        .id("memory-detail-filtered-empty")
        .flex_1()
        .h_full()
        .items_center()
        .justify_center()
        .gap_2p5()
        .p_8()
        .child(Icon::new(IconName::Search).text_color(muted.opacity(0.75)))
        .child(
            a11y_status(
                "memory-detail-filtered-empty-title",
                "当前筛选没有匹配的记忆",
                "当前筛选没有匹配的记忆",
            )
            .text_sm()
            .font_medium(),
        )
        .child(
            div()
                .text_xs()
                .text_color(muted)
                .child("可清空搜索关键词或切回「全部」分类继续查看。"),
        )
        .child(
            div().pt_1().child(
                Button::new("memory-detail-reset-filters")
                    .secondary()
                    .small()
                    .label("重置筛选")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        on_reset(this, window, cx);
                    })),
            ),
        )
        .into_any_element()
}

fn render_empty_detail<T: 'static>(
    props: &MemoryPanelProps<'_>,
    callbacks: &MemoryPanelCallbacks<T>,
    cx: &mut Context<T>,
) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let on_create = callbacks.on_create.clone();
    v_flex()
        .id("memory-detail-empty")
        .flex_1()
        .h_full()
        .items_center()
        .justify_center()
        .gap_2p5()
        .p_8()
        .child(Icon::new(IconName::BookOpen).text_color(muted.opacity(0.75)))
        .child(
            a11y_status(
                "memory-detail-empty-title",
                if props.entries.is_empty() {
                    "还没有长期记忆"
                } else {
                    "选择左侧记忆查看详情"
                },
                if props.entries.is_empty() {
                    "还没有长期记忆"
                } else {
                    "选择左侧记忆查看详情"
                },
            )
            .text_sm()
            .font_medium(),
        )
        .child(
            div()
                .text_xs()
                .text_color(muted)
                .child("支持 Markdown 正文预览、结构化编辑，修改从下一轮对话生效。"),
        )
        .when(props.entries.is_empty(), |col| {
            col.child(
                div().pt_1().child(
                    Button::new("memory-detail-create-cta")
                        .primary()
                        .small()
                        .icon(Icon::new(IconName::Plus).xsmall())
                        .label("新建一条记忆")
                        .disabled(props.workspace.saving)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_create(this, window, cx);
                        })),
                ),
            )
        })
        .into_any_element()
}

fn render_loading_detail<T: 'static>(
    entry: &MemoryEntryView,
    props: &MemoryPanelProps<'_>,
    cx: &mut Context<T>,
) -> AnyElement {
    let is_dark = cx.theme().mode.is_dark();
    let border = cx.theme().border.opacity(0.7);
    let muted = cx.theme().muted_foreground;
    let quiet = crate::ui::theme::quiet_text(is_dark);
    let cat_label = memory_category_label(&entry.category);
    let cat_accent = memory_category_accent(&entry.category, cx);
    let rel_time = (props.format_relative_time)(&entry.updated_at);
    let scope_label = if entry.scope.is_empty() || entry.scope == "global" {
        "全局"
    } else {
        entry.scope.as_str()
    };

    v_flex()
        .id("memory-detail")
        .flex_1()
        .h_full()
        .min_h_0()
        .min_w_0()
        .child(
            h_flex()
                .h(px(46.))
                .flex_shrink_0()
                .items_center()
                .justify_between()
                .px_6()
                .border_b_1()
                .border_color(border)
                .child(
                    h_flex()
                        .min_w_0()
                        .overflow_hidden()
                        .items_center()
                        .gap_1p5()
                        .child(render_meta_chip(cat_label, cat_accent, is_dark))
                        .child(render_meta_chip_capped(
                            scope_label,
                            muted,
                            is_dark,
                            Some(px(180.)),
                        ))
                        .when(!rel_time.is_empty(), |row| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(typography::META)
                                    .text_color(quiet)
                                    .child(format!("更新于 {rel_time}")),
                            )
                        }),
                ),
        )
        .child(
            v_flex()
                .flex_1()
                .w_full()
                .max_w(px(760.))
                .mx_auto()
                .px_8()
                .py_6()
                .gap_4()
                .child(
                    a11y_heading(
                        "memory-detail-title",
                        2,
                        if entry.name.is_empty() {
                            entry.path.clone()
                        } else {
                            entry.name.clone()
                        },
                    )
                    .text_size(typography::PAGE_TITLE)
                    .font_semibold(),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .pt_4()
                        .child(Spinner::new().small())
                        .child(div().text_sm().text_color(muted).child("正在读取正文…")),
                ),
        )
        .into_any_element()
}

fn render_error_detail<T: 'static>(
    entry: &MemoryEntryView,
    message: &str,
    props: &MemoryPanelProps<'_>,
    callbacks: &MemoryPanelCallbacks<T>,
    cx: &mut Context<T>,
) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let danger = cx.theme().danger;
    let on_retry = callbacks.on_retry_load.clone();
    let path = entry.path.clone();

    v_flex()
        .id("memory-detail-error")
        .flex_1()
        .h_full()
        .items_center()
        .justify_center()
        .gap_3()
        .p_8()
        .child(Icon::new(IconName::CircleAlert).text_color(danger))
        .child(
            a11y_status(
                "memory-detail-error-title",
                "读取记忆失败",
                format!(
                    "无法读取「{}」",
                    if entry.name.is_empty() {
                        &entry.path
                    } else {
                        &entry.name
                    }
                ),
            )
            .text_sm()
            .font_semibold(),
        )
        .child(
            div()
                .max_w(px(420.))
                .text_xs()
                .text_color(muted)
                .text_center()
                .child(message.to_string()),
        )
        .child(
            Button::new("memory-retry-load")
                .accessibility_id("tuka.settings.memory.retry")
                .secondary()
                .small()
                .icon(Icon::new(IconName::RefreshCw).xsmall())
                .label("重新加载")
                .disabled(props.workspace.saving)
                .on_click(cx.listener(move |this, _, window, cx| {
                    on_retry(this, path.clone(), window, cx);
                })),
        )
        .into_any_element()
}

fn render_viewing_detail<T: 'static>(
    entry: &MemoryEntryView,
    revision: &str,
    form: &MemoryForm,
    doc: &IncrementalMarkdownDoc,
    props: &MemoryPanelProps<'_>,
    callbacks: &MemoryPanelCallbacks<T>,
    cx: &mut Context<T>,
) -> AnyElement {
    let is_dark = cx.theme().mode.is_dark();
    let theme = cx.theme();
    let border = theme.border.opacity(0.7);
    let muted = theme.muted_foreground;
    let quiet = crate::ui::theme::quiet_text(is_dark);
    let callout_bg = crate::ui::theme::composer_shell_bg(is_dark);
    let callout_border = crate::ui::theme::subtle_card_border(is_dark);
    let primary = theme.primary;

    let cat_label = memory_category_label(&form.category);
    let cat_accent = memory_category_accent(&form.category, cx);
    let rel_time = (props.format_relative_time)(&entry.updated_at);
    let scope_label = if form.scope.is_empty() || form.scope == "global" {
        "全局"
    } else {
        form.scope.as_str()
    };

    let on_start_edit = callbacks.on_start_edit.clone();
    let app_weak = cx.entity().downgrade();
    let copy_body_cb = callbacks.on_copy_current_body.clone();
    let copy_path_cb = callbacks.on_copy_current_path.clone();
    let delete_cb = callbacks.on_delete.clone();

    let top_bar = h_flex()
        .h(px(46.))
        .flex_shrink_0()
        .items_center()
        .justify_between()
        .gap_3()
        .px_6()
        .border_b_1()
        .border_color(border)
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .items_center()
                .gap_1p5()
                .child(render_meta_chip(cat_label, cat_accent, is_dark))
                .child(render_meta_chip_capped(
                    scope_label,
                    muted,
                    is_dark,
                    Some(px(180.)),
                ))
                .when(!rel_time.is_empty(), |row| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .text_size(typography::META)
                            .text_color(quiet)
                            .child(format!("· 更新于 {rel_time}")),
                    )
                })
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(typography::META)
                        .text_color(quiet.opacity(0.8))
                        .child(format!("· {}", entry.path)),
                ),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap_1p5()
                .child(
                    Button::new("memory-mode-edit")
                        .accessibility_id("tuka.settings.memory.mode.edit")
                        .accessibility_label("编辑当前记忆")
                        .secondary()
                        .small()
                        .icon(Icon::new(IconName::Pencil).xsmall())
                        .label("编辑")
                        .disabled(props.workspace.saving)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_start_edit(this, window, cx);
                        })),
                )
                .child(
                    Button::new("memory-detail-more")
                        .accessibility_id("tuka.settings.memory.more")
                        .accessibility_label("更多记忆操作")
                        .tooltip("更多操作")
                        .ghost()
                        .small()
                        .icon(Icon::new(IconName::Ellipsis).small())
                        .disabled(props.workspace.saving)
                        .dropdown_menu(move |menu, _, _| {
                            let app_body = app_weak.clone();
                            let app_path = app_weak.clone();
                            let app_del = app_weak.clone();
                            let cb_body = copy_body_cb.clone();
                            let cb_path = copy_path_cb.clone();
                            let cb_del = delete_cb.clone();
                            menu.item(PopupMenuItem::new("复制正文").icon(IconName::Copy).on_click(
                                move |_, window, cx| {
                                    let _ = app_body.update(cx, |this, cx| {
                                        cb_body(this, window, cx);
                                    });
                                },
                            ))
                            .item(PopupMenuItem::new("复制文件路径").icon(IconName::File).on_click(
                                move |_, window, cx| {
                                    let _ = app_path.update(cx, |this, cx| {
                                        cb_path(this, window, cx);
                                    });
                                },
                            ))
                            .separator()
                            .item(PopupMenuItem::new("删除记忆").icon(IconName::Trash).on_click(
                                move |_, window, cx| {
                                    let _ = app_del.update(cx, |this, cx| {
                                        cb_del(this, window, cx);
                                    });
                                },
                            ))
                        }),
                ),
        );

    let title = if form.name.trim().is_empty() {
        entry.path.clone()
    } else {
        form.name.clone()
    };

    let rev_key = if revision.is_empty() {
        entry.revision.as_str()
    } else {
        revision
    };
    let markdown_key = format!("memory-preview:{}:{rev_key}", entry.path);
    let mut article = v_flex()
        .w_full()
        .max_w(px(760.))
        .mx_auto()
        .px_8()
        .py_6()
        .gap_4()
        .child(
            a11y_heading("memory-detail-title", 2, title)
                .text_size(px(22.))
                .font_semibold(),
        );

    if !form.summary.trim().is_empty() {
        article = article.child(
            v_flex()
                .w_full()
                .gap_1()
                .px_3p5()
                .py_2p5()
                .rounded_lg()
                .bg(callout_bg)
                .border_1()
                .border_color(callout_border)
                .child(
                    div()
                        .text_size(typography::META)
                        .font_medium()
                        .text_color(quiet)
                        .child("摘要（AI 优先检索）"),
                )
                .child(
                    div()
                        .text_size(typography::CARD_BODY)
                        .text_color(theme.foreground.opacity(0.9))
                        .child(form.summary.clone()),
                ),
        );
    }

    article = article
        .child(div().w_full().h(px(1.)).bg(border.opacity(0.6)))
        .child(if form.body.trim().is_empty() {
            div()
                .py_4()
                .text_sm()
                .text_color(muted)
                .child("这篇记忆还没有正文。")
                .into_any_element()
        } else {
            gpui::image_cache(props.image_cache.clone())
                .w_full()
                .min_w_0()
                .child(render_markdown_doc(
                    &markdown_key,
                    doc,
                    props.workspace_root,
                    props.api,
                    props.on_preview_image.as_ref(),
                    cx,
                ))
                .into_any_element()
        });

    // Deduplicated source session links so users can trace where AI distilled this memory.
    let mut seen_sessions = HashSet::new();
    let unique_sources: Vec<&str> = entry
        .sources
        .iter()
        .filter(|src| !src.session_id.trim().is_empty())
        .filter(|src| seen_sessions.insert(src.session_id.as_str()))
        .map(|src| src.session_id.as_str())
        .collect();
    if !unique_sources.is_empty() {
        let mut source_chips = h_flex().w_full().gap_1p5().flex_wrap();
        for (idx, session_id) in unique_sources.iter().enumerate() {
            let on_open_src = callbacks.on_open_source_session.clone();
            let sid = (*session_id).to_string();
            let (chip_label, tooltip_text) =
                if let Some(session_title) = props.source_session_titles.get(sid.as_str()) {
                    let display = if session_title.chars().count() > 22 {
                        let truncated: String = session_title.chars().take(21).collect();
                        format!("{truncated}…")
                    } else {
                        session_title.clone()
                    };
                    (display, format!("打开来源对话：{session_title} ({sid})"))
                } else {
                    let short_id = if sid.len() > 12 {
                        format!("对话 #{}", &sid[..8])
                    } else {
                        format!("对话 #{sid}")
                    };
                    (short_id, format!("打开来源对话 ({sid})"))
                };
            source_chips = source_chips.child(
                Button::new(named_id(format!("mem-src:{idx}:{sid}")))
                    .accessibility_id(format!("tuka.settings.memory.source.{idx}"))
                    .tooltip(tooltip_text)
                    .secondary()
                    .xsmall()
                    .icon(Icon::new(IconName::MessageSquare).xsmall().text_color(primary))
                    .label(chip_label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        on_open_src(this, sid.clone(), window, cx);
                    })),
            );
        }
        article = article.child(
            v_flex()
                .w_full()
                .gap_2()
                .pt_4()
                .mt_2()
                .border_t_1()
                .border_color(border.opacity(0.6))
                .child(
                    div()
                        .text_size(typography::META)
                        .text_color(quiet)
                        .child("来源对话"),
                )
                .child(source_chips),
        );
    }

    v_flex()
        .id("memory-detail")
        .flex_1()
        .h_full()
        .min_h_0()
        .min_w_0()
        .child(top_bar)
        .child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(
                    div()
                        .id("memory-preview-scroll")
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(&props.workspace.preview_scroll)
                        .child(article),
                )
                .vertical_scrollbar(&props.workspace.preview_scroll),
        )
        .into_any_element()
}

fn render_editing_detail<T: 'static>(
    target: &MemoryEditTarget,
    previewing: bool,
    preview_doc: &IncrementalMarkdownDoc,
    props: &MemoryPanelProps<'_>,
    callbacks: &MemoryPanelCallbacks<T>,
    cx: &mut Context<T>,
) -> AnyElement {
    let is_dark = cx.theme().mode.is_dark();
    let theme = cx.theme();
    let border = theme.border.opacity(0.7);
    let muted = theme.muted_foreground;
    let quiet = crate::ui::theme::quiet_text(is_dark);
    let warning = theme.warning;
    let danger = theme.danger;

    let creating = matches!(target, MemoryEditTarget::New { .. });
    let existing_has_sources = matches!(
        target,
        MemoryEditTarget::Existing { entry, .. } if !entry.sources.is_empty()
    );
    // Read cached edit metrics (refreshed on InputEvent::Change) — zero body cloning on render.
    let dirty = props.workspace.edit_dirty;
    let byte_len = props.workspace.edit_byte_len;
    let over_limit = byte_len > FILE_MAX_BYTES - 512;
    let near_limit = byte_len >= FILE_WARN_BYTES;

    let on_cancel = callbacks.on_cancel_edit.clone();
    let on_write = callbacks.on_toggle_edit_preview.clone();
    let on_preview = callbacks.on_toggle_edit_preview.clone();
    let on_save = callbacks.on_save.clone();
    let on_delete = callbacks.on_delete.clone();

    let save_shortcut = if cfg!(target_os = "macos") {
        "⌘S"
    } else {
        "Ctrl+S"
    };
    let save_label = if props.workspace.saving {
        "保存中…"
    } else if creating {
        "添加记忆"
    } else {
        "保存修改"
    };

    let top_bar = h_flex()
        .h(px(46.))
        .flex_shrink_0()
        .items_center()
        .justify_between()
        .gap_3()
        .px_6()
        .border_b_1()
        .border_color(border)
        .child(
            h_flex()
                .min_w_0()
                .overflow_hidden()
                .items_center()
                .gap_2()
                .child(
                    a11y_heading(
                        "memory-edit-title",
                        2,
                        if creating { "新建记忆" } else { "编辑记忆" },
                    )
                    .text_size(typography::CARD_TITLE)
                    .font_semibold(),
                )
                .when(dirty, |row| {
                    row.child(render_meta_chip("未保存", warning, is_dark))
                })
                .when(near_limit, |row| {
                    let kb = (byte_len as f32) / 1024.0;
                    row.child(
                        div()
                            .flex_shrink_0()
                            .text_size(typography::META)
                            .text_color(if over_limit { danger } else { warning })
                            .child(format!("{kb:.1} / 32 KiB")),
                    )
                }),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap_1p5()
                .child(
                    h_flex()
                        .items_center()
                        .gap_0p5()
                        .p_0p5()
                        .rounded_lg()
                        .bg(crate::ui::theme::subtle_pill_bg(is_dark))
                        .child(
                            Button::new("memory-edit-tab-write")
                                .accessibility_id("tuka.settings.memory.mode.edit")
                                .xsmall()
                                .when(!previewing, |b| b.secondary().selected(true))
                                .when(previewing, |b| b.ghost())
                                .icon(Icon::new(IconName::Pencil).xsmall())
                                .label("写作")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_write(this, false, window, cx);
                                })),
                        )
                        .child(
                            Button::new("memory-edit-tab-preview")
                                .accessibility_id("tuka.settings.memory.mode.preview")
                                .xsmall()
                                .when(previewing, |b| b.secondary().selected(true))
                                .when(!previewing, |b| b.ghost())
                                .icon(Icon::new(IconName::BookOpen).xsmall())
                                .label("预览")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    on_preview(this, true, window, cx);
                                })),
                        ),
                )
                .when(!creating, |row| {
                    row.child(
                        Button::new("memory-edit-delete")
                            .accessibility_id("tuka.settings.memory.edit-delete")
                            .accessibility_label("删除记忆")
                            .tooltip("删除记忆")
                            .ghost()
                            .small()
                            .icon(Icon::new(IconName::Trash).xsmall().text_color(muted))
                            .disabled(props.workspace.saving)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_delete(this, window, cx);
                            })),
                    )
                })
                .child(
                    Button::new("memory-edit-cancel")
                        .accessibility_id("tuka.settings.memory.cancel")
                        .accessibility_label("取消编辑")
                        .tooltip("取消 (Esc)")
                        .ghost()
                        .small()
                        .label("取消")
                        .disabled(props.workspace.saving)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_cancel(this, window, cx);
                        })),
                )
                .child(
                    Button::new("mem-save-btn")
                        .accessibility_id("tuka.settings.memory.save")
                        .accessibility_label("保存记忆")
                        .tooltip(format!("保存 ({save_shortcut})"))
                        .primary()
                        .small()
                        .label(save_label)
                        .disabled(props.workspace.saving || (!dirty && !creating))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            on_save(this, window, cx);
                        })),
                ),
        );

    let mut root = v_flex()
        .id("memory-detail")
        .flex_1()
        .h_full()
        .min_h_0()
        .min_w_0()
        .child(top_bar);

    if let Some(notice) = &props.workspace.conflict_notice {
        let on_reload = callbacks.on_reload_conflict.clone();
        root = root.child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .justify_between()
                .gap_3()
                .px_6()
                .py_2()
                .bg(warning.opacity(if is_dark { 0.16 } else { 0.10 }))
                .border_b_1()
                .border_color(warning.opacity(0.35))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .child(Icon::new(IconName::CircleAlert).xsmall().text_color(warning))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .child(notice.clone()),
                        ),
                )
                .when(!creating, |bar| {
                    bar.child(
                        Button::new("memory-conflict-reload")
                            .accessibility_id("tuka.settings.memory.reload-conflict")
                            .secondary()
                            .xsmall()
                            .icon(Icon::new(IconName::RefreshCw).xsmall())
                            .label("加载最新版本")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                on_reload(this, window, cx);
                            })),
                    )
                }),
        );
    }

    if previewing {
        let callout_bg = crate::ui::theme::composer_shell_bg(is_dark);
        let callout_border = crate::ui::theme::subtle_card_border(is_dark);
        let preview_name = props.inputs.memory_name.read(cx).value().trim().to_string();
        let preview_summary = props
            .inputs
            .memory_summary
            .read(cx)
            .value()
            .trim()
            .to_string();
        let preview_scope = props.inputs.memory_scope.read(cx).value().trim().to_string();
        let body_empty = props.inputs.memory_editor.read(cx).value().trim().is_empty();
        let cat_label = memory_category_label(&props.workspace.category_draft);
        let cat_accent = memory_category_accent(&props.workspace.category_draft, cx);
        let scope_label = if preview_scope.is_empty() || preview_scope == "global" {
            "全局"
        } else {
            preview_scope.as_str()
        };

        root.child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(
                    div()
                        .id("memory-draft-preview-scroll")
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(&props.workspace.preview_scroll)
                        .child(
                            v_flex()
                                .w_full()
                                .max_w(px(760.))
                                .mx_auto()
                                .px_8()
                                .py_6()
                                .gap_4()
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_1p5()
                                        .child(render_meta_chip(cat_label, cat_accent, is_dark))
                                        .child(render_meta_chip_capped(
                                            scope_label,
                                            muted,
                                            is_dark,
                                            Some(px(200.)),
                                        )),
                                )
                                .child(div().text_size(px(22.)).font_semibold().child(
                                    if preview_name.is_empty() {
                                        "未命名记忆".to_string()
                                    } else {
                                        preview_name
                                    },
                                ))
                                .when(!preview_summary.is_empty(), |col| {
                                    col.child(
                                        v_flex()
                                            .w_full()
                                            .gap_1()
                                            .px_3p5()
                                            .py_2p5()
                                            .rounded_lg()
                                            .bg(callout_bg)
                                            .border_1()
                                            .border_color(callout_border)
                                            .child(
                                                div()
                                                    .text_size(typography::META)
                                                    .font_medium()
                                                    .text_color(quiet)
                                                    .child("摘要（AI 优先检索）"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(typography::CARD_BODY)
                                                    .child(preview_summary),
                                            ),
                                    )
                                })
                                .child(div().w_full().h(px(1.)).bg(border.opacity(0.6)))
                                .child(if body_empty {
                                    div()
                                        .py_4()
                                        .text_sm()
                                        .text_color(muted)
                                        .child("尚未填写正文内容。")
                                        .into_any_element()
                                } else {
                                    gpui::image_cache(props.image_cache.clone())
                                        .w_full()
                                        .min_w_0()
                                        .child(render_markdown_doc(
                                            "memory-draft-preview",
                                            preview_doc,
                                            props.workspace_root,
                                            props.api,
                                            props.on_preview_image.as_ref(),
                                            cx,
                                        ))
                                        .into_any_element()
                                }),
                        ),
                )
                .vertical_scrollbar(&props.workspace.preview_scroll),
        )
        .into_any_element()
    } else {
        let shell_bg = crate::ui::theme::composer_shell_bg(is_dark);
        let card_bg = crate::ui::theme::composer_card_bg(is_dark);
        let card_border = crate::ui::theme::subtle_card_border(is_dark);

        let mut category_row = h_flex()
            .items_center()
            .gap_0p5()
            .p_0p5()
            .rounded_lg()
            .bg(shell_bg)
            .border_1()
            .border_color(card_border);
        for (value, label, hint) in MEMORY_CATEGORIES {
            let on_set = callbacks.on_set_category.clone();
            let value_owned = (*value).to_string();
            let selected = props.workspace.category_draft == *value;
            category_row = category_row.child(
                Button::new(named_id(format!("mem-cat:{value}")))
                    .accessibility_id(format!("tuka.settings.memory.category.{value}"))
                    .tooltip(*hint)
                    .xsmall()
                    .label(*label)
                    .when(selected, |btn| btn.secondary().selected(true))
                    .when(!selected, |btn| btn.ghost())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        on_set(this, value_owned.clone(), window, cx);
                    })),
            );
        }

        let is_project = props.workspace.category_draft == "project";
        let is_preference = props.workspace.category_draft == "preference";
        let scope_invalid = props.workspace.edit_scope_invalid;
        let cat_hint = memory_category_hint(&props.workspace.category_draft);
        let scope_value = props.inputs.memory_scope.read(cx).value().trim().to_string();
        let is_global_scope = scope_value.is_empty() || scope_value == "global";
        let scope_help_tooltip = "决定这条记忆在哪些对话里生效：\n• global：跨项目全局生效（「偏好 + global」会直接注入每次对话）\n• 项目名（如 tuka）：仅在对应项目或场景下参考";
        let meta_hint = if scope_invalid {
            "项目类记忆必须填写具体项目或场景名（不能使用 global）".to_string()
        } else if is_preference && is_global_scope {
            format!("{cat_hint} · 全局核心偏好，每次新对话自动注入")
        } else if is_global_scope {
            format!("{cat_hint} · 范围 global 表示对所有对话生效")
        } else {
            format!("{cat_hint} · 仅在「{scope_value}」项目或场景下生效")
        };

        let scope_reset_input = props.inputs.memory_scope.clone();

        root
            .child(
                v_flex()
                    .id("memory-editor-form")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .max_w(px(820.))
                    .mx_auto()
                    .px_8()
                    .pt_5()
                    .pb_5()
                    .gap_3p5()
                    // 1. Borderless editorial title matching viewing mode
                    .child(
                        div()
                            .flex_shrink_0()
                            .w_full()
                            .pb_2()
                            .border_b_1()
                            .border_color(border.opacity(0.65))
                            .child(
                                Input::new(&props.inputs.memory_name)
                                    .accessibility_id("tuka.settings.memory.form.name")
                                    .aria_label("记忆名称")
                                    .appearance(false)
                                    .px_0()
                                    .py_0p5()
                                    .h(px(36.))
                                    .text_size(typography::HEADING_1)
                                    .font_semibold(),
                            ),
                    )
                    // 2. Unified compact properties card: Category + Scope + Summary
                    .child(
                        v_flex()
                            .flex_shrink_0()
                            .w_full()
                            .gap_2p5()
                            .px_4()
                            .py_3()
                            .rounded_xl()
                            .bg(card_bg)
                            .border_1()
                            .border_color(card_border)
                            .child(
                                v_flex()
                                    .w_full()
                                    .gap_1p5()
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .items_center()
                                            .justify_between()
                                            .gap_3()
                                            .flex_wrap()
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .gap_2p5()
                                                    .child(
                                                        a11y_label(
                                                            "memory-form-category-label",
                                                            "类别",
                                                        )
                                                        .w(px(48.))
                                                        .flex_shrink_0()
                                                        .text_size(typography::META)
                                                        .font_medium()
                                                        .text_color(quiet),
                                                    )
                                                    .child(category_row),
                                            )
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .gap_2()
                                                    .child(
                                                        h_flex()
                                                            .id("memory-form-scope-help")
                                                            .items_center()
                                                            .gap_1()
                                                            .cursor_default()
                                                            .tooltip(move |window, cx| {
                                                                Tooltip::new(scope_help_tooltip)
                                                                    .build(window, cx)
                                                            })
                                                            .child(
                                                                a11y_label(
                                                                    "memory-form-scope-label",
                                                                    if is_project {
                                                                        "生效范围 *"
                                                                    } else {
                                                                        "生效范围"
                                                                    },
                                                                )
                                                                .text_size(typography::META)
                                                                .font_medium()
                                                                .text_color(if scope_invalid {
                                                                    warning
                                                                } else {
                                                                    quiet
                                                                }),
                                                            )
                                                            .child(
                                                                Icon::new(IconName::Globe)
                                                                    .xsmall()
                                                                    .text_color(if scope_invalid {
                                                                        warning
                                                                    } else {
                                                                        quiet.opacity(0.75)
                                                                    }),
                                                            ),
                                                    )
                                                    .child(
                                                        div().w(px(164.)).child(
                                                            Input::new(&props.inputs.memory_scope)
                                                                .accessibility_id(
                                                                    "tuka.settings.memory.form.scope",
                                                                )
                                                                .aria_label(if is_project {
                                                                    "填写具体项目名称，例如 tuka"
                                                                } else {
                                                                    "global 表示对所有对话生效，或填写具体项目名"
                                                                })
                                                                .small(),
                                                        ),
                                                    )
                                                    .when(!is_project && !is_global_scope, |row| {
                                                        row.child(
                                                            Button::new("memory-scope-reset-global")
                                                                .ghost()
                                                                .xsmall()
                                                                .tooltip("恢复为 global（所有对话通用）")
                                                                .label("全局")
                                                                .on_click(move |_, window, cx| {
                                                                    scope_reset_input.update(
                                                                        cx,
                                                                        |input, cx| {
                                                                            input.set_value(
                                                                                "global".to_string(),
                                                                                window,
                                                                                cx,
                                                                            );
                                                                        },
                                                                    );
                                                                }),
                                                        )
                                                    }),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .items_center()
                                            .gap_1p5()
                                            .pl(px(58.))
                                            .when(scope_invalid, |row| {
                                                row.child(
                                                    Icon::new(IconName::CircleAlert)
                                                        .xsmall()
                                                        .text_color(warning),
                                                )
                                            })
                                            .child(
                                                div()
                                                    .text_size(typography::META)
                                                    .text_color(if scope_invalid {
                                                        warning
                                                    } else {
                                                        quiet
                                                    })
                                                    .child(meta_hint),
                                            ),
                                    ),
                            )
                            .child(div().w_full().h(px(1.)).bg(border.opacity(0.5)))
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .gap_2p5()
                                    .child(
                                        a11y_label("memory-form-summary-label", "摘要")
                                            .w(px(48.))
                                            .flex_shrink_0()
                                            .text_size(typography::META)
                                            .font_medium()
                                            .text_color(quiet),
                                    )
                                    .child(
                                        div().flex_1().min_w_0().child(
                                            Input::new(&props.inputs.memory_summary)
                                                .accessibility_id(
                                                    "tuka.settings.memory.form.summary",
                                                )
                                                .aria_label("一句话说明，AI 会先看到摘要")
                                                .small(),
                                        ),
                                    ),
                            ),
                    )
                    // 3. Full-height Markdown writing canvas card with internal scrolling
                    .child(
                        v_flex()
                            .flex_1()
                            .min_h(px(220.))
                            .w_full()
                            .rounded_xl()
                            .bg(card_bg)
                            .border_1()
                            .border_color(card_border)
                            .overflow_hidden()
                            .child(
                                h_flex()
                                    .h(px(34.))
                                    .flex_shrink_0()
                                    .w_full()
                                    .px_4()
                                    .items_center()
                                    .justify_between()
                                    .gap_3()
                                    .bg(shell_bg)
                                    .border_b_1()
                                    .border_color(card_border)
                                    .child(
                                        a11y_label(
                                            "memory-form-body-label",
                                            "正文 · Markdown",
                                        )
                                        .text_size(typography::META)
                                        .font_medium()
                                        .text_color(quiet),
                                    )
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_3()
                                            .when(existing_has_sources, |row| {
                                                row.child(
                                                    div()
                                                        .text_size(typography::META)
                                                        .text_color(quiet)
                                                        .child("手动保存后将清空来源对话记录"),
                                                )
                                            })
                                            .child(
                                                div()
                                                    .text_size(typography::META)
                                                    .text_color(quiet.opacity(0.75))
                                                    .child(format!("{save_shortcut} 保存")),
                                            ),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_h_0()
                                    .w_full()
                                    .px_2()
                                    .py_1p5()
                                    .child(
                                        Textarea::new(&props.inputs.memory_editor)
                                            .accessibility_id("tuka.settings.memory.editor")
                                            .aria_label("记忆正文，支持 Markdown")
                                            .appearance(false)
                                            .text_size(typography::COMPOSER)
                                            .line_height(typography::BODY_LINE_HEIGHT)
                                            .h(relative(1.))
                                            .flex_1()
                                            .w_full()
                                            .min_h_0(),
                                    ),
                            ),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_frontmatter_body_and_handles_yaml_edge_cases() {
        let content = "---\nname: \"回答语言\"\nsummary: 'don''t use\n  jargon'\ncategory: preference\nscope: \"global\"\nrevision: \"abc\"\n---\n\n请用简体中文回答。\n";
        let form = parse_memory_content(content);
        assert_eq!(form.name, "回答语言");
        assert_eq!(form.summary, "don't use jargon");
        assert_eq!(form.category, "preference");
        assert_eq!(form.scope, "global");
        assert_eq!(form.body, "请用简体中文回答。");

        let rebuilt = build_memory_content(&form);
        assert!(rebuilt.starts_with("---\n"));
        assert!(rebuilt.contains("category: preference"));
        assert!(rebuilt.contains("请用简体中文回答。"));
        assert!(!rebuilt.contains("revision:"));

        // Empty body ending with --- without trailing newline
        assert_eq!(memory_body("---\nname: a\n---"), "");
    }

    #[test]
    fn path_for_name_sanitizes_windows_chars_and_respects_byte_limit() {
        let path = memory_path_for_name("Tuka: 桌面 *UI? <v2>", ["notes/other.md"]);
        assert_eq!(path, "notes/Tuka-桌面-UI-v2.md");

        let collision = memory_path_for_name("note", ["notes/note.md", "notes/note-2.md"]);
        assert_eq!(collision, "notes/note-3.md");

        let emoji_long = "🚀".repeat(80);
        let long_path = memory_path_for_name(&emoji_long, std::iter::empty::<&str>());
        assert!(long_path.len() <= 200, "path len {} > 200", long_path.len());
        assert!(long_path.starts_with("notes/"));
        assert!(long_path.ends_with(".md"));
    }

    #[test]
    fn validate_rejects_project_global_and_empty_fields() {
        let mut form = MemoryForm {
            name: "港股".into(),
            summary: "打新".into(),
            category: "project".into(),
            scope: "global".into(),
            body: "记住节奏".into(),
        };
        let err = validate_memory_form(&form).unwrap_err();
        assert_eq!(err.field, MemoryFormField::Scope);
        assert!(err.message.contains("具体范围"));
        form.scope = "tuka".into();
        assert!(validate_memory_form(&form).is_ok());
        form.body.clear();
        let err = validate_memory_form(&form).unwrap_err();
        assert_eq!(err.field, MemoryFormField::Body);
        assert!(err.message.contains("正文"));
    }

    #[test]
    fn estimate_content_len_matches_build_memory_content_exactly() {
        let form = MemoryForm {
            name: "  回答风格 \"偏好\"  ".into(),
            summary: "一句话：含换行与\\反斜杠\n测试".into(),
            category: "feedback".into(),
            scope: "tuka/desktop".into(),
            body: "\n# 标题\n\n请用简体中文。\n".into(),
        };
        assert_eq!(
            estimate_memory_content_len(&form),
            build_memory_content(&form).len()
        );
    }

    #[test]
    fn memory_form_from_file_prefers_fresh_frontmatter_over_stale_entry() {
        let stale_entry = MemoryEntryView {
            path: "notes/a.md".into(),
            name: "旧标题".into(),
            summary: "旧摘要".into(),
            category: "preference".into(),
            scope: "global".into(),
            revision: "rev-1".into(),
            updated_at: "2026-12-10T10:00:00Z".into(),
            sources: vec![],
        };
        let fresh_content = "---\nname: \"新标题\"\nsummary: \"新摘要\"\ncategory: project\nscope: \"tuka\"\n---\n\n最新正文。\n";
        let form = memory_form_from_file(Some(&stale_entry), fresh_content);
        assert_eq!(form.name, "新标题");
        assert_eq!(form.summary, "新摘要");
        assert_eq!(form.category, "project");
        assert_eq!(form.scope, "tuka");
        assert_eq!(form.body, "最新正文。");

        // When frontmatter omits fields, fall back to the entry metadata.
        let bare_content = "只有正文没有 frontmatter";
        let fallback = memory_form_from_file(Some(&stale_entry), bare_content);
        assert_eq!(fallback.name, "旧标题");
        assert_eq!(fallback.summary, "旧摘要");
        assert_eq!(fallback.category, "preference");
        assert_eq!(fallback.scope, "global");
        assert_eq!(fallback.body, bare_content);
    }

    #[test]
    fn sort_and_filter_orders_by_timestamp_and_merges_remote_body_hits() {
        let entries = vec![
            MemoryEntryView {
                path: "notes/earlier-tz.md".into(),
                name: "早一条".into(),
                summary: "无关键词".into(),
                category: "fact".into(),
                scope: "global".into(),
                revision: "1".into(),
                // 2026-12-11T09:00:00Z
                updated_at: "2026-12-11T17:00:00+08:00".into(),
                sources: vec![],
            },
            MemoryEntryView {
                path: "notes/later-utc.md".into(),
                name: "晚一条".into(),
                summary: "无关键词".into(),
                category: "project".into(),
                scope: "tuka".into(),
                revision: "2".into(),
                // 2026-12-11T10:00:00Z (lexicographically smaller than 17:00+08:00, but newer!)
                updated_at: "2026-12-11T10:00:00Z".into(),
                sources: vec![],
            },
        ];
        let all = sort_and_filter_memories(&entries, "all", "");
        assert_eq!(all[0].path, "notes/later-utc.md");
        assert_eq!(all[1].path, "notes/earlier-tz.md");

        let mut remote = HashSet::new();
        remote.insert("notes/earlier-tz.md".to_string());
        remote.insert("notes/later-utc.md".to_string());

        let mut ws = MemoryWorkspaceState::new();
        ws.category_filter = "fact".into();
        ws.set_remote_search_results("正文词".into(), remote);
        ws.ensure_list_cache(&entries, 1, "正文词");
        // Category filter still applies to remote body matches.
        assert_eq!(ws.visible_indices, vec![0]);
        assert_eq!(ws.category_counts, [0, 0, 1, 1]);
    }

    #[test]
    fn pick_next_memory_selects_adjacent_entry() {
        let entries = vec![
            MemoryEntryView {
                path: "notes/a.md".into(),
                name: "A".into(),
                summary: "".into(),
                category: "preference".into(),
                scope: "global".into(),
                revision: "1".into(),
                updated_at: "2026-12-10T10:00:00Z".into(),
                sources: vec![],
            },
            MemoryEntryView {
                path: "notes/b.md".into(),
                name: "B".into(),
                summary: "".into(),
                category: "preference".into(),
                scope: "global".into(),
                revision: "2".into(),
                updated_at: "2026-12-11T10:00:00Z".into(),
                sources: vec![],
            },
            MemoryEntryView {
                path: "notes/c.md".into(),
                name: "C".into(),
                summary: "".into(),
                category: "preference".into(),
                scope: "global".into(),
                revision: "3".into(),
                updated_at: "2026-12-09T10:00:00Z".into(),
                sources: vec![],
            },
        ];
        // Sorted order: b (Dec 11), a (Dec 10), c (Dec 09)
        assert_eq!(
            pick_next_memory_after_delete(&entries, "notes/b.md", "all", "", None).as_deref(),
            Some("notes/a.md")
        );
        assert_eq!(
            pick_next_memory_after_delete(&entries, "notes/c.md", "all", "", None).as_deref(),
            Some("notes/a.md")
        );
    }

    #[test]
    fn normalized_eq_ignores_surrounding_whitespace() {
        let a = MemoryForm {
            name: "偏好 ".into(),
            summary: " 摘要".into(),
            category: "preference".into(),
            scope: "global ".into(),
            body: "正文\n".into(),
        };
        let b = MemoryForm {
            name: "偏好".into(),
            summary: "摘要".into(),
            category: "preference".into(),
            scope: "global".into(),
            body: "正文".into(),
        };
        assert!(a.normalized_eq(&b));
    }

    #[test]
    fn memory_entry_deserializes_null_and_populated_sources() {
        let with_null: MemoryEntryView = serde_json::from_value(serde_json::json!({
            "path": "notes/a.md",
            "name": "A",
            "sources": null
        }))
        .unwrap();
        assert!(with_null.sources.is_empty());

        let with_sources: MemoryEntryView = serde_json::from_value(serde_json::json!({
            "path": "notes/b.md",
            "name": "B",
            "sources": [{"sessionId": "sess-1", "eventId": "evt-1"}]
        }))
        .unwrap();
        assert_eq!(with_sources.sources.len(), 1);
        assert_eq!(with_sources.sources[0].session_id, "sess-1");
        assert_eq!(with_sources.sources[0].event_id, "evt-1");
    }

    #[test]
    fn latest_rollback_run_survives_newer_noop_or_failed_runs() {
        let mut ws = MemoryWorkspaceState::new();
        ws.consolidation_overview = Some(MemoryConsolidationOverview {
            running: false,
            active_run_id: String::new(),
            auto_enabled: true,
            state: Default::default(),
            runs: vec![
                MemoryConsolidationRun {
                    id: "cons-noop".into(),
                    status: "noop".into(),
                    can_rollback: false,
                    ..Default::default()
                },
                MemoryConsolidationRun {
                    id: "cons-completed".into(),
                    status: "completed".into(),
                    summary: "合并 1 组".into(),
                    can_rollback: true,
                    ..Default::default()
                },
            ],
        });
        assert_eq!(
            ws.latest_visible_consolidation().map(|r| r.id.as_str()),
            Some("cons-noop")
        );
        assert_eq!(
            ws.latest_rollback_run().map(|r| r.id.as_str()),
            Some("cons-completed")
        );
        ws.consolidation_dismissed_run_id = Some("cons-noop".into());
        assert!(ws.latest_visible_consolidation().is_none());
        assert_eq!(
            ws.latest_rollback_run().map(|r| r.id.as_str()),
            Some("cons-completed")
        );
    }
}
