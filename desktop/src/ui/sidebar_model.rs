use crate::api::types::{
    FLAT_TASK_PREVIEW_LIMIT, PROJECT_TASK_PAGE_STEP, PROJECT_TASK_PREVIEW_LIMIT, SessionListItem,
};
use std::collections::HashSet;

pub const SECTION_ACTIVE: &str = "section:active";
pub const SECTION_PINNED: &str = "section:pinned";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskFilter {
    Active,
    Unread,
    Archived,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TaskListScope {
    Global,
    Search,
    Pinned,
    Unread,
    Project(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TaskListControls {
    pub visible_count: usize,
    pub can_show_more: bool,
    pub can_collapse: bool,
}

pub fn task_list_controls(
    loaded_visible_count: usize,
    has_next_page: bool,
    preview_limit: usize,
    visible_limit: usize,
) -> TaskListControls {
    let effective_limit = visible_limit.max(preview_limit);
    let visible_count = loaded_visible_count.min(effective_limit);
    let can_show_more = loaded_visible_count > effective_limit || has_next_page;
    let can_collapse = effective_limit > preview_limit && loaded_visible_count > preview_limit;
    TaskListControls {
        visible_count,
        can_show_more,
        can_collapse,
    }
}

pub fn next_project_visible_limit(current_limit: usize) -> usize {
    current_limit
        .max(PROJECT_TASK_PREVIEW_LIMIT)
        .saturating_add(PROJECT_TASK_PAGE_STEP)
}

pub fn next_global_visible_limit(current_limit: usize) -> usize {
    current_limit
        .max(FLAT_TASK_PREVIEW_LIMIT)
        .saturating_add(FLAT_TASK_PREVIEW_LIMIT)
}

pub fn parse_rfc3339_unix_secs(ts: &str) -> Option<(i64, u32, u32)> {
    let s = ts.trim();
    if s.len() < 19
        || s.get(4..5)? != "-"
        || s.get(7..8)? != "-"
        || !matches!(s.get(10..11)?, "T" | "t" | " ")
        || s.get(13..14)? != ":"
        || s.get(16..17)? != ":"
    {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    let hour: i64 = s.get(11..13)?.parse().ok()?;
    let minute: i64 = s.get(14..16)?.parse().ok()?;
    let second: i64 = s.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }
    let mut rest = &s[19..];
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        rest = &after_dot[digits..];
    }
    let tz_offset_secs = if rest.eq_ignore_ascii_case("z") {
        0
    } else if rest.len() == 6 && matches!(rest.as_bytes()[0], b'+' | b'-') && rest.get(3..4)? == ":"
    {
        let sign = if rest.starts_with('+') { 1 } else { -1 };
        let timezone_hour: i64 = rest.get(1..3)?.parse().ok()?;
        let timezone_minute: i64 = rest.get(4..6)?.parse().ok()?;
        if timezone_hour > 23 || timezone_minute > 59 {
            return None;
        }
        sign * (timezone_hour * 3600 + timezone_minute * 60)
    } else {
        return None;
    };
    let days = days_from_civil(year, month, day);
    Some((
        days * 86_400 + hour * 3600 + minute * 60 + second - tz_offset_secs,
        month,
        day,
    ))
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month = i64::from(month);
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn item_timestamp(item: &SessionListItem) -> i64 {
    parse_rfc3339_unix_secs(&item.updated_at)
        .map(|value| value.0)
        .unwrap_or(i64::MIN)
}

pub fn build_active_float_items<'a>(
    running_sessions: &HashSet<String>,
    pending_questions: &HashSet<String>,
    candidates: impl IntoIterator<Item = &'a SessionListItem>,
    deleting_sessions: &HashSet<String>,
    suppressed_sessions: &HashSet<String>,
    lookup: impl Fn(&str) -> Option<SessionListItem>,
) -> Vec<SessionListItem> {
    let visible = |id: &str| !deleting_sessions.contains(id) && !suppressed_sessions.contains(id);
    let mut unread_ids = HashSet::new();
    let mut items = Vec::new();
    for item in candidates {
        if item.unread && !item.archived && visible(&item.id) && unread_ids.insert(item.id.as_str())
        {
            items.push(item.clone());
        }
    }
    for id in running_sessions.union(pending_questions) {
        if !visible(id) || unread_ids.contains(id.as_str()) {
            continue;
        }
        let item = lookup(id).unwrap_or_else(|| SessionListItem {
            project_id: String::new(),
            id: id.clone(),
            title: "后台任务…".to_string(),
            source: String::new(),
            model: String::new(),
            updated_at: String::new(),
            unread: false,
            pinned: false,
            archived: false,
        });
        if !item.archived {
            items.push(item);
        }
    }
    items.sort_by(|left, right| {
        pending_questions
            .contains(&right.id)
            .cmp(&pending_questions.contains(&left.id))
            .then_with(|| {
                running_sessions
                    .contains(&right.id)
                    .cmp(&running_sessions.contains(&left.id))
            })
            .then_with(|| item_timestamp(right).cmp(&item_timestamp(left)))
            .then_with(|| right.id.cmp(&left.id))
    });
    items
}

pub struct SidebarTopSections {
    pub active_items: Vec<SessionListItem>,
    pub pinned_items: Vec<SessionListItem>,
    pub excluded_from_main: HashSet<String>,
}

pub fn plan_sidebar_top_sections(
    task_filter: TaskFilter,
    active_candidates: Vec<SessionListItem>,
    pinned_candidates: Vec<SessionListItem>,
    deleting_sessions: &HashSet<String>,
) -> SidebarTopSections {
    let active_items = if task_filter == TaskFilter::Active {
        active_candidates
            .into_iter()
            .filter(|item| !deleting_sessions.contains(&item.id))
            .collect()
    } else {
        Vec::new()
    };
    let mut excluded_from_main: HashSet<_> =
        active_items.iter().map(|item| item.id.clone()).collect();
    let pinned_items = if matches!(task_filter, TaskFilter::Active | TaskFilter::Unread) {
        pinned_candidates
            .into_iter()
            .filter(|item| {
                !deleting_sessions.contains(&item.id) && !excluded_from_main.contains(&item.id)
            })
            .collect()
    } else {
        Vec::new()
    };
    excluded_from_main.extend(pinned_items.iter().map(|item| item.id.clone()));
    SidebarTopSections {
        active_items,
        pinned_items,
        excluded_from_main,
    }
}

pub fn select_global_items(
    raw_global: &[SessionListItem],
    deleting_sessions: &HashSet<String>,
    excluded_from_main: &HashSet<String>,
    visible_limit: usize,
) -> (Vec<SessionListItem>, usize) {
    let mut items: Vec<SessionListItem> = raw_global
        .iter()
        .filter(|item| {
            !deleting_sessions.contains(&item.id) && !excluded_from_main.contains(&item.id)
        })
        .cloned()
        .collect();
    let base_filtered_total = items.len();
    items.truncate(visible_limit.max(FLAT_TASK_PREVIEW_LIMIT));
    (items, base_filtered_total)
}

pub fn main_list_pinned_filter(task_filter: TaskFilter) -> Option<bool> {
    match task_filter {
        TaskFilter::Archived => None,
        TaskFilter::Active | TaskFilter::Unread => Some(false),
    }
}

pub struct ProjectOrderInput<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub updated_at: &'a str,
    pub latest_session_ts: Option<i64>,
    pub pinned: bool,
}

pub fn sort_projects(entries: &mut [ProjectOrderInput<'_>]) {
    entries.sort_by(|left, right| {
        let timestamp = |entry: &ProjectOrderInput<'_>| {
            entry.latest_session_ts.unwrap_or_else(|| {
                parse_rfc3339_unix_secs(entry.updated_at)
                    .map(|value| value.0)
                    .unwrap_or(0)
            })
        };
        right
            .pinned
            .cmp(&left.pinned)
            .then_with(|| timestamp(right).cmp(&timestamp(left)))
            .then_with(|| right.id.is_empty().cmp(&left.id.is_empty()))
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
            .then_with(|| left.id.cmp(right.id))
    });
}

pub fn should_show_project_group(
    task_filter: TaskFilter,
    is_loading: bool,
    visible_session_count: usize,
) -> bool {
    task_filter == TaskFilter::Active || is_loading || visible_session_count > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, timestamp: &str) -> SessionListItem {
        SessionListItem {
            project_id: "project".to_string(),
            id: id.to_string(),
            title: id.to_string(),
            source: String::new(),
            model: String::new(),
            updated_at: timestamp.to_string(),
            unread: false,
            pinned: false,
            archived: false,
        }
    }

    #[test]
    fn parses_timezone_and_fraction() {
        let utc = parse_rfc3339_unix_secs("2026-12-04T00:00:00Z").unwrap();
        let cst = parse_rfc3339_unix_secs("2026-12-04T08:00:00.123456+08:00").unwrap();
        assert_eq!(utc.0, cst.0);
        assert_eq!((utc.1, utc.2), (12, 4));
        assert!(parse_rfc3339_unix_secs("2026-12-04T00:00:00").is_none());
    }

    #[test]
    fn top_sections_deduplicate_all_tiers() {
        let mut active = item("active", "2026-12-11T10:00:00Z");
        active.pinned = true;
        let pinned = vec![active.clone(), item("pinned", "2026-12-11T09:00:00Z")];
        let result = plan_sidebar_top_sections(
            TaskFilter::Active,
            vec![active],
            pinned,
            &HashSet::new(),
        );
        assert_eq!(
            result
                .active_items
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["active"]
        );
        assert_eq!(
            result
                .pinned_items
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["pinned"]
        );
        assert_eq!(result.excluded_from_main.len(), 2);
        assert!(result.excluded_from_main.contains("active"));
        assert!(result.excluded_from_main.contains("pinned"));
    }

    #[test]
    fn active_pinned_item_temporarily_moves_to_tier_one() {
        let mut pinned = item("task", "2026-12-11T10:00:00Z");
        pinned.pinned = true;
        let running = HashSet::from(["task".to_string()]);
        let active = build_active_float_items(
            &running,
            &HashSet::new(),
            [],
            &HashSet::new(),
            &HashSet::new(),
            |_| Some(pinned.clone()),
        );
        let result = plan_sidebar_top_sections(
            TaskFilter::Active,
            active,
            vec![pinned],
            &HashSet::new(),
        );
        assert_eq!(result.active_items.len(), 1);
        assert!(result.pinned_items.is_empty());
    }

    #[test]
    fn finished_unread_session_stays_at_top_until_read() {
        let mut task = item("task", "2026-12-11T10:00:00Z");
        task.unread = true;
        let mut running = HashSet::from([task.id.clone()]);
        let empty = HashSet::new();
        let sections = |task: &SessionListItem, running: &HashSet<String>| {
            let active = build_active_float_items(
                running,
                &empty,
                [task, task], // The preview and unread query can both include this session.
                &empty,
                &empty,
                |_| Some(task.clone()),
            );
            let pins = if task.pinned {
                vec![task.clone()]
            } else {
                vec![]
            };
            plan_sidebar_top_sections(TaskFilter::Active, active, pins, &empty)
        };
        assert_eq!(sections(&task, &running).active_items.len(), 1);
        running.clear();
        let finished = sections(&task, &running);
        assert_eq!(finished.active_items.len(), 1);
        assert!(finished.active_items[0].unread);
        assert!(finished.excluded_from_main.contains(&task.id));

        task.unread = false;
        let read = sections(&task, &running);
        assert!(read.active_items.is_empty());
        assert!(!read.excluded_from_main.contains(&task.id));

        task.pinned = true;
        task.unread = true;
        let pinned = sections(&task, &running);
        assert_eq!(pinned.active_items.len(), 1);
        assert!(pinned.pinned_items.is_empty());
        task.unread = false;
        assert_eq!(sections(&task, &running).pinned_items.len(), 1);
    }

    #[test]
    fn unread_follows_pending_and_running_and_respects_visibility() {
        let running = HashSet::from(["running".to_string()]);
        let pending = HashSet::from(["pending".to_string()]);
        let mut candidates = ["unread", "archived", "deleting", "suppressed", "running"]
            .map(|id| item(id, "2026-12-11T10:00:00Z"));
        for task in &mut candidates {
            task.unread = true;
            task.archived = task.id == "archived";
        }
        candidates[4].updated_at = "2026-12-11T09:00:00Z".to_string();
        let active = build_active_float_items(
            &running,
            &pending,
            &candidates,
            &HashSet::from(["deleting".to_string()]),
            &HashSet::from(["suppressed".to_string()]),
            |_| None,
        );
        assert_eq!(
            active
                .iter()
                .map(|task| task.id.as_str())
                .collect::<Vec<_>>(),
            ["pending", "running", "unread"]
        );
        for filter in [TaskFilter::Unread, TaskFilter::Archived] {
            let sections =
                plan_sidebar_top_sections(filter, active.clone(), vec![], &HashSet::new());
            assert!(sections.active_items.is_empty());
            assert!(sections.excluded_from_main.is_empty());
        }
    }

    #[test]
    fn project_sort_uses_pinning_and_latest_session_activity() {
        let mut projects = [
            ProjectOrderInput {
                id: "older-pinned",
                name: "Zed",
                updated_at: "2026-01-01T00:00:00Z",
                latest_session_ts: Some(1),
                pinned: true,
            },
            ProjectOrderInput {
                id: "recent",
                name: "Beta",
                updated_at: "2026-01-01T00:00:00Z",
                latest_session_ts: Some(300),
                pinned: false,
            },
            ProjectOrderInput {
                id: "pinned-active",
                name: "Alpha",
                updated_at: "2026-01-01T00:00:00Z",
                latest_session_ts: Some(200),
                pinned: true,
            },
        ];
        sort_projects(&mut projects);
        assert_eq!(
            projects
                .iter()
                .map(|project| project.id)
                .collect::<Vec<_>>(),
            ["pinned-active", "older-pinned", "recent"]
        );
    }

    #[test]
    fn empty_projects_stay_visible_only_for_active_filter() {
        assert!(should_show_project_group(TaskFilter::Active, false, 0));
        assert!(!should_show_project_group(TaskFilter::Unread, false, 0));
        assert!(should_show_project_group(TaskFilter::Unread, true, 0));
        assert!(should_show_project_group(TaskFilter::Unread, false, 1));
    }

    #[test]
    fn pinned_query_matches_top_section_policy() {
        assert_eq!(main_list_pinned_filter(TaskFilter::Active), Some(false));
        assert_eq!(main_list_pinned_filter(TaskFilter::Unread), Some(false));
        assert_eq!(main_list_pinned_filter(TaskFilter::Archived), None);
    }

    #[test]
    fn active_float_excludes_suppressed_archived_sessions() {
        let running = HashSet::from(["visible".to_string(), "archived".to_string()]);
        let suppressed = HashSet::from(["archived".to_string()]);
        let active = build_active_float_items(
            &running,
            &HashSet::new(),
            [],
            &HashSet::new(),
            &suppressed,
            |id| Some(item(id, "2026-12-11T10:00:00Z")),
        );
        assert_eq!(
            active.iter().map(|item| item.id.as_str()).collect::<Vec<_>>(),
            ["visible"]
        );
    }

    #[test]
    fn incremental_controls_expand_step_by_step_and_collapse_cleanly() {
        // Initial page with more items on server
        assert_eq!(
            task_list_controls(6, true, 6, 6),
            TaskListControls {
                visible_count: 6,
                can_show_more: true,
                can_collapse: false,
            }
        );
        // After clicking "查看更多" once: 12 items loaded, still more on server
        assert_eq!(
            task_list_controls(12, true, 6, 12),
            TaskListControls {
                visible_count: 12,
                can_show_more: true,
                can_collapse: true,
            }
        );
        // Reached the end (16 total items, visible_limit 18)
        assert_eq!(
            task_list_controls(16, false, 6, 18),
            TaskListControls {
                visible_count: 16,
                can_show_more: false,
                can_collapse: true,
            }
        );
        // Collapsed back to 6 while 16 remain cached
        assert_eq!(
            task_list_controls(16, false, 6, 6),
            TaskListControls {
                visible_count: 6,
                can_show_more: true,
                can_collapse: false,
            }
        );
        // Next click reveals 12 from cache without needing server cursor
        assert_eq!(
            task_list_controls(16, false, 6, next_project_visible_limit(6)),
            TaskListControls {
                visible_count: 12,
                can_show_more: true,
                can_collapse: true,
            }
        );
        // Small project never shows controls
        assert_eq!(
            task_list_controls(5, false, 6, 6),
            TaskListControls {
                visible_count: 5,
                can_show_more: false,
                can_collapse: false,
            }
        );
    }

    #[test]
    fn global_items_truncate_to_visible_limit() {
        let raw_global: Vec<_> = (0..35)
            .map(|idx| item(&format!("s-{idx:02}"), "2026-12-11T08:00:00Z"))
            .collect();
        let (items, total) = select_global_items(&raw_global, &HashSet::new(), &HashSet::new(), 20);
        assert_eq!(total, 35);
        assert_eq!(items.len(), 20);

        let (expanded, total) =
            select_global_items(&raw_global, &HashSet::new(), &HashSet::new(), 40);
        assert_eq!(total, 35);
        assert_eq!(expanded.len(), 35);
    }
}
