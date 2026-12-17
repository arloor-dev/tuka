use super::*;
use gpui_component::{
    IndexPath,
    command::{Command, CommandGroup, CommandItem, CommandState},
    label::Label,
};
#[derive(Clone, PartialEq, Debug)]
enum QuickSearchTarget {
    Action(&'static str),
    Session(String),
}
type Rows = Vec<Vec<QuickSearchTarget>>;
pub(super) struct QuickSearch {
    pub(super) state: Entity<CommandState>,
    restore: Option<gpui::FocusHandle>,
    rows: Rows,
    pub(super) failed: bool,
    revision: u64,
}
fn target(rows: &Rows, ix: IndexPath) -> Option<&QuickSearchTarget> {
    rows.get(ix.section)?.get(ix.row)
}
fn locate(rows: &Rows, selected: Option<&QuickSearchTarget>) -> Option<IndexPath> {
    rows.iter()
        .enumerate()
        .find_map(|(section, items)| {
            items
                .iter()
                .position(|x| Some(x) == selected)
                .map(|i| IndexPath::new(i).section(section))
        })
        .or_else(|| (!rows.is_empty()).then(|| IndexPath::new(0)))
}
fn command_only(query: &str) -> bool {
    query.trim_start().starts_with('>')
}
impl QuickSearch {
    pub(super) fn new(window: &mut Window, cx: &mut App) -> Self {
        Self {
            state: cx.new(|cx| CommandState::new(window, cx)),
            restore: None,
            rows: vec![],
            failed: false,
            revision: 0,
        }
    }
    pub(super) fn server_query(&self, cx: &App) -> String {
        let query = self.state.read(cx).query(cx);
        if command_only(&query) {
            String::new()
        } else {
            query.trim().to_owned()
        }
    }
}
impl TukaApp {
    pub(super) fn open_search_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search_visible {
            return;
        }
        self.search_visible = true;
        self.search.restore = window.focused(cx);
        let owner = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            let _ = owner.update(cx, |this, cx| {
                if this.search_visible {
                    this.search.state.focus_handle(cx).focus(window, cx)
                }
            });
        });
        cx.notify();
    }
    pub(super) fn close_search_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.search_visible {
            return;
        }
        self.search_visible = false;
        self.search.revision += 1;
        self.search.rows.clear();
        self.search.failed = false;
        self.search
            .state
            .update(cx, |s, cx| s.set_query("", window, cx));
        self.task_lists.remove(&TaskListScope::Search);
        self.search
            .restore
            .take()
            .filter(|h| h.is_rendered(window))
            .unwrap_or_else(|| self.focus_handle.clone())
            .focus(window, cx);
        cx.notify();
    }
    fn collect_quick_search_sessions(&self, query: &str) -> (Vec<SessionListItem>, bool) {
        let trimmed = query.trim();
        if !trimmed.is_empty() {
            if let Some(tasks) = self.task_lists.get(&TaskListScope::Search) {
                let loading = tasks.loading.is_some();
                if !tasks.page.sessions.is_empty() || (!loading && !self.search.failed) {
                    return (
                        tasks.page.sessions.iter().take(12).cloned().collect(),
                        loading,
                    );
                }
            }
            let needle = trimmed.to_ascii_lowercase();
            let mut seen = HashSet::new();
            let mut matched = Vec::new();
            for (scope, list) in &self.task_lists {
                if matches!(scope, TaskListScope::Search) {
                    continue;
                }
                for item in &list.page.sessions {
                    if item.archived == (self.task_filter == TaskFilter::Archived)
                        && (self.task_filter != TaskFilter::Unread || item.unread)
                        && seen.insert(item.id.clone())
                        && item.title.to_ascii_lowercase().contains(&needle)
                    {
                        matched.push(item.clone());
                    }
                }
            }
            matched.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
            matched.truncate(12);
            return (matched, !self.search.failed);
        }

        let mut seen = HashSet::new();
        let mut recent = Vec::new();
        for (scope, list) in &self.task_lists {
            if matches!(scope, TaskListScope::Search) {
                continue;
            }
            for item in &list.page.sessions {
                if !item.archived && seen.insert(item.id.clone()) {
                    recent.push(item.clone());
                }
            }
        }
        recent.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        recent.truncate(8);
        (recent, false)
    }

    pub(super) fn render_quick_search_overlay(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let query = self.search.state.read(cx).query(cx);
        let q = query.trim();
        let needle = q.strip_prefix('>').unwrap_or(q).trim();
        let (sessions, loading) = if command_only(q) {
            (vec![], false)
        } else {
            self.collect_quick_search_sessions(q)
        };
        let mut actions = vec![];
        let mac = cfg!(target_os = "macos");
        for (key, title, icon, shortcut) in [
            (
                "new",
                "新建对话",
                IconName::Plus,
                if mac { "⌘N" } else { "Ctrl+N" },
            ),
            ("schedules", "定时任务", IconName::Clock, ""),
            ("memory", "长期记忆", IconName::Brain, ""),
            (
                "settings",
                "设置",
                IconName::Settings,
                if mac { "⌘," } else { "Ctrl+," },
            ),
        ] {
            if !title.contains(needle) && !key.contains(&needle.to_ascii_lowercase()) {
                continue;
            }
            let filter = needle.to_owned();
            let item = CommandItem::new().label(title).child(move |_, _| {
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(Icon::new(icon.clone()).small())
                    .child(
                        div()
                            .flex_1()
                            .child(Label::new(title).highlights(filter.clone())),
                    )
                    .child(shortcut)
            });
            actions.push((QuickSearchTarget::Action(key), item));
        }
        let sessions = sessions
            .into_iter()
            .map(|item| {
                let project = self
                    .projects
                    .iter()
                    .find(|p| p.id == item.project_id)
                    .map(|p| p.name.as_str())
                    .unwrap_or(if item.project_id.is_empty() {
                        "默认工作区"
                    } else {
                        "项目"
                    });
                let meta = format!("{} · {}", project, format_relative_time(&item.updated_at));
                let title = if item.title.trim().is_empty() {
                    "未命名对话".to_owned()
                } else {
                    item.title
                };
                let filter = needle.to_owned();
                let row = CommandItem::new().label(title.clone()).child(move |_, cx| {
                    h_flex()
                        .gap_2()
                        .w_full()
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .child(Label::new(title.clone()).highlights(filter.clone())),
                        )
                        .child(
                            div()
                                .max_w(px(220.))
                                .truncate()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(meta.clone()),
                        )
                });
                (QuickSearchTarget::Session(item.id), row)
            })
            .collect::<Vec<_>>();
        let mut groups = [
            ("快捷操作", actions),
            (
                if q.is_empty() {
                    "最近会话"
                } else {
                    "匹配会话"
                },
                sessions,
            ),
        ];
        if !q.is_empty() {
            groups.swap(0, 1)
        }
        let mut rows = vec![];
        let mut command = Command::new(&self.search.state)
            .filterable(false)
            .max_h(px(420.))
            .bordered(false)
            .placeholder("搜索对话与任务…  > 仅搜索操作")
            .aria_label("快速搜索对话与操作");
        for (title, entries) in groups {
            if entries.is_empty() {
                continue;
            }
            let (targets, items): (Vec<_>, Vec<_>) = entries.into_iter().unzip();
            rows.push(targets);
            command = command.group(CommandGroup::new().label(title).items(items));
        }
        let selection = if self.search.rows != rows {
            let old = self
                .search
                .state
                .read(cx)
                .selected_index()
                .and_then(|ix| target(&self.search.rows, ix));
            let index = locate(&rows, old);
            self.search.rows = rows.clone();
            self.search.revision += 1;
            Some(index)
        } else {
            None
        };
        let rev = self.search.revision;
        let owner = cx.weak_entity();
        let confirm = owner.clone();
        let hint = if self.search.failed {
            "搜索失败，显示本地匹配"
        } else if loading {
            "正在搜索…"
        } else {
            "↑↓ 选择 · Enter 打开 · Esc 关闭"
        };
        let command = command
            .empty(move |_, _, _| {
                div().p_3().child(if loading {
                    "正在搜索…"
                } else {
                    "未找到匹配项"
                })
            })
            .on_query(move |q, _, cx| {
                let _ = owner.update(cx, |this, cx| {
                    if !this.search_visible || this.search.state.read(cx).query(cx).as_str() != q {
                        return;
                    }
                    this.task_lists.remove(&TaskListScope::Search);
                    this.search.rows.clear();
                    this.search.revision += 1;
                    this.search.failed = false;
                    cx.notify();
                    #[cfg(all(feature = "ui-driver", debug_assertions))]
                    if this.driver.is_some() {
                        return;
                    }
                    if !command_only(q) && !q.trim().is_empty() {
                        this.refresh_sessions(cx);
                    }
                });
            })
            .on_confirm(move |ix, w, cx| {
                let _ = confirm.update(cx, |this, cx| {
                    if !this.search_visible
                        || rev != this.search.revision
                        || this.search.state.read(cx).query(cx) != query
                    {
                        return;
                    }
                    let Some(selected) = target(&rows, ix) else {
                        return;
                    };
                    this.close_search_overlay(w, cx);
                    #[cfg(all(feature = "ui-driver", debug_assertions))]
                    if let Some(d) = this.driver.as_mut() {
                        d.result = format!("{selected:?}");
                        return;
                    }
                    match selected {
                        QuickSearchTarget::Session(id) => this.load_session(id.clone(), cx),
                        QuickSearchTarget::Action(key) => match *key {
                            "new" => this.new_task_from_sidebar(w, cx),
                            "schedules" => this.open_settings_tab(SettingsTab::Schedules, cx),
                            "memory" => this.open_settings_tab(SettingsTab::Memory, cx),
                            "settings" => this.open_settings_tab(SettingsTab::Models, cx),
                            _ => unreachable!(),
                        },
                    }
                });
            });
        // Install the Command model before remapping the selected ID. A next-frame
        // callback can otherwise overwrite the first Down key after a response.
        let command = gpui::RenderOnce::render(command, window, cx).into_any_element();
        if let Some(index) = selection {
            self.search
                .state
                .update(cx, |s, cx| s.set_selected_index(index, window, cx));
        }
        div()
            .id("quick-search-backdrop")
            .accessibility_id("tuka.search.overlay")
            .role(Role::Dialog)
            .aria_label("快速搜索对话与操作")
            .absolute()
            .inset_0()
            .bg(gpui::black().opacity(if self.is_dark { 0.55 } else { 0.25 }))
            .flex()
            .justify_center()
            .items_start()
            .pt(px(88.))
            .px_4()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, w, cx| this.close_search_overlay(w, cx)),
            )
            .capture_action(cx.listener(|this, _: &gpui_base::actions::Cancel, w, cx| {
                cx.stop_propagation();
                this.close_search_overlay(w, cx)
            }))
            .child(
                v_flex()
                    .id("quick-search-dialog")
                    .w(px(580.))
                    .max_w_full()
                    .rounded(px(14.))
                    .bg(cx.theme().popover)
                    .border_1()
                    .border_color(crate::ui::theme::subtle_card_border(self.is_dark))
                    .shadow_lg()
                    .overflow_hidden()
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(command)
                    .child(
                        div()
                            .px_3()
                            .py_2()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(hint),
                    ),
            )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stable_target_when_results_reorder() {
        let a = QuickSearchTarget::Session("🎨".into());
        let b = QuickSearchTarget::Session("项目".into());
        let rows = vec![vec![b.clone(), a.clone()]];
        assert_eq!(locate(&rows, Some(&a)), Some(IndexPath::new(1)));
        assert_eq!(locate(&vec![vec![b]], Some(&a)), Some(IndexPath::new(0)));
        assert_eq!(locate(&vec![], None), None);
        assert!(command_only("  >设置"));
    }
}
