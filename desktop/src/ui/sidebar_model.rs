use crate::api::types::{
    FLAT_TASK_PREVIEW_LIMIT, GROUPED_GLOBAL_PREVIEW_LIMIT, SessionListItem,
};
use crate::ui::preferences::{ProjectSortOrder, SidebarGroupBy};
use std::collections::HashSet;

pub const SECTION_ACTIVE: &str = "section:active";
pub const SECTION_PINNED: &str = "section:pinned";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskFilter {
    Active,
    Unread,
    Pinned,
    Archived,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TaskListScope {
    Global,
    Search,
    Pinned,
    Project(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeBucket {
    Today,
    Yesterday,
    Last7Days,
    Last30Days,
    Older,
}

impl TimeBucket {
    pub fn section_key(self) -> &'static str {
        match self {
            Self::Today => "time:today",
            Self::Yesterday => "time:yesterday",
            Self::Last7Days => "time:7d",
            Self::Last30Days => "time:30d",
            Self::Older => "time:older",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Today => "今天",
            Self::Yesterday => "昨天",
            Self::Last7Days => "近 7 天",
            Self::Last30Days => "近 30 天",
            Self::Older => "更早",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusBucket {
    WaitingAnswer,
    Running,
    Unread,
    Recent,
}

impl StatusBucket {
    pub fn section_key(self) -> &'static str {
        match self {
            Self::WaitingAnswer => "status:waiting",
            Self::Running => "status:running",
            Self::Unread => "status:unread",
            Self::Recent => "status:recent",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::WaitingAnswer => "待回复",
            Self::Running => "运行中",
            Self::Unread => "未读",
            Self::Recent => "最近活动",
        }
    }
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

#[cfg(unix)]
#[repr(C)]
struct RawTm {
    tm_sec: std::ffi::c_int,
    tm_min: std::ffi::c_int,
    tm_hour: std::ffi::c_int,
    tm_mday: std::ffi::c_int,
    tm_mon: std::ffi::c_int,
    tm_year: std::ffi::c_int,
    tm_wday: std::ffi::c_int,
    tm_yday: std::ffi::c_int,
    tm_isdst: std::ffi::c_int,
    tm_gmtoff: std::ffi::c_long,
    tm_zone: *const std::ffi::c_char,
}

#[cfg(unix)]
unsafe extern "C" {
    fn localtime_r(timep: *const i64, result: *mut RawTm) -> *mut RawTm;
}

#[cfg(windows)]
#[repr(C)]
struct RawTm {
    tm_sec: std::ffi::c_int,
    tm_min: std::ffi::c_int,
    tm_hour: std::ffi::c_int,
    tm_mday: std::ffi::c_int,
    tm_mon: std::ffi::c_int,
    tm_year: std::ffi::c_int,
    tm_wday: std::ffi::c_int,
    tm_yday: std::ffi::c_int,
    tm_isdst: std::ffi::c_int,
}

#[cfg(windows)]
unsafe extern "C" {
    fn _localtime64_s(result: *mut RawTm, timep: *const i64) -> std::ffi::c_int;
}

#[cfg(any(unix, windows))]
pub fn local_civil_day(unix_secs: i64) -> i64 {
    let mut result = std::mem::MaybeUninit::<RawTm>::uninit();
    #[cfg(unix)]
    let ok = unsafe { !localtime_r(&unix_secs, result.as_mut_ptr()).is_null() };
    #[cfg(windows)]
    let ok = unsafe { _localtime64_s(result.as_mut_ptr(), &unix_secs) == 0 };
    if ok {
        let result = unsafe { result.assume_init() };
        days_from_civil(
            i64::from(result.tm_year) + 1900,
            (result.tm_mon + 1) as u32,
            result.tm_mday as u32,
        )
    } else {
        unix_secs.div_euclid(86_400)
    }
}

#[cfg(not(any(unix, windows)))]
pub fn local_civil_day(unix_secs: i64) -> i64 {
    unix_secs.div_euclid(86_400)
}

pub fn time_bucket_for_local_days(today_day: i64, item_day: i64) -> TimeBucket {
    match today_day - item_day {
        delta if delta <= 0 => TimeBucket::Today,
        1 => TimeBucket::Yesterday,
        delta if delta < 7 => TimeBucket::Last7Days,
        delta if delta < 30 => TimeBucket::Last30Days,
        _ => TimeBucket::Older,
    }
}

fn item_timestamp(item: &SessionListItem) -> i64 {
    parse_rfc3339_unix_secs(&item.updated_at)
        .map(|value| value.0)
        .unwrap_or(i64::MIN)
}

pub fn build_active_float_items(
    running_sessions: &HashSet<String>,
    pending_questions: &HashSet<String>,
    deleting_sessions: &HashSet<String>,
    suppressed_sessions: &HashSet<String>,
    lookup: impl Fn(&str) -> Option<SessionListItem>,
) -> Vec<SessionListItem> {
    let mut ids: HashSet<_> = running_sessions.union(pending_questions).cloned().collect();
    ids.retain(|id| {
        !deleting_sessions.contains(id) && !suppressed_sessions.contains(id)
    });
    let mut items: Vec<_> = ids
        .into_iter()
        .filter_map(|id| {
            let item = lookup(&id).unwrap_or_else(|| SessionListItem {
                project_id: String::new(),
                id,
                title: "后台任务…".to_string(),
                source: String::new(),
                model: String::new(),
                updated_at: String::new(),
                unread: false,
                pinned: false,
                archived: false,
            });
            (!item.archived).then_some(item)
        })
        .collect();
    items.sort_by(|left, right| {
        pending_questions
            .contains(&right.id)
            .cmp(&pending_questions.contains(&left.id))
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

#[allow(clippy::too_many_arguments)]
pub fn plan_sidebar_top_sections(
    group_by: SidebarGroupBy,
    task_filter: TaskFilter,
    show_pinned_section: bool,
    float_active_tasks: bool,
    active_candidates: Vec<SessionListItem>,
    pinned_candidates: Vec<SessionListItem>,
    deleting_sessions: &HashSet<String>,
) -> SidebarTopSections {
    let status_active_ids: HashSet<_> =
        if group_by == SidebarGroupBy::Status && task_filter == TaskFilter::Active {
            active_candidates
                .iter()
                .map(|item| item.id.clone())
                .collect()
        } else {
            HashSet::new()
        };
    let active_items = if float_active_tasks
        && task_filter == TaskFilter::Active
        && group_by != SidebarGroupBy::Status
    {
        active_candidates
            .into_iter()
            .filter(|item| !deleting_sessions.contains(&item.id))
            .collect()
    } else {
        Vec::new()
    };
    let mut excluded_from_main: HashSet<_> =
        active_items.iter().map(|item| item.id.clone()).collect();
    let pinned_items =
        if show_pinned_section && matches!(task_filter, TaskFilter::Active | TaskFilter::Unread) {
            pinned_candidates
                .into_iter()
                .filter(|item| {
                    !deleting_sessions.contains(&item.id)
                        && !excluded_from_main.contains(&item.id)
                        && !status_active_ids.contains(&item.id)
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

pub fn global_preview_limit(group_by: SidebarGroupBy) -> usize {
    match group_by {
        SidebarGroupBy::Flat => FLAT_TASK_PREVIEW_LIMIT,
        SidebarGroupBy::Time | SidebarGroupBy::Status => GROUPED_GLOBAL_PREVIEW_LIMIT,
        SidebarGroupBy::Project => FLAT_TASK_PREVIEW_LIMIT,
    }
}

pub fn should_show_global_list_toggle(
    filtered_total: usize,
    has_next_page: bool,
    show_all: bool,
    group_by: SidebarGroupBy,
) -> bool {
    show_all || has_next_page || filtered_total > global_preview_limit(group_by)
}

#[allow(clippy::too_many_arguments)]
pub fn select_global_items(
    group_by: SidebarGroupBy,
    task_filter: TaskFilter,
    raw_global: &[SessionListItem],
    active_candidates: &[SessionListItem],
    deleting_sessions: &HashSet<String>,
    excluded_from_main: &HashSet<String>,
    suppressed_active_sessions: &HashSet<String>,
    show_all: bool,
) -> (Vec<SessionListItem>, usize) {
    let mut items: Vec<SessionListItem> = raw_global
        .iter()
        .filter(|item| {
            !deleting_sessions.contains(&item.id) && !excluded_from_main.contains(&item.id)
        })
        .cloned()
        .collect();
    let base_filtered_total = items.len();
    if !show_all {
        items.truncate(global_preview_limit(group_by));
    }
    if group_by == SidebarGroupBy::Status && task_filter == TaskFilter::Active {
        let mut seen: HashSet<_> = items.iter().map(|item| item.id.clone()).collect();
        items.extend(
            active_candidates
                .iter()
                .filter(|item| {
                    !item.archived
                        && !deleting_sessions.contains(&item.id)
                        && !suppressed_active_sessions.contains(&item.id)
                        && seen.insert(item.id.clone())
                })
                .cloned(),
        );
    }
    (items, base_filtered_total)
}

pub fn main_list_pinned_filter(task_filter: TaskFilter, show_pinned_section: bool) -> Option<bool> {
    match task_filter {
        TaskFilter::Pinned => Some(true),
        TaskFilter::Archived => None,
        TaskFilter::Active | TaskFilter::Unread => show_pinned_section.then_some(false),
    }
}

pub struct ProjectOrderInput<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub updated_at: &'a str,
    pub latest_session_ts: Option<i64>,
    pub pinned: bool,
}

pub fn sort_projects(entries: &mut [ProjectOrderInput<'_>], order: ProjectSortOrder) {
    entries.sort_by(|left, right| {
        right.pinned.cmp(&left.pinned).then_with(|| match order {
            ProjectSortOrder::RecentActivity => {
                let timestamp = |entry: &ProjectOrderInput<'_>| {
                    entry.latest_session_ts.unwrap_or_else(|| {
                        parse_rfc3339_unix_secs(entry.updated_at)
                            .map(|value| value.0)
                            .unwrap_or(0)
                    })
                };
                timestamp(right)
                    .cmp(&timestamp(left))
                    .then_with(|| right.id.is_empty().cmp(&left.id.is_empty()))
                    .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
                    .then_with(|| left.id.cmp(right.id))
            }
            ProjectSortOrder::NameAsc => right
                .id
                .is_empty()
                .cmp(&left.id.is_empty())
                .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
                .then_with(|| left.id.cmp(right.id)),
        })
    });
}

pub fn should_show_project_group(
    task_filter: TaskFilter,
    hide_empty_projects: bool,
    is_loading: bool,
    visible_session_count: usize,
) -> bool {
    task_filter == TaskFilter::Active
        || !hide_empty_projects
        || is_loading
        || visible_session_count > 0
}

pub fn group_sessions_by_time<'a>(
    sessions: &[&'a SessionListItem],
    today_local_day: i64,
) -> Vec<(TimeBucket, Vec<&'a SessionListItem>)> {
    let mut groups = [
        (TimeBucket::Today, Vec::new()),
        (TimeBucket::Yesterday, Vec::new()),
        (TimeBucket::Last7Days, Vec::new()),
        (TimeBucket::Last30Days, Vec::new()),
        (TimeBucket::Older, Vec::new()),
    ];
    for item in sessions {
        let bucket = parse_rfc3339_unix_secs(&item.updated_at)
            .map(|value| time_bucket_for_local_days(today_local_day, local_civil_day(value.0)))
            .unwrap_or(TimeBucket::Older);
        groups[bucket as usize].1.push(*item);
    }
    groups
        .into_iter()
        .filter_map(|(bucket, mut items)| {
            if items.is_empty() {
                None
            } else {
                items.sort_by(|left, right| {
                    item_timestamp(right)
                        .cmp(&item_timestamp(left))
                        .then_with(|| right.id.cmp(&left.id))
                });
                Some((bucket, items))
            }
        })
        .collect()
}

pub fn group_sessions_by_status<'a>(
    sessions: &[&'a SessionListItem],
    running: &HashSet<String>,
    waiting: &HashSet<String>,
) -> Vec<(StatusBucket, Vec<&'a SessionListItem>)> {
    let mut groups = [
        (StatusBucket::WaitingAnswer, Vec::new()),
        (StatusBucket::Running, Vec::new()),
        (StatusBucket::Unread, Vec::new()),
        (StatusBucket::Recent, Vec::new()),
    ];
    for item in sessions {
        let bucket = if waiting.contains(&item.id) {
            StatusBucket::WaitingAnswer
        } else if running.contains(&item.id) {
            StatusBucket::Running
        } else if item.unread {
            StatusBucket::Unread
        } else {
            StatusBucket::Recent
        };
        groups[bucket as usize].1.push(*item);
    }
    groups
        .into_iter()
        .filter_map(|(bucket, mut items)| {
            if items.is_empty() {
                None
            } else {
                items.sort_by(|left, right| {
                    item_timestamp(right)
                        .cmp(&item_timestamp(left))
                        .then_with(|| right.id.cmp(&left.id))
                });
                Some((bucket, items))
            }
        })
        .collect()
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
    fn time_buckets_cover_all_boundaries() {
        let today = 100;
        assert_eq!(time_bucket_for_local_days(today, 101), TimeBucket::Today);
        assert_eq!(time_bucket_for_local_days(today, 100), TimeBucket::Today);
        assert_eq!(time_bucket_for_local_days(today, 99), TimeBucket::Yesterday);
        assert_eq!(time_bucket_for_local_days(today, 98), TimeBucket::Last7Days);
        assert_eq!(time_bucket_for_local_days(today, 94), TimeBucket::Last7Days);
        assert_eq!(
            time_bucket_for_local_days(today, 93),
            TimeBucket::Last30Days
        );
        assert_eq!(
            time_bucket_for_local_days(today, 71),
            TimeBucket::Last30Days
        );
        assert_eq!(time_bucket_for_local_days(today, 70), TimeBucket::Older);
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
            SidebarGroupBy::Project,
            TaskFilter::Active,
            true,
            true,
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
            &HashSet::new(),
            &HashSet::new(),
            |_| Some(pinned.clone()),
        );
        let result = plan_sidebar_top_sections(
            SidebarGroupBy::Project,
            TaskFilter::Active,
            true,
            true,
            active,
            vec![pinned],
            &HashSet::new(),
        );
        assert_eq!(result.active_items.len(), 1);
        assert!(result.pinned_items.is_empty());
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
        sort_projects(&mut projects, ProjectSortOrder::RecentActivity);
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
        assert!(should_show_project_group(
            TaskFilter::Active,
            true,
            false,
            0
        ));
        assert!(!should_show_project_group(
            TaskFilter::Unread,
            true,
            false,
            0
        ));
        assert!(should_show_project_group(TaskFilter::Unread, true, true, 0));
        assert!(should_show_project_group(
            TaskFilter::Unread,
            true,
            false,
            1
        ));
    }

    #[test]
    fn status_grouping_applies_priority_once() {
        let waiting_item = item("waiting", "2026-12-11T08:00:00Z");
        let running_item = item("running", "2026-12-11T07:00:00Z");
        let mut unread_item = item("unread", "2026-12-11T06:00:00Z");
        unread_item.unread = true;
        let recent_item = item("recent", "2026-12-11T05:00:00Z");
        let sessions = [&waiting_item, &running_item, &unread_item, &recent_item];
        let running = HashSet::from(["waiting".to_string(), "running".to_string()]);
        let waiting = HashSet::from(["waiting".to_string()]);
        let groups = group_sessions_by_status(&sessions, &running, &waiting);
        assert_eq!(
            groups
                .iter()
                .map(|(bucket, items)| (*bucket, items[0].id.as_str()))
                .collect::<Vec<_>>(),
            [
                (StatusBucket::WaitingAnswer, "waiting"),
                (StatusBucket::Running, "running"),
                (StatusBucket::Unread, "unread"),
                (StatusBucket::Recent, "recent"),
            ]
        );
    }

    #[test]
    fn pinned_query_matches_top_section_policy() {
        assert_eq!(
            main_list_pinned_filter(TaskFilter::Active, true),
            Some(false)
        );
        assert_eq!(main_list_pinned_filter(TaskFilter::Unread, false), None);
        assert_eq!(
            main_list_pinned_filter(TaskFilter::Pinned, true),
            Some(true)
        );
        assert_eq!(main_list_pinned_filter(TaskFilter::Archived, true), None);
    }

    #[test]
    fn status_mode_moves_active_pinned_items_out_of_tier_two() {
        let mut active_pinned = item("active-pinned", "2026-12-11T10:00:00Z");
        active_pinned.pinned = true;
        let result = plan_sidebar_top_sections(
            SidebarGroupBy::Status,
            TaskFilter::Active,
            true,
            true,
            vec![active_pinned.clone()],
            vec![active_pinned],
            &HashSet::new(),
        );
        assert!(result.active_items.is_empty());
        assert!(result.pinned_items.is_empty());
        assert!(!result.excluded_from_main.contains("active-pinned"));
    }

    #[test]
    fn active_float_excludes_suppressed_archived_sessions() {
        let running = HashSet::from(["visible".to_string(), "archived".to_string()]);
        let suppressed = HashSet::from(["archived".to_string()]);
        let active = build_active_float_items(
            &running,
            &HashSet::new(),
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
    fn global_toggle_survives_expand_and_collapse_cycle() {
        assert_eq!(global_preview_limit(SidebarGroupBy::Flat), 20);
        assert_eq!(global_preview_limit(SidebarGroupBy::Time), 50);
        assert!(should_show_global_list_toggle(
            20,
            true,
            false,
            SidebarGroupBy::Flat
        ));
        assert!(should_show_global_list_toggle(
            26,
            false,
            false,
            SidebarGroupBy::Flat
        ));
        assert!(should_show_global_list_toggle(
            26,
            false,
            true,
            SidebarGroupBy::Flat
        ));
        assert!(!should_show_global_list_toggle(
            20,
            false,
            false,
            SidebarGroupBy::Flat
        ));
    }

    #[test]
    fn status_mode_retains_active_pinned_items_when_global_page_is_full() {
        let raw_global: Vec<_> = (0..50)
            .map(|idx| item(&format!("s-{idx:02}"), "2026-12-11T08:00:00Z"))
            .collect();
        let mut active_pinned = item("pinned-running", "2026-12-11T10:00:00Z");
        active_pinned.pinned = true;
        let (items, base_total) = select_global_items(
            SidebarGroupBy::Status,
            TaskFilter::Active,
            &raw_global,
            std::slice::from_ref(&active_pinned),
            &HashSet::new(),
            &HashSet::new(),
            &HashSet::new(),
            false,
        );
        assert_eq!(base_total, 50);
        assert_eq!(items.len(), 51);
        assert!(items.iter().any(|entry| entry.id == "pinned-running"));
        assert!(!should_show_global_list_toggle(
            base_total,
            false,
            false,
            SidebarGroupBy::Status
        ));
    }
}
