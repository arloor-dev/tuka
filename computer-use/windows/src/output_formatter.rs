use crate::models::{
    ActionResult, AxNode, DoctorResult, ErrorResponse, ExecutionMode, RunningAppInfo, ScreenshotResult,
    SnapshotFormatOptions, SnapshotResult, WindowInfo,
};
use std::borrow::Cow;
use std::collections::HashMap;

pub fn format_doctor(result: &DoctorResult) -> String {
    let status = if result.ok { "ok" } else { "fail" };
    let mut lines = vec![format!(
        "{status} doctor | {} | screenRecording={} accessibility={} elevated={}",
        result.os_version, result.screen_recording, result.accessibility, result.is_elevated
    )];
    if result.screen_locked {
        lines[0].push_str(" | screenLocked=true");
    }
    lines.extend(result.hints.iter().map(|hint| format!("- {hint}")));
    lines.join("\n")
}

pub fn format_windows(windows: &[WindowInfo], windowless_apps: &[RunningAppInfo]) -> String {
    let suffix = if windows.len() == 1 { "" } else { "s" };
    let mut lines = vec![format!("# {} window{suffix}", windows.len())];
    if !windowless_apps.is_empty() {
        lines[0].push_str(&format!(" | {} running app(s) without visible windows", windowless_apps.len()));
    }
    for window in windows {
        let mut parts = vec![
            format!("wid={}", window.window_id),
            format!("pid={}", window.pid),
            quote(&window.app_name),
        ];
        if !window.bundle_id.is_empty() {
            parts.push(format!("({})", window.bundle_id));
        }
        if !window.title.is_empty() && window.title != window.app_name {
            parts.push(format!("title={}", quote(&window.title)));
        }
        let bounds = &window.bounds;
        parts.push(format!(
            "{}x{}@{},{}",
            bounds.w.round() as i64,
            bounds.h.round() as i64,
            bounds.x.round() as i64,
            bounds.y.round() as i64
        ));
        if window.is_frontmost {
            parts.push("[front]".into());
        }
        if window.is_minimized {
            parts.push("[minimized]".into());
        }
        if window.is_hidden {
            parts.push("[hidden]".into());
        }
        if !window.is_on_screen && !window.is_minimized && !window.is_hidden {
            parts.push(if window.is_other_desktop { "[other-desktop]" } else { "[offscreen]" }.into());
        }
        lines.push(parts.join(" "));
    }
    for app in windowless_apps {
        let tray = if app.is_tray { " [tray]" } else { "" };
        let hidden = if app.is_hidden { " [hidden]" } else { "" };
        lines.push(format!("pid={} {} ({}){tray}{hidden} [no-window]", app.pid, quote(&app.name), app.bundle_id));
    }
    lines.join("\n")
}

pub fn format_snapshot(snapshot: &SnapshotResult, options: &SnapshotFormatOptions) -> String {
    let query = options
        .query
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty());
    let needle = query.map(str::to_lowercase);
    let query = query.zip(needle.as_deref());
    let window = &snapshot.window;
    let mut header = format!("# wid={} {}", window.window_id, window.app_name);
    if !window.title.is_empty() && window.title != window.app_name {
        header.push(' ');
        header.push_str(&quote(&window.title));
    }
    header.push_str(&format!(
        " {}x{} | nodes={}",
        window.bounds.w.round() as i64,
        window.bounds.h.round() as i64,
        snapshot.node_count
    ));
    if snapshot.truncated {
        header.push_str(" (truncated)");
    }

    if let Some(previous) = &options.previous {
        if let Some(diff) =
            format_snapshot_diff(snapshot, previous, &header, options.with_bounds, query)
        {
            return diff;
        }
        header.push_str(" | diff fallback (full snapshot)");
    }

    let mut lines = vec![header];
    if let Some((raw, needle)) = query {
        lines.extend(
            snapshot
                .nodes
                .iter()
                .filter(|node| matches_query(node, needle))
                .map(|node| format_node(node, options.with_bounds, false)),
        );
        let matched = lines.len() - 1;
        lines[0].push_str(&format!(
            " | matched={matched}/{} query={}",
            snapshot.node_count,
            quote(raw)
        ));
    } else {
        lines.extend(
            snapshot
                .nodes
                .iter()
                .map(|node| format_node(node, options.with_bounds, true)),
        );
    }
    append_note(&mut lines, snapshot);
    lines.join("\n")
}

pub fn format_screenshot(result: &ScreenshotResult) -> String {
    let logical_w = result.window.bounds.w.round().max(0.0) as i64;
    let logical_h = result.window.bounds.h.round().max(0.0) as i64;
    let mut line = format!(
        "ok screenshot wid={} {}x{} logical={logical_w}x{logical_h} method={} path={}",
        result.window.window_id, result.width, result.height, result.capture_method, result.path
    );
    if result.annotated {
        line.push_str(&format!(" annotated=true nodes={}", result.node_count));
    }
    if result.grid {
        line.push_str(" grid=true");
    }
    line
}

pub fn format_action(result: &ActionResult) -> String {
    let status = if result.ok { "ok" } else { "fail" };
    let mode = match result.mode {
        ExecutionMode::Ax => "ax",
        ExecutionMode::PidEvent => "pid_event",
        ExecutionMode::Activated => "activated",
    };
    let mut line = format!(
        "{status} {} [{mode}] wid={}: {}",
        result.action,
        result.window.window_id,
        sanitize(&result.detail)
    );
    if result.restored_focus {
        line.push_str(" | restoredFocus=true");
    } else if let Some(pid) = result.previous_pid {
        line.push_str(&format!(" | previousPid={pid}"));
    }
    if let Some(path) = result
        .screenshot_path
        .as_deref()
        .filter(|path| !path.is_empty())
    {
        line.push_str(" | screenshot=");
        line.push_str(path);
    }
    line
}

pub fn format_error(result: &ErrorResponse) -> String {
    format!("error [{}]: {}", result.code, sanitize(&result.error))
}

// UIA supplies a localized control type as the subrole. The canonical role
// already conveys its meaning, and keeps the compact output locale-independent.
pub(crate) fn short_role<'a>(role: &'a str, _subrole: Option<&str>) -> Cow<'a, str> {
    let role = match role {
        "Button" => "button",
        "SplitButton" => "splitbutton",
        "TextField" => "textfield",
        "TextArea" => "textarea",
        "CheckBox" => "checkbox",
        "RadioButton" => "radio",
        "ComboBox" => "combobox",
        "ListItem" => "listitem",
        "MenuItem" => "menuitem",
        "Tab" => "tab",
        "Link" => "link",
        "Slider" => "slider",
        "Spinner" => "stepper",
        "TreeItem" => "treeitem",
        "DataItem" => "row",
        "Heading" => "heading",
        "StaticText" => "text",
        "" => "node",
        other => return Cow::Owned(other.to_lowercase()),
    };
    Cow::Borrowed(role)
}

fn sanitize(text: &str) -> String {
    text.replace("\r\n", " ")
        .replace(['\r', '\n', '\t'], " ")
        .trim()
        .to_string()
}

fn quote(text: &str) -> String {
    let escaped = sanitize(text).replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn append_note(lines: &mut Vec<String>, snapshot: &SnapshotResult) {
    if let Some(note) = snapshot.note.as_deref().filter(|note| !note.is_empty()) {
        lines.push(format!("# note: {}", sanitize(note)));
    }
}

fn matches_query(node: &AxNode, needle: &str) -> bool {
    short_role(&node.role, node.subrole.as_deref()).contains(needle)
        || [
            Some(node.node_ref.as_str()),
            Some(node.role.as_str()),
            node.title.as_deref(),
            node.description.as_deref(),
            node.value.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(|field| field.to_lowercase().contains(needle))
}

fn format_node(node: &AxNode, with_bounds: bool, indent: bool) -> String {
    let prefix = if indent {
        "  ".repeat(node.depth.min(4))
    } else {
        String::new()
    };
    let role = short_role(&node.role, node.subrole.as_deref());
    let [title, desc, value] = [&node.title, &node.description, &node.value].map(|text| {
        text.as_deref()
            .map(sanitize)
            .filter(|text| !text.is_empty())
    });

    let is_text = matches!(node.role.as_str(), "StaticText" | "Heading");
    let primary = if is_text {
        title.as_ref().or(value.as_ref()).or(desc.as_ref())
    } else {
        title.as_ref().or(desc.as_ref())
    };

    let mut line = format!("{prefix}{} {role}", node.node_ref);
    if let Some(label) = primary {
        line.push(' ');
        line.push_str(&quote(label));
    }
    if let Some(desc) = desc.as_ref().filter(|desc| Some(*desc) != primary) {
        line.push_str(&format!(" desc={}", quote(desc)));
    }
    if let Some(value) = value
        .as_ref()
        .filter(|value| Some(*value) != primary && Some(*value) != desc.as_ref())
    {
        line.push_str(&format!(" val={}", quote(value)));
    }
    if !node.enabled {
        line.push_str(" [disabled]");
    }
    if node.focused {
        line.push_str(" [focused]");
    }
    if with_bounds {
        let frame = &node.frame;
        line.push_str(&format!(
            " [{},{} {}x{}]",
            frame.x.round() as i64,
            frame.y.round() as i64,
            frame.w.round() as i64,
            frame.h.round() as i64
        ));
    }
    line
}

fn semantic_key(node: &AxNode) -> (&str, &str, &str, &str) {
    (
        &node.role,
        node.subrole.as_deref().unwrap_or_default(),
        node.title.as_deref().unwrap_or_default(),
        node.description.as_deref().unwrap_or_default(),
    )
}

fn format_snapshot_diff(
    current: &SnapshotResult,
    previous: &SnapshotResult,
    base_header: &str,
    with_bounds: bool,
    query: Option<(&str, &str)>,
) -> Option<String> {
    if current.window.window_id != previous.window.window_id
        || current.window.pid != previous.window.pid
        || current.truncated
        || previous.truncated
    {
        return None;
    }

    let curr = &current.nodes;
    let prev = &previous.nodes;
    let mut matched_prev = vec![None; curr.len()];
    let mut used_prev = vec![false; prev.len()];

    // Prefer stable structural positions, excluding nodes with no stored path.
    let mut by_path: HashMap<_, Vec<usize>> = HashMap::new();
    for (pi, node) in prev
        .iter()
        .enumerate()
        .filter(|(_, node)| !node.ax_path.is_empty())
    {
        by_path
            .entry((node.role.as_str(), node.ax_path.as_slice()))
            .or_default()
            .push(pi);
    }
    for (ci, node) in curr
        .iter()
        .enumerate()
        .filter(|(_, node)| !node.ax_path.is_empty())
    {
        if let Some(pi) = by_path
            .get(&(node.role.as_str(), node.ax_path.as_slice()))
            .and_then(|indices| indices.iter().copied().find(|&pi| !used_prev[pi]))
        {
            matched_prev[ci] = Some(pi);
            used_prev[pi] = true;
        }
    }

    // Pair the remaining nodes by semantic identity and nearest origin.
    let mut by_semantic: HashMap<_, Vec<usize>> = HashMap::new();
    for (pi, node) in prev.iter().enumerate().filter(|(pi, _)| !used_prev[*pi]) {
        by_semantic.entry(semantic_key(node)).or_default().push(pi);
    }
    for (node, matched) in curr
        .iter()
        .zip(&mut matched_prev)
        .filter(|(_, matched)| matched.is_none())
    {
        if let Some(indices) = by_semantic.get(&semantic_key(node)) {
            let mut best_dist = f64::INFINITY;
            for pi in indices.iter().copied().filter(|&pi| !used_prev[pi]) {
                let frame = &prev[pi].frame;
                let dist = (node.frame.x - frame.x).abs() + (node.frame.y - frame.y).abs();
                if dist < best_dist {
                    best_dist = dist;
                    *matched = Some(pi);
                }
            }
            if let Some(pi) = *matched {
                used_prev[pi] = true;
            }
        }
    }

    let shifted_count = curr
        .iter()
        .zip(&matched_prev)
        .filter(|(node, matched)| matched.is_some_and(|pi| node.node_ref != prev[pi].node_ref))
        .count();
    if !curr.is_empty() && shifted_count > 5.max(curr.len() / 3) {
        return None;
    }

    let visible = |node: &AxNode| query.is_none_or(|(_, needle)| matches_query(node, needle));
    let mut visible_prev = vec![false; prev.len()];
    let mut added = Vec::new();
    let mut modified = Vec::new();
    let mut removed = Vec::new();
    for (node, matched) in curr
        .iter()
        .zip(matched_prev)
        .filter(|(node, _)| visible(node))
    {
        if let Some(pi) = matched.filter(|&pi| visible(&prev[pi])) {
            visible_prev[pi] = true;
            let old = &prev[pi];
            let content_changed = node.title != old.title
                || node.description != old.description
                || node.value != old.value
                || node.enabled != old.enabled
                || node.focused != old.focused
                || node.role != old.role
                || node.subrole != old.subrole
                || (with_bounds && node.frame != old.frame);
            let ref_changed = node.node_ref != old.node_ref;
            if content_changed || ref_changed {
                let mut line = format!("~ {}", format_node(node, with_bounds, false));
                if ref_changed {
                    line.push_str(&format!(" (was {})", old.node_ref));
                }
                modified.push(line);
            }
        } else {
            added.push(format!("+ {}", format_node(node, with_bounds, false)));
        }
    }

    for (node, _) in prev
        .iter()
        .zip(visible_prev)
        .filter(|(node, seen)| !seen && visible(node))
    {
        let role = short_role(&node.role, node.subrole.as_deref());
        let mut line = format!("- {} {role}", node.node_ref);
        let label = node
            .title
            .as_deref()
            .or(node.value.as_deref())
            .or(node.description.as_deref())
            .map(sanitize)
            .filter(|label| !label.is_empty());
        if let Some(label) = label {
            line.push(' ');
            line.push_str(&quote(&label));
        }
        removed.push(line);
    }

    let mut header = base_header.to_owned();
    if let Some((raw, _)) = query {
        header.push_str(&format!(" | query={}", quote(raw)));
    }
    if added.is_empty() && modified.is_empty() && removed.is_empty() {
        header.push_str(" | diff: no changes");
    } else {
        header.push_str(&format!(
            " | diff: +{} ~{} -{}",
            added.len(),
            modified.len(),
            removed.len()
        ));
    }
    let mut lines = vec![header];
    lines.extend(modified);
    lines.extend(added);
    lines.extend(removed);
    append_note(&mut lines, current);
    Some(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::RectDTO;

    fn window() -> WindowInfo {
        WindowInfo {
            app_name: "Editor".into(),
            bounds: RectDTO::new(-12.5, 40.4, 800.5, 599.5),
            bundle_id: "editor.exe".into(),
            is_frontmost: true,
            is_hidden: false,
            is_minimized: false,
            is_on_screen: true,
            is_other_desktop: false,
            pid: 42,
            title: "Draft".into(),
            window_id: 88,
        }
    }

    fn node(id: usize, role: &str, title: &str) -> AxNode {
        AxNode {
            actions: vec!["Invoke".into()],
            ax_path: vec![id],
            depth: 0,
            description: None,
            enabled: true,
            focused: false,
            frame: RectDTO::new(-1.5, 20.4, 99.5, 28.0),
            node_ref: format!("@e{id}"),
            role: role.into(),
            subrole: None,
            title: Some(title.into()),
            value: None,
        }
    }

    fn snapshot(nodes: Vec<AxNode>) -> SnapshotResult {
        SnapshotResult {
            node_count: nodes.len(),
            nodes,
            note: None,
            truncated: false,
            window: window(),
        }
    }

    #[test]
    fn doctor_formats_status_permissions_and_hints() {
        let mut result = DoctorResult {
            accessibility: false,
            hints: vec!["First hint".into(), "Second hint".into()],
            is_elevated: true,
            ok: false,
            os_version: "Windows 11".into(),
            platform: "windows".into(),
            screen_recording: true,
            screen_locked: false,
        };
        assert_eq!(
            format_doctor(&result),
            "fail doctor | Windows 11 | screenRecording=true accessibility=false elevated=true\n- First hint\n- Second hint"
        );
        result.ok = true;
        result.accessibility = true;
        result.is_elevated = false;
        result.hints.clear();
        assert_eq!(
            format_doctor(&result),
            "ok doctor | Windows 11 | screenRecording=true accessibility=true elevated=false"
        );
        result.screen_locked = true;
        result.ok = false;
        assert_eq!(
            format_doctor(&result),
            "fail doctor | Windows 11 | screenRecording=true accessibility=true elevated=false | screenLocked=true"
        );
    }

    #[test]
    fn windows_formats_counts_quoted_labels_and_visibility() {
        let mut front = window();
        front.title = " \"Q4\"\r\nC:\\notes ".into();
        assert_eq!(format_windows(&[], &[]), "# 0 windows");
        assert_eq!(
            format_windows(std::slice::from_ref(&front), &[]),
            "# 1 window\nwid=88 pid=42 \"Editor\" (editor.exe) title=\"\\\"Q4\\\" C:\\\\notes\" 801x600@-13,40 [front]"
        );

        let mut offscreen = window();
        offscreen.window_id = 89;
        offscreen.app_name = " Notes\tApp ".into();
        offscreen.title = offscreen.app_name.clone();
        offscreen.bundle_id.clear();
        offscreen.is_frontmost = false;
        offscreen.is_on_screen = false;
        assert_eq!(
            format_windows(&[front, offscreen], &[]),
            "# 2 windows\nwid=88 pid=42 \"Editor\" (editor.exe) title=\"\\\"Q4\\\" C:\\\\notes\" 801x600@-13,40 [front]\nwid=89 pid=42 \"Notes App\" 801x600@-13,40 [offscreen]"
        );
    }

    #[test]
    fn windows_formats_hidden_minimized_and_other_desktop_without_offscreen_tag() {
        let mut offscreen = window();
        offscreen.is_on_screen = false;
        offscreen.is_frontmost = false;
        let minimized = WindowInfo { is_minimized: true, ..offscreen.clone() };
        let hidden = WindowInfo { is_hidden: true, ..offscreen.clone() };
        let other_desktop = WindowInfo { is_other_desktop: true, ..offscreen };
        let apps = [RunningAppInfo {
            pid: 99,
            name: "Tray App".into(),
            bundle_id: "tray.exe".into(),
            is_hidden: true,
            is_tray: true,
        }];
        let listing = format_windows(&[minimized, hidden, other_desktop], &apps);
        let lines: Vec<_> = listing.lines().collect();
        assert_eq!(lines[0], "# 3 windows | 1 running app(s) without visible windows");
        assert!(lines[1].ends_with(" [minimized]"));
        assert!(lines[2].ends_with(" [hidden]"));
        assert!(lines[3].ends_with(" [other-desktop]"));
        assert_eq!(lines[4], "pid=99 \"Tray App\" (tray.exe) [tray] [hidden] [no-window]");
        assert!(!listing.contains("[offscreen]"));
        assert!(format_windows(&[], &apps).starts_with("# 0 windows | 1 running app(s)"));
    }

    #[test]
    fn windows_uia_roles_use_compact_names() {
        for (role, short) in [
            ("Button", "button"),
            ("SplitButton", "splitbutton"),
            ("TextField", "textfield"),
            ("TextArea", "textarea"),
            ("CheckBox", "checkbox"),
            ("RadioButton", "radio"),
            ("ComboBox", "combobox"),
            ("ListItem", "listitem"),
            ("MenuItem", "menuitem"),
            ("Tab", "tab"),
            ("Link", "link"),
            ("Slider", "slider"),
            ("Spinner", "stepper"),
            ("TreeItem", "treeitem"),
            ("DataItem", "row"),
            ("Heading", "heading"),
            ("StaticText", "text"),
            ("CustomControl", "customcontrol"),
        ] {
            assert_eq!(short_role(role, Some("localized control type")), short);
        }
    }

    #[test]
    fn snapshot_deduplicates_labels_indents_and_shows_optional_bounds() {
        let mut button = node(1, "Button", " Save\r\nas ");
        button.description = Some("Save as".into());
        button.value = Some("Save\tas".into());
        button.depth = 1;
        button.enabled = false;
        button.focused = true;
        let mut text = node(2, "StaticText", " \r\n\t");
        text.description = Some("Document label".into());
        text.value = Some("Draft".into());
        text.depth = 8;
        let mut field = node(3, "TextField", " ");
        field.description = Some("File name".into());
        field.value = Some("draft.txt".into());
        let mut heading = node(4, "Heading", "Document");
        heading.description = Some("Title".into());
        heading.value = heading.description.clone();
        let mut result = snapshot(vec![button, text, field, heading]);
        result.note = Some(" Advisory\r\ntext\t ".into());

        assert_eq!(
            format_snapshot(&result, &SnapshotFormatOptions::default()),
            concat!(
                "# wid=88 Editor \"Draft\" 801x600 | nodes=4\n",
                "  @e1 button \"Save as\" [disabled] [focused]\n",
                "        @e2 text \"Draft\" desc=\"Document label\"\n",
                "@e3 textfield \"File name\" val=\"draft.txt\"\n",
                "@e4 heading \"Document\" desc=\"Title\"\n",
                "# note: Advisory text",
            )
        );
        result.window.title = result.window.app_name.clone();
        let options = SnapshotFormatOptions {
            with_bounds: true,
            ..Default::default()
        };
        assert_eq!(
            format_snapshot(&result, &options),
            concat!(
                "# wid=88 Editor 801x600 | nodes=4\n",
                "  @e1 button \"Save as\" [disabled] [focused] [-2,20 100x28]\n",
                "        @e2 text \"Draft\" desc=\"Document label\" [-2,20 100x28]\n",
                "@e3 textfield \"File name\" val=\"draft.txt\" [-2,20 100x28]\n",
                "@e4 heading \"Document\" desc=\"Title\" [-2,20 100x28]\n",
                "# note: Advisory text",
            )
        );
    }

    #[test]
    fn snapshot_query_filters_by_ref_role_title_description_and_value() {
        let mut row = node(1, "DataItem", "Älpha");
        row.description = Some("Description".into());
        row.value = Some("Value".into());
        row.depth = 2;
        let result = snapshot(vec![row, node(2, "Button", "Other")]);

        for (query, trimmed) in [
            (" @E1 ", "@E1"),
            ("ROW", "ROW"),
            ("dataitem", "dataitem"),
            ("  älPhA\t", "älPhA"),
            ("DESCRIPTION", "DESCRIPTION"),
            ("VALUE", "VALUE"),
        ] {
            let options = SnapshotFormatOptions {
                query: Some(query.into()),
                ..Default::default()
            };
            assert_eq!(
                format_snapshot(&result, &options),
                format!(
                    "# wid=88 Editor \"Draft\" 801x600 | nodes=2 | matched=1/2 query=\"{trimmed}\"\n@e1 row \"Älpha\" desc=\"Description\" val=\"Value\""
                )
            );
        }
        let mut options = SnapshotFormatOptions {
            query: Some("missing".into()),
            ..Default::default()
        };
        assert_eq!(
            format_snapshot(&result, &options),
            "# wid=88 Editor \"Draft\" 801x600 | nodes=2 | matched=0/2 query=\"missing\""
        );
        options.query = Some(" \t ".into());
        assert_eq!(
            format_snapshot(&result, &options),
            format_snapshot(&result, &SnapshotFormatOptions::default())
        );
    }

    #[test]
    fn snapshot_diff_uses_path_first_and_orders_modified_added_then_removed() {
        let previous = snapshot(vec![
            node(1, "Button", "Old"),
            node(2, "TreeItem", "Removed"),
        ]);
        let current = snapshot(vec![
            node(1, "Button", "New"),
            node(2, "StaticText", "Added"),
        ]);
        let options = SnapshotFormatOptions {
            previous: Some(previous),
            ..Default::default()
        };
        assert_eq!(
            format_snapshot(&current, &options),
            concat!(
                "# wid=88 Editor \"Draft\" 801x600 | nodes=2 | diff: +1 ~1 -1\n",
                "~ @e1 button \"New\"\n",
                "+ @e2 text \"Added\"\n",
                "- @e2 treeitem \"Removed\"",
            )
        );
    }

    #[test]
    fn snapshot_diff_matches_duplicate_labels_by_nearest_origin_and_reports_shifted_refs() {
        let mut near = node(1, "Button", "Duplicate");
        near.ax_path.clear();
        near.frame.x = 40.0;
        near.frame.y = 100.0;
        let mut far = node(2, "Button", "Duplicate");
        far.frame.x = 40.0;
        far.frame.y = 130.0;
        let previous = snapshot(vec![far.clone(), near.clone()]);

        near.node_ref = "@e3".into();
        near.ax_path = vec![6];
        near.frame.y = 101.0;
        far.node_ref = "@e4".into();
        far.ax_path = vec![7];
        let current = snapshot(vec![near, far]);
        let options = SnapshotFormatOptions {
            previous: Some(previous),
            ..Default::default()
        };
        assert_eq!(
            format_snapshot(&current, &options),
            concat!(
                "# wid=88 Editor \"Draft\" 801x600 | nodes=2 | diff: +0 ~2 -0\n",
                "~ @e3 button \"Duplicate\" (was @e1)\n",
                "~ @e4 button \"Duplicate\" (was @e2)",
            )
        );
    }

    #[test]
    fn snapshot_diff_ignores_internal_fields_and_checks_frames_only_with_bounds() {
        let previous = snapshot(vec![node(1, "Button", "Original")]);
        let mut current = previous.clone();
        current.nodes[0].depth = 2;
        current.nodes[0].actions.clear();
        current.nodes[0].frame.x = 5.0;
        current.note = Some("Fresh\nnote".into());
        let mut options = SnapshotFormatOptions {
            previous: Some(previous),
            ..Default::default()
        };
        assert_eq!(
            format_snapshot(&current, &options),
            "# wid=88 Editor \"Draft\" 801x600 | nodes=1 | diff: no changes\n# note: Fresh note"
        );
        options.with_bounds = true;
        assert_eq!(
            format_snapshot(&current, &options),
            "# wid=88 Editor \"Draft\" 801x600 | nodes=1 | diff: +0 ~1 -0\n~ @e1 button \"Original\" [5,20 100x28]\n# note: Fresh note"
        );
    }

    #[test]
    fn snapshot_diff_filters_query_on_both_sides() {
        let previous = snapshot(vec![
            node(1, "Button", "Before"),
            node(2, "Button", "Find old"),
            node(3, "Link", "Find steady"),
        ]);
        let mut current = previous.clone();
        current.nodes[0].title = Some("Find new".into());
        current.nodes[0].depth = 2;
        current.nodes[1].title = Some("After".into());
        let mut options = SnapshotFormatOptions {
            previous: Some(previous),
            query: Some(" FIND ".into()),
            with_bounds: true,
        };
        assert_eq!(
            format_snapshot(&current, &options),
            concat!(
                "# wid=88 Editor \"Draft\" 801x600 | nodes=3 | query=\"FIND\" | diff: +1 ~0 -1\n",
                "+ @e1 button \"Find new\" [-2,20 100x28]\n",
                "- @e2 button \"Find old\"",
            )
        );
        options.query = Some("steady".into());
        assert_eq!(
            format_snapshot(&current, &options),
            "# wid=88 Editor \"Draft\" 801x600 | nodes=3 | query=\"steady\" | diff: no changes"
        );
    }

    #[test]
    fn snapshot_diff_falls_back_for_truncated_or_unrelated_windows() {
        let mut current = snapshot(vec![node(1, "Button", "Find me")]);
        let mut previous = current.clone();
        previous.truncated = true;
        let mut options = SnapshotFormatOptions {
            previous: Some(previous),
            query: Some("find".into()),
            ..Default::default()
        };
        let full = "# wid=88 Editor \"Draft\" 801x600 | nodes=1 | diff fallback (full snapshot) | matched=1/1 query=\"find\"\n@e1 button \"Find me\"";
        assert_eq!(format_snapshot(&current, &options), full);
        options.previous = Some(current.clone());
        current.truncated = true;
        assert_eq!(
            format_snapshot(&current, &options),
            full.replace("nodes=1", "nodes=1 (truncated)")
        );
        current.truncated = false;
        options.previous.as_mut().unwrap().window.pid += 1;
        assert_eq!(format_snapshot(&current, &options), full);
        let old_window = &mut options.previous.as_mut().unwrap().window;
        old_window.pid = current.window.pid;
        old_window.window_id += 1;
        assert_eq!(format_snapshot(&current, &options), full);
    }

    #[test]
    fn snapshot_diff_shift_threshold_counts_nodes_even_outside_the_query() {
        for (total, threshold) in [(6, 5), (21, 7)] {
            let previous = snapshot((1..=total).map(|id| node(id, "Button", "Name")).collect());
            let mut current = previous.clone();
            for node in current.nodes.iter_mut().take(threshold) {
                node.node_ref.push('0');
            }
            let mut options = SnapshotFormatOptions {
                previous: Some(previous),
                ..Default::default()
            };
            assert!(
                format_snapshot(&current, &options)
                    .contains(&format!(" | diff: +0 ~{threshold} -0"))
            );

            current.nodes[threshold].node_ref.push('0');
            options.query = Some("missing".into());
            assert_eq!(
                format_snapshot(&current, &options),
                format!(
                    "# wid=88 Editor \"Draft\" 801x600 | nodes={total} | diff fallback (full snapshot) | matched=0/{total} query=\"missing\""
                )
            );
        }
    }

    #[test]
    fn screenshot_formats_daemon_metadata_and_flags_in_order() {
        let mut result = ScreenshotResult {
            annotated: false,
            capture_method: "printwindow".into(),
            grid: false,
            height: 1200,
            node_count: 4,
            path: r"C:\Temp\my shot.png".into(),
            width: 1602,
            window: window(),
        };
        let base = r"ok screenshot wid=88 1602x1200 logical=801x600 method=printwindow path=C:\Temp\my shot.png";
        assert_eq!(format_screenshot(&result), base);
        result.annotated = true;
        assert_eq!(
            format_screenshot(&result),
            format!("{base} annotated=true nodes=4")
        );
        result.grid = true;
        assert_eq!(
            format_screenshot(&result),
            format!("{base} annotated=true nodes=4 grid=true")
        );
        result.annotated = false;
        assert_eq!(format_screenshot(&result), format!("{base} grid=true"));
    }

    #[test]
    fn action_formats_mode_status_focus_metadata_and_screenshot() {
        let mut result = ActionResult {
            action: "click".into(),
            detail: " \r\nclicked\titem ".into(),
            mode: ExecutionMode::Activated,
            ok: true,
            previous_pid: Some(51),
            restored_focus: true,
            screenshot_path: Some("shot.png".into()),
            window: window(),
        };
        assert_eq!(
            format_action(&result),
            "ok click [activated] wid=88: clicked item | restoredFocus=true | screenshot=shot.png"
        );
        result.restored_focus = false;
        assert_eq!(
            format_action(&result),
            "ok click [activated] wid=88: clicked item | previousPid=51 | screenshot=shot.png"
        );
        result.mode = ExecutionMode::PidEvent;
        result.ok = false;
        result.previous_pid = None;
        result.screenshot_path = Some(String::new());
        assert_eq!(
            format_action(&result),
            "fail click [pid_event] wid=88: clicked item"
        );
        let serialized = serde_json::to_value(&result).unwrap();
        assert!(serialized.get("previousPid").is_none());
        let mut legacy: ActionResult = serde_json::from_value(serialized).unwrap();
        assert_eq!(legacy.previous_pid, None);
        legacy.ok = true;
        legacy.mode = ExecutionMode::Ax;
        assert_eq!(format_action(&legacy), "ok click [ax] wid=88: clicked item");
    }

    #[test]
    fn error_is_a_single_sanitized_line() {
        let error = ErrorResponse {
            code: "invalid_argument".into(),
            error: " \tfirst\r\nsecond\nthird\rfourth\t\"quoted\" ".into(),
            ok: false,
        };
        assert_eq!(
            format_error(&error),
            "error [invalid_argument]: first second third fourth \"quoted\""
        );
    }
}
