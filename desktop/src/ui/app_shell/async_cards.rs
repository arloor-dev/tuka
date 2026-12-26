use super::right_workbench::WorkbenchTabKind;
use super::*;
use crate::ui::ansi::{has_ansi, selectable_ansi_text, strip_ansi};
use crate::ui::chat_view::{clean_shell_preview, format_elapsed_ms};
use crate::ui::theme::{composer_shell_bg, quiet_text, subtle_card_border, subtle_pill_bg};
#[cfg(feature = "timeline-bench")]
use std::cell::Cell;

const TAIL_WINDOW_BYTES: usize = 32 * 1024;

fn is_shell_async_task(task: &AsyncTaskView) -> bool {
    task.tool == "shell"
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CopySlot {
    Command,
    Stdout,
    Stderr,
    Summary,
}

#[derive(Default)]
pub(super) struct ShellTaskInspectorState {
    pub(super) target: Option<(String, String, String)>,
    pub(super) stdout: String,
    pub(super) stdout_cursor: Option<u64>,
    pub(super) stdout_total: u64,
    pub(super) stderr: String,
    pub(super) stderr_cursor: Option<u64>,
    pub(super) stderr_total: u64,
    pub(super) live_status: String,
    pub(super) pending: bool,
    pub(super) dirty: bool,
    pub(super) loaded: bool,
    pub(super) request_gen: u64,
    copied: Option<(CopySlot, Instant)>,
}

impl ShellTaskInspectorState {
    pub(super) fn reconnect(&mut self) {
        if self.target.is_some() {
            // The target may be unchanged, but its in-flight read can no longer
            // satisfy this connection. Resume from the last accepted cursors.
            self.request_gen = self.request_gen.wrapping_add(1);
            self.pending = false;
            self.dirty = true;
        }
    }

    fn finish_request(&mut self, request_gen: u64, same_connection: bool) -> bool {
        if self.request_gen != request_gen {
            return false;
        }
        self.pending = false;
        if !same_connection {
            self.dirty = true;
            return false;
        }
        self.loaded = true;
        true
    }

    pub(super) fn set_target(&mut self, next: Option<(String, String, String)>) -> bool {
        if self.target == next {
            return false;
        }
        self.request_gen = self.request_gen.wrapping_add(1);
        self.target = next;
        self.stdout.clear();
        self.stdout_cursor = None;
        self.stdout_total = 0;
        self.stderr.clear();
        self.stderr_cursor = None;
        self.stderr_total = 0;
        self.live_status.clear();
        self.pending = false;
        self.dirty = false;
        self.loaded = false;
        self.copied = None;
        true
    }

    fn apply_chunk(
        &mut self,
        stderr: bool,
        requested: Option<u64>,
        chunk: &serde_json::Value,
    ) -> bool {
        let (buf, cursor, total) = if stderr {
            (
                &mut self.stderr,
                &mut self.stderr_cursor,
                &mut self.stderr_total,
            )
        } else {
            (
                &mut self.stdout,
                &mut self.stdout_cursor,
                &mut self.stdout_total,
            )
        };
        if *cursor != requested {
            return false;
        }
        let before = (buf.len(), *cursor, *total);
        let mut changed = false;
        if let Some(status) = chunk["task"]["status"].as_str()
            && !status.is_empty()
            && self.live_status != status
        {
            self.live_status = status.to_owned();
            changed = true;
        }
        self.dirty |= apply_shell_chunk(buf, cursor, total, requested, chunk);
        changed || before != (buf.len(), *cursor, *total)
    }

    pub(super) fn clear(&mut self) {
        self.set_target(None);
    }
}

#[derive(Clone, Default, PartialEq)]
pub(super) struct TaskOutputState {
    // The open task can fall outside the bounded list, even while it is visible.
    task: Option<AsyncTaskView>,
    pub(super) stdout: String,
    pub(super) stdout_cursor: Option<u64>,
    pub(super) stdout_total: u64,
    pub(super) stderr: String,
    pub(super) stderr_cursor: Option<u64>,
    pub(super) stderr_total: u64,
    pub(super) summary: String,
    pub(super) shots: Vec<String>,
    pub(super) error: Option<String>,
    pub(super) loaded: bool,
}

impl TaskOutputState {
    fn task_view<'a>(&'a self, rows: &'a [AsyncTaskView], id: &str) -> Option<&'a AsyncTaskView> {
        let listed = rows.iter().find(|r| r.task_id == id);
        let detail = self.task.as_ref().filter(|r| r.task_id == id);
        match (listed, detail) {
            (Some(row), Some(task)) if task.revision > row.revision => Some(task),
            _ => listed.or(detail),
        }
    }

    fn remember_task(&mut self, chunk: &serde_json::Value, sid: &str, id: &str, shell: bool) -> bool {
        let Ok(task) = serde_json::from_value::<AsyncTaskView>(chunk["task"].clone()) else {
            return false;
        };
        if task.session_id != sid || task.task_id != id || is_shell_async_task(&task) != shell {
            return false;
        }
        self.task = Some(match &self.task {
            Some(old) => merge_view(old, task),
            None => task,
        });
        true
    }

    fn clear(&mut self) {
        *self = Self::default();
    }
}

// Each entity owns exactly one session on one target. Dropping it invalidates
// outstanding responses without cancelling the actual daemon task.
pub(super) struct Cards {
    api: ApiClient,
    rt: tokio::runtime::Handle,
    pub(super) sid: String,
    epoch: u64,
    generation: u64,
    pub(super) rows: Vec<AsyncTaskView>,
    owner: gpui::WeakEntity<TukaApp>,
    pub(super) open: String,
    pub(super) output: TaskOutputState,
    pub(super) error: bool,
    pending: bool,
    dirty: bool,
    snapshot_due: bool,
    copied: Option<(CopySlot, Instant)>,
    elapsed_ticker: Option<gpui::Task<()>>,
    #[cfg(feature = "timeline-bench")]
    pub(super) banner_bounds: Rc<Cell<gpui::Bounds<gpui::Pixels>>>,
}

impl TukaApp {
    pub(super) fn async_cards(&mut self, cx: &mut Context<Self>) -> Option<Entity<Cards>> {
        // Keep the main banner independent of the visible side-chat inspector.
        if let Some(cards) = &self.side_task_cards
            && self.active_async_task_id_for(&cards.read(cx).sid).is_none()
        {
            self.side_task_cards = None;
        }
        self.async_cards_for(&self.current_vm.session_id.clone(), cx)
    }

    pub(super) fn cards_for_session(&self, sid: &str, cx: &App) -> Option<&Entity<Cards>> {
        let entity = if sid == self.current_vm.session_id {
            self.task_cards.as_ref()?
        } else {
            self.side_task_cards.as_ref()?
        };
        let card = entity.read(cx);
        (card.sid == sid
            && card.epoch == self.view_epoch
            && card.api.remote_id() == self.api.remote_id()
            && card.generation == self.api.generation())
            .then_some(entity)
    }

    pub(super) fn async_cards_for(
        &mut self,
        sid: &str,
        cx: &mut Context<Self>,
    ) -> Option<Entity<Cards>> {
        let side = sid != self.current_vm.session_id;
        if side && (self.chat_vm(sid).is_none() || self.active_async_task_id_for(sid).is_none()) {
            return None;
        }
        if sid.is_empty()
            || !self.window_visible
            || !self.api.online()
            || (self.preferences_path.is_none()
                && !(cfg!(feature = "timeline-bench")
                    && self.api.endpoint().base_url == "http://127.0.0.1:24687"
                    && std::env::var("TUKA_BENCH_VERIFY").as_deref() == Ok("async-client")))
        {
            self.task_cards = None;
            self.side_task_cards = None;
            return None;
        }
        if let Some(entity) = self.cards_for_session(sid, cx) {
            return Some(entity.clone());
        }
        let owner = cx.weak_entity();
        let active_task_id = self.active_async_task_id_for(sid);
        let entity = cx.new(|cx| {
            let mut cards = Cards {
                api: self.api.clone(),
                rt: self.rt.clone(),
                sid: sid.to_owned(),
                epoch: self.view_epoch,
                generation: self.api.generation(),
                rows: vec![],
                owner,
                open: active_task_id.unwrap_or_default(),
                output: TaskOutputState::default(),
                error: false,
                pending: false,
                dirty: false,
                snapshot_due: false,
                copied: None,
                elapsed_ticker: None,
                #[cfg(feature = "timeline-bench")]
                banner_bounds: Rc::new(Cell::new(gpui::Bounds::default())),
            };
            cards.refresh(cx);
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_secs(15))
                        .await;
                    if this.update(cx, |cards, cx| cards.refresh(cx)).is_err() {
                        break;
                    }
                }
            })
            .detach();
            cards
        });
        cx.observe(&entity, |this, entity, cx| {
            let cards = entity.read(cx);
            if this.cards_for_session(&cards.sid, cx) != Some(&entity) {
                return;
            }
            let mut promoted_shell: Option<(String, String, String, String)> = None;
            let mut changed = this.right_wb.overview_open
                || this.is_async_tasks_tab_active()
                || this.active_async_task_id_for(&cards.sid).is_some();
            let shell_target = this.right_wb.tabs.iter().find_map(|t| match &t.kind {
                WorkbenchTabKind::ShellTask {
                    session_id,
                    invocation_id,
                    call_id,
                } if session_id == &cards.sid => {
                    Some((session_id.clone(), invocation_id.clone(), call_id.clone()))
                }
                _ => None,
            });
            for task in &cards.rows {
                if cards.sid == this.current_vm.session_id {
                    changed |= this.current_vm.apply_background_status(task);
                } else if let Some(side) = this.right_wb.side_chat_tabs.get_mut(&cards.sid) {
                    changed |= side.vm.apply_background_status(task);
                }
                if promoted_shell.is_none()
                    && task.tool == "shell"
                    && let Some((sid, inv, call)) = shell_target.as_ref()
                    && task.session_id == *sid
                    && task.invocation_id == *inv
                    && task.call_id == *call
                {
                    promoted_shell = Some((
                        task.session_id.clone(),
                        task.invocation_id.clone(),
                        task.call_id.clone(),
                        task.task_id.clone(),
                    ));
                }
            }
            // Top-right overview badge & live indicator depend on active count.
            changed |= !cards.rows.is_empty();
            let _ = cards;
            if let Some((sid, inv, call, tid)) = promoted_shell {
                changed |= this.promote_shell_tab_to_async(&sid, &inv, &call, &tid, cx);
            }
            if changed {
                cx.notify()
            }
        })
        .detach();
        if side {
            self.side_task_cards = Some(entity.clone());
        } else {
            self.task_cards = Some(entity.clone());
        }
        Some(entity)
    }

    pub(super) fn active_async_task_count(&self, cx: &App) -> usize {
        self.task_cards
            .as_ref()
            .map(|e| {
                e.read(cx)
                    .rows
                    .iter()
                    .filter(|t| t.finished_at.is_none())
                    .count()
            })
            .unwrap_or(0)
    }

    pub(super) fn total_async_task_count(&self, cx: &App) -> usize {
        self.task_cards
            .as_ref()
            .map(|e| e.read(cx).rows.len())
            .unwrap_or(0)
    }

    pub(super) fn async_task_view(&self, sid: &str, task_id: &str, cx: &App) -> Option<AsyncTaskView> {
        let cards = self.cards_for_session(sid, cx)?.read(cx);
        cards.output.task_view(&cards.rows, task_id).cloned()
    }

    pub(super) fn resolve_async_task_command_and_cwd(
        &self,
        row: &AsyncTaskView,
    ) -> (String, String) {
        let (command, cwd, _) = self.resolve_async_task_meta(row);
        (command, cwd)
    }

    pub(super) fn resolve_async_task_meta(
        &self,
        row: &AsyncTaskView,
    ) -> (String, String, Option<u64>) {
        let mut command = row.command.clone();
        let mut cwd = row.working_directory.clone();
        let mut timeout_seconds = row.timeout_seconds;
        if (command.is_empty() || cwd.is_empty() || timeout_seconds.is_none())
            && let Some(tc) = self
                .chat_vm(&row.session_id)
                .and_then(|vm| vm.tool_call(&row.invocation_id, &row.call_id))
            && let Some(args) = tc.args.as_ref()
        {
            if command.is_empty()
                && let Some(cmd) = args.get("command").and_then(|v| v.as_str())
            {
                command = cmd.to_string();
            }
            if cwd.is_empty()
                && let Some(dir) = args.get("working_directory").and_then(|v| v.as_str())
            {
                cwd = dir.to_string();
            }
            if timeout_seconds.is_none()
                && let Some(timeout) = args.get("timeout_seconds").and_then(|v| v.as_u64())
                && timeout > 0
            {
                timeout_seconds = Some(timeout);
            }
        }
        (command, cwd, timeout_seconds)
    }

    pub(super) fn open_async_task_shots(&mut self, cx: &mut Context<Self>) {
        let Some((sid, epoch, remote_id, items)) = self.task_cards.as_ref().and_then(|e| {
            let c = e.read(cx);
            if c.generation != c.api.generation() || c.output.shots.is_empty() {
                return None;
            }
            let items = c
                .output
                .shots
                .iter()
                .enumerate()
                .map(|(i, path)| ImagePreviewItem {
                    key: path.clone(),
                    source: c.api.authenticated_workspace_file_url(path).into(),
                    title: format!("后台任务截图 {}", i + 1),
                    open_target: None,
                })
                .collect();
            Some((c.sid.clone(), c.epoch, c.api.remote_id(), items))
        }) else {
            return;
        };
        if self.current_vm.session_id == sid
            && self.view_epoch == epoch
            && self.api.remote_id() == remote_id
        {
            self.open_image_viewer(items, 0, ImageGallerySource::Subagent, cx);
        }
    }

    pub(super) fn sync_inspected_async_task(&mut self, cx: &mut Context<Self>) {
        let desired = self.active_async_task_id_for(&self.current_vm.session_id);
        if let Some(cards) = self.task_cards.clone() {
            cards.update(cx, |cards, cx| cards.set_open(desired, cx));
        }
        if let Some(cards) = self.side_task_cards.clone() {
            if let Some(id) = self.active_async_task_id_for(&cards.read(cx).sid) {
                cards.update(cx, |cards, cx| cards.set_open(Some(id), cx));
            } else {
                self.side_task_cards = None;
            }
        }
    }

    pub(super) fn sync_inspected_shell_task(&mut self, cx: &mut Context<Self>) {
        let desired = self.right_wb.active_shell_task_target();
        let changed = self.right_wb.shell_inspector.set_target(desired.clone());
        let Some((sid, inv, call)) = desired else {
            return;
        };
        if let Some(task_id) = self
            .chat_vm(&sid)
            .and_then(|vm| vm.tool_call(&inv, &call))
            .and_then(|tc| tc.background_task_id().map(str::to_owned))
        {
            self.promote_shell_tab_to_async(&sid, &inv, &call, &task_id, cx);
            return;
        }
        let is_running = self.chat_vm(&sid).is_some_and(|vm| {
            vm.running
                && vm
                    .tool_call(&inv, &call)
                    .is_some_and(|tc| !tc.completed && tc.background_task_id().is_none())
        });
        if is_running && (changed || self.right_wb.shell_inspector.dirty || !self.right_wb.shell_inspector.loaded) {
            self.fetch_inline_shell_output(cx);
        }
    }

    pub(super) fn on_inline_shell_output_event(
        &mut self,
        session_id: &str,
        invocation_id: &str,
        call_id: &str,
        status: &str,
        stdout_bytes: u64,
        stderr_bytes: u64,
        cx: &mut Context<Self>,
    ) {
        let Some((sid, inv, call)) = self.right_wb.active_shell_task_target() else {
            return;
        };
        if sid != session_id || inv != invocation_id || call != call_id {
            return;
        }
        if self.right_wb.shell_inspector.target.as_ref() != Some(&(sid, inv, call)) {
            self.right_wb.shell_inspector.set_target(Some((
                session_id.to_string(),
                invocation_id.to_string(),
                call_id.to_string(),
            )));
        }
        let st = &mut self.right_wb.shell_inspector;
        let prev_stdout = st.stdout_total;
        let prev_stderr = st.stderr_total;
        let prev_status = st.live_status.clone();
        st.stdout_total = st.stdout_total.max(stdout_bytes);
        st.stderr_total = st.stderr_total.max(stderr_bytes);
        if !status.is_empty() {
            st.live_status = status.to_string();
        }
        if !self.window_visible {
            st.dirty = true;
            return;
        }
        if st.stdout_total != prev_stdout || st.stderr_total != prev_stderr || !st.loaded {
            self.fetch_inline_shell_output(cx);
        } else if st.live_status != prev_status {
            cx.notify();
        }
    }

    pub(super) fn fetch_inline_shell_output(&mut self, cx: &mut Context<Self>) {
        if !self.window_visible || !self.api.online() {
            self.right_wb.shell_inspector.dirty = true;
            return;
        }
        let Some((sid, inv, call)) = self.right_wb.active_shell_task_target() else {
            return;
        };
        if self.right_wb.shell_inspector.target.as_ref()
            != Some(&(sid.clone(), inv.clone(), call.clone()))
        {
            self.right_wb
                .shell_inspector
                .set_target(Some((sid.clone(), inv.clone(), call.clone())));
        }
        if let Some(vm) = self.chat_vm(&sid)
            && let Some(tc) = vm.tool_call(&inv, &call)
        {
            if let Some(task_id) = tc.background_task_id().map(str::to_owned) {
                self.promote_shell_tab_to_async(&sid, &inv, &call, &task_id, cx);
                return;
            }
            if tc.completed {
                return;
            }
        }
        if self.right_wb.shell_inspector.pending {
            self.right_wb.shell_inspector.dirty = true;
            return;
        }
        self.right_wb.shell_inspector.pending = true;
        self.right_wb.shell_inspector.dirty = false;
        let req_gen = self.right_wb.shell_inspector.request_gen;
        let api_gen = self.api.generation();
        let stdout_cursor = self.right_wb.shell_inspector.stdout_cursor;
        let stderr_cursor = self.right_wb.shell_inspector.stderr_cursor;
        let api = self.api.clone();
        let sid_req = sid.clone();
        let inv_req = inv.clone();
        let call_req = call.clone();
        let job = self.rt.spawn(async move {
            tokio::join!(
                api.inline_shell_output(&sid_req, &inv_req, &call_req, false, stdout_cursor),
                api.inline_shell_output(&sid_req, &inv_req, &call_req, true, stderr_cursor),
            )
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                let same_connection = this.api.generation() == api_gen;
                if !this.right_wb.shell_inspector.finish_request(req_gen, same_connection) {
                    return;
                }
                let mut changed = false;
                if let Ok((stdout_res, stderr_res)) = result {
                    let promoted_task_id = [&stdout_res, &stderr_res].iter().find_map(|res| {
                        let val = res.as_ref().ok()?;
                        if val["promoted"] == true {
                            val["task"]["taskId"].as_str().map(str::to_owned)
                        } else {
                            None
                        }
                    });
                    if let Some(task_id) = promoted_task_id {
                        this.promote_shell_tab_to_async(&sid, &inv, &call, &task_id, cx);
                        return;
                    }
                    let st = &mut this.right_wb.shell_inspector;
                    if let Ok(chunk) = stdout_res {
                        changed |= st.apply_chunk(false, stdout_cursor, &chunk);
                    }
                    if let Ok(chunk) = stderr_res {
                        changed |= st.apply_chunk(true, stderr_cursor, &chunk);
                    }
                }
                if changed {
                    cx.notify();
                }
                if std::mem::take(&mut this.right_wb.shell_inspector.dirty) {
                    this.fetch_inline_shell_output(cx);
                }
            });
        })
        .detach();
    }

    fn copy_shell_inspector_text(
        &mut self,
        slot: CopySlot,
        text: String,
        cx: &mut Context<Self>,
    ) {
        if text.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        let now = Instant::now();
        self.right_wb.shell_inspector.copied = Some((slot, now));
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1600))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.right_wb.shell_inspector.copied == Some((slot, now)) {
                    this.right_wb.shell_inspector.copied = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn render_overview_async_tasks_section(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let cards_entity = self.task_cards.as_ref()?;
        let cards = cards_entity.read(cx);
        if cards.rows.is_empty() {
            return None;
        }
        let theme = cx.theme();
        let is_dark = self.is_dark;
        let quiet = quiet_text(is_dark);
        let hover_bg = theme.accent.opacity(0.65);
        let active_bg = theme.accent.opacity(0.85);
        let active_count = cards.rows.iter().filter(|t| t.finished_at.is_none()).count();
        let total_count = cards.rows.len();
        let active_tab_task = self.active_async_task_id_for(&cards.sid);
        let cards_for_stop = cards_entity.clone();
        let cards_for_dismiss = cards_entity.clone();

        let mut section = v_flex().w_full().gap_1().child(
            h_flex()
                .px_1()
                .items_center()
                .justify_between()
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .text_xs()
                                .font_semibold()
                                .text_color(theme.muted_foreground)
                                .child("后台任务"),
                        )
                        .when(active_count > 0, |row| {
                            row.child(
                                div()
                                    .px_1p5()
                                    .py_px()
                                    .rounded_full()
                                    .bg(theme.primary.opacity(0.12))
                                    .text_xs()
                                    .font_medium()
                                    .text_color(theme.primary)
                                    .child(format!("{active_count} 进行中")),
                            )
                        }),
                )
                .child(
                    Button::new("ov-async-open-list")
                        .ghost()
                        .xsmall()
                        .tooltip("在右侧工作台查看后台任务列表")
                        .label(format!("共 {total_count} 项"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.open_async_tasks_tab(cx);
                        })),
                ),
        );

        if cards.error {
            section = section.child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_1p5()
                    .px_2()
                    .py_1()
                    .rounded(px(7.))
                    .bg(theme.danger.opacity(0.10))
                    .text_xs()
                    .text_color(theme.danger)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(Icon::new(IconName::CircleAlert).xsmall())
                            .child("停止失败，请重试"),
                    )
                    .child(
                        Button::new("ov-async-err-dismiss")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::X).xsmall())
                            .on_click(move |_, _, cx| {
                                cards_for_dismiss.update(cx, |c, cx| {
                                    c.error = false;
                                    cx.notify();
                                });
                            }),
                    ),
            );
        }

        let now_ms = now_unix_ms();
        for (idx, row) in cards.rows.iter().enumerate() {
            let sid = row.session_id.clone();
            let tid = row.task_id.clone();
            let stop_id = tid.clone();
            let short_id = tid.get(..6).unwrap_or(&tid).to_string();
            let is_active = row.finished_at.is_none();
            let is_selected = active_tab_task.as_deref() == Some(tid.as_str());
            let (tool_title, tool_icon) = async_tool_display(&row.tool);
            let (badge_bg, badge_fg) = status_badge_colors(&row.status, theme);
            let (cmd, _) = self.resolve_async_task_command_and_cwd(row);
            let subtitle = if !cmd.is_empty() {
                clean_shell_preview(&cmd).chars().take(72).collect::<String>()
            } else if !row.action.trim().is_empty() {
                row.action.trim().chars().take(72).collect::<String>()
            } else if !row.summary.trim().is_empty() {
                row.summary.trim().chars().take(72).collect::<String>()
            } else {
                String::new()
            };
            let stream_meta = format_async_task_meta_text(row, now_ms);
            let cards_stop = cards_for_stop.clone();

            let mut item = v_flex()
                .id(named_id(format!("ov-async-task:{idx}")))
                .role(Role::Button)
                .cursor_pointer()
                .w_full()
                .px_2()
                .py_1p5()
                .gap_1()
                .rounded(px(8.))
                .border_1()
                .border_color(if is_selected {
                    subtle_card_border(is_dark)
                } else {
                    theme.transparent
                })
                .bg(if is_selected {
                    active_bg
                } else {
                    theme.transparent
                })
                .hover(move |s| {
                    s.bg(if is_selected { active_bg } else { hover_bg })
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open_async_task_workbench_tab(sid.clone(), tid.clone(), cx);
                }))
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_1p5()
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap_1p5()
                                .child(if is_active {
                                    Spinner::new().xsmall().color(theme.primary).into_any_element()
                                } else {
                                    Icon::new(tool_icon)
                                        .xsmall()
                                        .text_color(theme.muted_foreground)
                                        .into_any_element()
                                })
                                .child(
                                    div()
                                        .text_xs()
                                        .font_medium()
                                        .text_color(theme.foreground)
                                        .truncate()
                                        .child(tool_title.to_string()),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px_1()
                                        .rounded_sm()
                                        .bg(subtle_pill_bg(is_dark))
                                        .font_family(theme.mono_font_family.clone())
                                        .text_xs()
                                        .text_color(quiet)
                                        .child(format!("#{short_id}")),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .px_1p5()
                                        .py_px()
                                        .rounded_full()
                                        .bg(badge_bg)
                                        .text_xs()
                                        .font_medium()
                                        .text_color(badge_fg)
                                        .child(row.label()),
                                )
                                .when(is_active, |el| {
                                    el.child(
                                        Button::new(named_id(format!("ov-async-stop:{idx}")))
                                            .ghost()
                                            .xsmall()
                                            .tooltip("停止任务")
                                            .icon(Icon::new(IconName::Square).xsmall())
                                            .disabled(row.status == "cancelling")
                                            .on_click(move |_, _, cx| {
                                                cx.stop_propagation();
                                                cards_stop.update(cx, |c, cx| {
                                                    c.stop(stop_id.clone(), cx);
                                                });
                                            }),
                                    )
                                }),
                        ),
                );

            if !subtitle.is_empty() || !stream_meta.is_empty() || !row.matches.is_empty() {
                item = item.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .pl_4()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(if row.tool == "shell" {
                                    theme.mono_font_family.clone()
                                } else {
                                    theme.font_family.clone()
                                })
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(subtitle),
                        )
                        .when(!row.matches.is_empty(), |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(theme.info)
                                    .child(format!("命中 {}", row.matches.len())),
                            )
                        })
                        .when(!stream_meta.is_empty(), |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_xs()
                                    .text_color(quiet)
                                    .child(stream_meta),
                            )
                        }),
                );
            }

            section = section.child(item);
        }

        Some(
            section
                .pb_2p5()
                .border_b_1()
                .border_color(theme.border.opacity(0.75))
                .into_any_element(),
        )
    }

    pub(super) fn render_workbench_async_tasks_tab(
        &mut self,
        tab_id: &str,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let cards_entity = self.async_cards(cx);
        let theme = cx.theme();
        let is_dark = self.is_dark;
        let quiet = quiet_text(is_dark);
        let card_border = subtle_card_border(is_dark);
        let hover_bg = theme.accent.opacity(0.65);

        let (rows, pending, has_error) = match cards_entity.as_ref() {
            Some(entity) => {
                let cards = entity.read(cx);
                (cards.rows.clone(), cards.pending, cards.error)
            }
            None => (Vec::new(), false, false),
        };
        let active_count = rows.iter().filter(|t| t.finished_at.is_none()).count();
        let total_count = rows.len();

        let cards_for_refresh = cards_entity.clone();
        let toolbar = h_flex()
            .h(px(36.))
            .px_3()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .gap_2()
            .border_b_1()
            .border_color(theme.border.opacity(0.75))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(theme.foreground)
                            .truncate()
                            .child(if total_count > 0 {
                                format!("后台任务（{total_count}）")
                            } else {
                                "后台任务".to_string()
                            }),
                    )
                    .when(active_count > 0, |el| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .px_1p5()
                                .py_px()
                                .rounded_full()
                                .bg(theme.primary.opacity(0.12))
                                .text_xs()
                                .font_medium()
                                .text_color(theme.primary)
                                .child(format!("{active_count} 进行中")),
                        )
                    })
                    .when(pending, |el| el.child(Spinner::new().xsmall())),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .when_some(cards_for_refresh, |el, cards_ref| {
                        el.child(
                            Button::new(named_id(format!("wb-async-list-refresh:{tab_id}")))
                                .ghost()
                                .xsmall()
                                .disabled(pending)
                                .tooltip("刷新后台任务")
                                .icon(Icon::new(IconName::RefreshCw).xsmall())
                                .on_click(move |_, _, cx| {
                                    cards_ref.update(cx, |c, cx| c.refresh(cx));
                                }),
                        )
                    }),
            );

        let mut list_content = v_flex().w_full().gap_2();

        if has_error
            && let Some(cards_dismiss) = cards_entity.clone()
        {
            list_content = list_content.child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_1p5()
                    .px_2p5()
                    .py_1p5()
                    .rounded(px(8.))
                    .bg(theme.danger.opacity(0.10))
                    .text_xs()
                    .text_color(theme.danger)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(Icon::new(IconName::CircleAlert).xsmall())
                            .child("停止任务失败，请重试"),
                    )
                    .child(
                        Button::new(named_id(format!("wb-async-list-err-dismiss:{tab_id}")))
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::X).xsmall())
                            .on_click(move |_, _, cx| {
                                cards_dismiss.update(cx, |c, cx| {
                                    c.error = false;
                                    cx.notify();
                                });
                            }),
                    ),
            );
        }

        if cards_entity.is_none() {
            list_content = list_content.child(
                v_flex()
                    .p_4()
                    .gap_2()
                    .rounded(px(12.))
                    .border_1()
                    .border_color(card_border)
                    .bg(theme.popover)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Icon::new(IconName::Clock)
                                    .xsmall()
                                    .text_color(theme.muted_foreground),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(theme.foreground)
                                    .child("后台任务服务当前不可用"),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("连接服务并进入会话后，可在此查看后台运行的终端命令任务。"),
                    ),
            );
        } else if rows.is_empty() {
            if pending {
                list_content = list_content.child(
                    h_flex()
                        .p_4()
                        .gap_2()
                        .items_center()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(Spinner::new().small())
                        .child("正在加载后台任务…"),
                );
            } else {
                list_content = list_content.child(
                    v_flex()
                        .p_4()
                        .gap_2()
                        .rounded(px(12.))
                        .border_1()
                        .border_color(card_border)
                        .bg(theme.popover)
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    Icon::new(IconName::Clock)
                                        .xsmall()
                                        .text_color(theme.muted_foreground),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(theme.foreground)
                                        .child("当前会话暂无后台任务"),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child("当 Agent 在后台运行终端命令时，会在此处实时展示进度与输出。"),
                        ),
                );
            }
        } else {
            let cards_for_stop = cards_entity.clone();
            let now_ms = now_unix_ms();
            for (idx, row) in rows.iter().enumerate() {
                let sid = row.session_id.clone();
                let tid = row.task_id.clone();
                let stop_id = tid.clone();
                let tab_id_click = tab_id.to_string();
                let short_id = tid.get(..6).unwrap_or(&tid).to_string();
                let is_active = row.finished_at.is_none();
                let (tool_title, tool_icon) = async_tool_display(&row.tool);
                let (badge_bg, badge_fg) = status_badge_colors(&row.status, theme);
                let (cmd, cwd) = self.resolve_async_task_command_and_cwd(row);
                let subtitle = if !cmd.is_empty() {
                    clean_shell_preview(&cmd).chars().take(120).collect::<String>()
                } else if !row.action.trim().is_empty() {
                    row.action.trim().chars().take(120).collect::<String>()
                } else if !row.summary.trim().is_empty() {
                    row.summary.trim().chars().take(120).collect::<String>()
                } else if !cwd.is_empty() {
                    abbreviate_home(&cwd)
                } else {
                    String::new()
                };
                let stream_meta = format_async_task_meta_text(row, now_ms);
                let cards_stop = cards_for_stop.clone();

                let mut item = v_flex()
                    .id(named_id(format!("wb-async-list-row:{tab_id}:{idx}")))
                    .role(Role::Button)
                    .cursor_pointer()
                    .w_full()
                    .px_2p5()
                    .py_2()
                    .gap_1()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(card_border.opacity(0.65))
                    .bg(theme.popover.opacity(0.65))
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_async_task_from_list_tab(
                            &tab_id_click,
                            sid.clone(),
                            tid.clone(),
                            cx,
                        );
                    }))
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .gap_1p5()
                                    .child(if is_active {
                                        Spinner::new()
                                            .xsmall()
                                            .color(theme.primary)
                                            .into_any_element()
                                    } else {
                                        Icon::new(tool_icon)
                                            .xsmall()
                                            .text_color(theme.muted_foreground)
                                            .into_any_element()
                                    })
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_semibold()
                                            .text_color(theme.foreground)
                                            .truncate()
                                            .child(tool_title.to_string()),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .px_1()
                                            .rounded_sm()
                                            .bg(subtle_pill_bg(is_dark))
                                            .font_family(theme.mono_font_family.clone())
                                            .text_xs()
                                            .text_color(quiet)
                                            .child(format!("#{short_id}")),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .px_1p5()
                                            .py_px()
                                            .rounded_full()
                                            .bg(badge_bg)
                                            .text_xs()
                                            .font_medium()
                                            .text_color(badge_fg)
                                            .child(row.label()),
                                    )
                                    .when_some(row.exit_code, |el, code| {
                                        let ok = code == 0;
                                        el.child(
                                            div()
                                                .flex_shrink_0()
                                                .px_1()
                                                .rounded_sm()
                                                .bg(if ok {
                                                    theme.success.opacity(0.14)
                                                } else {
                                                    theme.danger.opacity(0.14)
                                                })
                                                .font_family(theme.mono_font_family.clone())
                                                .text_xs()
                                                .text_color(if ok {
                                                    theme.success
                                                } else {
                                                    theme.danger
                                                })
                                                .child(format!("exit {code}")),
                                        )
                                    }),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap_1()
                                    .when(is_active, |el| {
                                        el.when_some(cards_stop, |el, cards_ref| {
                                            el.child(
                                                Button::new(named_id(format!(
                                                    "wb-async-list-stop:{tab_id}:{idx}"
                                                )))
                                                .ghost()
                                                .xsmall()
                                                .tooltip("停止任务")
                                                .icon(Icon::new(IconName::Square).xsmall())
                                                .disabled(row.status == "cancelling")
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation();
                                                })
                                                .on_click(move |_, _, cx| {
                                                    cx.stop_propagation();
                                                    cards_ref.update(cx, |c, cx| {
                                                        c.stop(stop_id.clone(), cx);
                                                    });
                                                }),
                                            )
                                        })
                                    })
                                    .child(
                                        Icon::new(IconName::ChevronRight)
                                            .xsmall()
                                            .text_color(theme.muted_foreground.opacity(0.65)),
                                    ),
                            ),
                    );

                if !subtitle.is_empty()
                    || !stream_meta.is_empty()
                    || !row.matches.is_empty()
                    || row.screenshot_count > 0
                {
                    item = item.child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .pl_5()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(if row.tool == "shell" {
                                        theme.mono_font_family.clone()
                                    } else {
                                        theme.font_family.clone()
                                    })
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(subtitle),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap_1p5()
                                    .when(!row.matches.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .text_xs()
                                                .text_color(theme.info)
                                                .child(format!("命中 {}", row.matches.len())),
                                        )
                                    })
                                    .when(row.screenshot_count > 0, |el| {
                                        el.child(
                                            div()
                                                .text_xs()
                                                .text_color(quiet)
                                                .child(format!("{} 张截图", row.screenshot_count)),
                                        )
                                    })
                                    .when(!stream_meta.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .font_family(theme.mono_font_family.clone())
                                                .text_xs()
                                                .text_color(quiet)
                                                .child(stream_meta),
                                        )
                                    }),
                            ),
                    );
                }

                list_content = list_content.child(item);
            }
        }

        v_flex()
            .id(named_id(format!("wb-async-tasks-panel:{tab_id}")))
            .flex_1()
            .min_h_0()
            .w_full()
            .child(toolbar)
            .child(
                div()
                    .id(named_id(format!("wb-async-tasks-scroll:{tab_id}")))
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scrollbar()
                    .p_3()
                    .child(list_content),
            )
            .into_any_element()
    }

    pub(super) fn render_async_task_tab_body(
        &mut self,
        tab_id: &str,
        sid: &str,
        task_id: &str,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let tab_id_back = tab_id.to_string();
        let back_label = if sid == self.current_vm.session_id {
            "返回任务列表"
        } else {
            "关闭详情"
        };
        let make_fallback = |this: &Self, msg: &'static str, loading: bool, cx: &mut Context<Self>| {
            let theme = cx.theme();
            let back_id = tab_id_back.clone();
            let toolbar = h_flex()
                .h(px(36.))
                .px_3()
                .flex_shrink_0()
                .items_center()
                .justify_between()
                .gap_2()
                .border_b_1()
                .border_color(theme.border.opacity(0.75))
                .child(
                    Button::new(named_id(format!("wb-async-back:{tab_id}")))
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(IconName::ArrowLeft).xsmall())
                        .label(back_label)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.return_to_async_tasks_list(&back_id, window, cx);
                        })),
                );
            let _ = this;
            v_flex()
                .id(named_id(format!("wb-async-body-empty:{tab_id}")))
                .size_full()
                .min_h_0()
                .bg(theme.background)
                .child(toolbar)
                .child(
                    h_flex()
                        .p_6()
                        .gap_2()
                        .items_center()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .when(loading, |el| el.child(Spinner::new().small()))
                        .child(msg),
                )
                .into_any_element()
        };

        let Some(cards_entity) = self.async_cards_for(sid, cx) else {
            return make_fallback(self, "后台任务服务当前不可用", false, cx);
        };

        if cards_entity.read(cx).sid == sid && cards_entity.read(cx).open != task_id {
            let tid = task_id.to_owned();
            cards_entity.update(cx, |cards, cx| cards.ensure_open(tid, cx));
        }

        let theme = cx.theme();
        let is_dark = self.is_dark;
        let quiet = quiet_text(is_dark);

        let cards = cards_entity.read(cx);
        let total_tasks = cards.rows.len();
        let cur_idx = cards.rows.iter().position(|r| r.task_id == task_id);
        let prev_target = cur_idx.and_then(|i| {
            (total_tasks > 1).then(|| {
                let target = &cards.rows[(i + total_tasks - 1) % total_tasks];
                (target.session_id.clone(), target.task_id.clone())
            })
        });
        let next_target = cur_idx.and_then(|i| {
            (total_tasks > 1).then(|| {
                let target = &cards.rows[(i + 1) % total_tasks];
                (target.session_id.clone(), target.task_id.clone())
            })
        });
        let task_counter = cur_idx.and_then(|i| {
            (total_tasks > 1).then(|| format!("{}/{}", i + 1, total_tasks))
        });

        let Some(row) = cards.output.task_view(&cards.rows, task_id).cloned() else {
            let pending = cards.pending;
            return make_fallback(
                self,
                if pending {
                    "正在加载后台任务详情…"
                } else {
                    "未找到对应的后台任务记录"
                },
                pending,
                cx,
            );
        };

        let is_shell = row.tool == "shell";
        let is_active = row.finished_at.is_none();
        let (tool_title, tool_icon) = async_tool_display(&row.tool);
        let (badge_bg, badge_fg) = status_badge_colors(&row.status, theme);
        let short_id = row.task_id.get(..6).unwrap_or(&row.task_id).to_string();
        let (command, cwd, timeout_seconds) = self.resolve_async_task_meta(&row);
        let copied_slot = cards.copied.map(|(slot, _)| slot);
        let stdout_bytes = row.stdout_bytes.max(cards.output.stdout_total);
        let stderr_bytes = row.stderr_bytes.max(cards.output.stderr_total);
        let has_stdout = !cards.output.stdout.is_empty();
        let has_stderr = !cards.output.stderr.is_empty();
        let output_loaded = cards.output.loaded;
        let output_error = cards.output.error.clone();
        let shots_len = cards.output.shots.len();
        let summary_text = if !cards.output.summary.is_empty() {
            cards.output.summary.clone()
        } else {
            row.summary.clone()
        };

        let cards_for_stop = cards_entity.clone();
        let cards_for_refresh = cards_entity.clone();
        let cards_for_copy_cmd = cards_entity.clone();
        let cards_for_copy_out = cards_entity.clone();
        let cards_for_copy_err = cards_entity.clone();
        let cards_for_copy_sum = cards_entity.clone();
        let stop_id = row.task_id.clone();

        // ---- Pinned Header (Back to List + Task Meta + Pager) ----
        let tab_id_prev = tab_id.to_string();
        let tab_id_next = tab_id.to_string();
        let mut header_left = h_flex()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .items_center()
            .gap_1p5()
            .child(
                Button::new(named_id(format!("wb-async-back:{tab_id}")))
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(IconName::ArrowLeft).xsmall())
                    .label(back_label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.return_to_async_tasks_list(&tab_id_back, window, cx);
                    })),
            )
            .child(
                div()
                    .h(px(14.))
                    .w(px(1.))
                    .flex_shrink_0()
                    .bg(theme.border.opacity(0.75))
                    .mx_0p5(),
            )
            .child(if is_active {
                Spinner::new().xsmall().color(theme.primary).into_any_element()
            } else {
                Icon::new(tool_icon)
                    .xsmall()
                    .text_color(theme.muted_foreground)
                    .into_any_element()
            })
            .child(
                div()
                    .text_xs()
                    .font_semibold()
                    .text_color(theme.foreground)
                    .truncate()
                    .child(tool_title.to_string()),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .px_1p5()
                    .py_px()
                    .rounded_sm()
                    .bg(subtle_pill_bg(is_dark))
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .text_color(quiet)
                    .child(format!("#{short_id}")),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .px_1p5()
                    .py_px()
                    .rounded_full()
                    .bg(badge_bg)
                    .text_xs()
                    .font_medium()
                    .text_color(badge_fg)
                    .child(row.label()),
            );

        if let Some(code) = row.exit_code {
            let ok = code == 0;
            header_left = header_left.child(
                div()
                    .flex_shrink_0()
                    .px_1p5()
                    .py_px()
                    .rounded_sm()
                    .bg(if ok {
                        theme.success.opacity(0.14)
                    } else {
                        theme.danger.opacity(0.14)
                    })
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .text_color(if ok { theme.success } else { theme.danger })
                    .child(format!("exit {code}")),
            );
        }

        if let Some(elapsed) = format_async_task_elapsed(&row, now_unix_ms()) {
            header_left = header_left.child(
                div()
                    .flex_shrink_0()
                    .px_1p5()
                    .py_px()
                    .rounded_sm()
                    .bg(subtle_pill_bg(is_dark))
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .text_color(quiet)
                    .child(elapsed),
            );
        }

        if !row.matches.is_empty() {
            header_left = header_left.child(
                div()
                    .flex_shrink_0()
                    .px_1p5()
                    .py_px()
                    .rounded_full()
                    .bg(theme.info.opacity(0.14))
                    .text_xs()
                    .text_color(theme.info)
                    .child(format!("命中 {}", row.matches.len())),
            );
        }

        let mut header_right = h_flex().flex_shrink_0().items_center().gap_1();
        header_right = header_right
            .when_some(task_counter, |el, label| {
                el.child(
                    div()
                        .px_1()
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .text_color(theme.muted_foreground)
                        .child(label),
                )
            })
            .when_some(prev_target, |el, (s, t)| {
                el.child(
                    Button::new(named_id(format!("wb-async-prev:{tab_id}")))
                        .ghost()
                        .xsmall()
                        .tooltip("上一个后台任务")
                        .icon(Icon::new(IconName::ChevronLeft).xsmall())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.navigate_async_task_in_tab(&tab_id_prev, s.clone(), t.clone(), cx);
                        })),
                )
            })
            .when_some(next_target, |el, (s, t)| {
                el.child(
                    Button::new(named_id(format!("wb-async-next:{tab_id}")))
                        .ghost()
                        .xsmall()
                        .tooltip("下一个后台任务")
                        .icon(Icon::new(IconName::ChevronRight).xsmall())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.navigate_async_task_in_tab(&tab_id_next, s.clone(), t.clone(), cx);
                        })),
                )
            })
            .child(
                Button::new(named_id(format!("wb-async-refresh:{tab_id}")))
                    .ghost()
                    .xsmall()
                    .tooltip("刷新任务状态与输出")
                    .icon(Icon::new(IconName::RefreshCw).xsmall())
                    .on_click(move |_, _, cx| {
                        cards_for_refresh.update(cx, |c, cx| c.refresh(cx));
                    }),
            );
        if is_active {
            header_right = header_right.child(
                Button::new(named_id(format!("wb-async-stop:{tab_id}")))
                    .secondary()
                    .xsmall()
                    .icon(Icon::new(IconName::Square).xsmall())
                    .label(if row.status == "cancelling" {
                        "停止中…"
                    } else {
                        "停止"
                    })
                    .disabled(row.status == "cancelling")
                    .on_click(move |_, _, cx| {
                        cards_for_stop.update(cx, |c, cx| c.stop(stop_id.clone(), cx));
                    }),
            );
        }

        let header = h_flex()
            .h(px(36.))
            .px_3()
            .w_full()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .gap_2()
            .border_b_1()
            .border_color(theme.border.opacity(0.75))
            .child(header_left)
            .child(header_right);

        // ---- Scrollable Body ----
        let mut content = v_flex().w_full().gap_3();

        if let Some(err) = output_error {
            content = content.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.danger.opacity(0.35))
                    .bg(theme.danger.opacity(0.08))
                    .text_xs()
                    .text_color(theme.danger)
                    .child(Icon::new(IconName::CircleAlert).xsmall())
                    .child(err),
            );
        }

        if is_shell {
            // 1. Command content card
            let cmd_for_copy = command.clone();
            let mut cmd_card = v_flex()
                .w_full()
                .rounded_lg()
                .border_1()
                .border_color(subtle_card_border(is_dark))
                .bg(theme.sidebar)
                .overflow_hidden()
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_3()
                        .py_1p5()
                        .border_b_1()
                        .border_color(theme.border.opacity(0.6))
                        .bg(theme.secondary.opacity(0.45))
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap_2()
                                .child(
                                    Icon::new(IconName::Terminal)
                                        .xsmall()
                                        .text_color(theme.primary),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .font_medium()
                                        .text_color(theme.foreground)
                                        .child("命令内容"),
                                )
                                .when(!cwd.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .font_family(theme.mono_font_family.clone())
                                            .text_xs()
                                            .text_color(quiet)
                                            .child(abbreviate_home(&cwd)),
                                    )
                                })
                                .when_some(timeout_seconds, |el, secs| {
                                    el.child(
                                        div()
                                            .flex_shrink_0()
                                            .px_1p5()
                                            .py_px()
                                            .rounded_sm()
                                            .bg(subtle_pill_bg(is_dark))
                                            .font_family(theme.mono_font_family.clone())
                                            .text_xs()
                                            .text_color(quiet)
                                            .child(format!("超时 {secs}s")),
                                    )
                                }),
                        )
                        .when(!command.is_empty(), |el| {
                            let copied = copied_slot == Some(CopySlot::Command);
                            el.child(
                                Button::new("async-cmd-copy")
                                    .ghost()
                                    .xsmall()
                                    .icon(
                                        Icon::new(if copied {
                                            IconName::Check
                                        } else {
                                            IconName::Copy
                                        })
                                        .xsmall(),
                                    )
                                    .label(if copied { "已复制" } else { "复制" })
                                    .on_click(move |_, _, cx| {
                                        let text = cmd_for_copy.clone();
                                        cards_for_copy_cmd.update(cx, |c, cx| {
                                            c.copy_text(CopySlot::Command, text, cx);
                                        });
                                    }),
                            )
                        }),
                );

            cmd_card = cmd_card.child(
                div()
                    .id(named_id(format!("async-cmd-body:{task_id}")))
                    .w_full()
                    .max_h(px(160.))
                    .px_3()
                    .py_2()
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .line_height(px(19.))
                    .text_color(if command.is_empty() {
                        theme.muted_foreground
                    } else {
                        theme.foreground
                    })
                    .restrict_scroll_to_axis()
                    .overflow_y_scrollbar()
                    .child(if command.is_empty() {
                        div().child("（未记录命令原文）").into_any_element()
                    } else {
                        selectable_text(named_id(format!("async-cmd-sel:{task_id}")), command)
                            .into_any_element()
                    }),
            );
            content = content.child(cmd_card);

            // 2. Standard Output card
            {
                let copied = copied_slot == Some(CopySlot::Stdout);
                let mut stdout_card = v_flex()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(subtle_card_border(is_dark))
                    .bg(theme.sidebar)
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .px_3()
                            .py_1p5()
                            .border_b_1()
                            .border_color(theme.border.opacity(0.6))
                            .bg(theme.secondary.opacity(0.45))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_medium()
                                            .text_color(theme.foreground)
                                            .child("标准输出"),
                                    )
                                    .child(
                                        div()
                                            .px_1p5()
                                            .py_px()
                                            .rounded_sm()
                                            .bg(subtle_pill_bg(is_dark))
                                            .font_family(theme.mono_font_family.clone())
                                            .text_xs()
                                            .text_color(quiet)
                                            .child(format_stream_bytes(stdout_bytes)),
                                    ),
                            )
                            .when(has_stdout, |el| {
                                el.child(
                                    Button::new("async-stdout-copy")
                                        .ghost()
                                        .xsmall()
                                        .icon(
                                            Icon::new(if copied {
                                                IconName::Check
                                            } else {
                                                IconName::Copy
                                            })
                                            .xsmall(),
                                        )
                                        .label(if copied { "已复制" } else { "复制" })
                                        .on_click(move |_, _, cx| {
                                            cards_for_copy_out.update(cx, |c, cx| {
                                                let clean = strip_ansi(&c.output.stdout);
                                                c.copy_text(CopySlot::Stdout, clean, cx);
                                            });
                                        }),
                                )
                            }),
                    );

                let body: gpui::AnyElement = if !has_stdout {
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(if !output_loaded {
                            "正在读取标准输出…"
                        } else if is_active {
                            "等待标准输出…"
                        } else {
                            "暂无标准输出"
                        })
                        .into_any_element()
                } else {
                    selectable_ansi_text(
                        named_id(format!("async-wb-stdout:{task_id}")),
                        &cards.output.stdout,
                        is_dark,
                        theme.foreground,
                        theme.sidebar,
                    )
                    .into_any_element()
                };

                stdout_card = stdout_card.child(
                    div()
                        .w_full()
                        .px_3()
                        .py_2()
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .line_height(px(19.))
                        .text_color(theme.foreground)
                        .child(body),
                );
                content = content.child(stdout_card);
            }

            // 3. Standard Error card
            {
                let copied = copied_slot == Some(CopySlot::Stderr);
                let stderr_label_color = if row.status == "failed" {
                    theme.danger
                } else if row.status == "timed_out" || stderr_bytes > 0 {
                    theme.warning
                } else {
                    theme.muted_foreground
                };
                let stderr_body_color = if has_stderr && !has_ansi(&cards.output.stderr) && row.status == "failed" {
                    theme.danger
                } else {
                    theme.foreground
                };

                let mut stderr_card = v_flex()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(subtle_card_border(is_dark))
                    .bg(theme.sidebar)
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .px_3()
                            .py_1p5()
                            .border_b_1()
                            .border_color(theme.border.opacity(0.6))
                            .bg(theme.secondary.opacity(0.45))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_medium()
                                            .text_color(stderr_label_color)
                                            .child("标准错误"),
                                    )
                                    .child(
                                        div()
                                            .px_1p5()
                                            .py_px()
                                            .rounded_sm()
                                            .bg(subtle_pill_bg(is_dark))
                                            .font_family(theme.mono_font_family.clone())
                                            .text_xs()
                                            .text_color(quiet)
                                            .child(format_stream_bytes(stderr_bytes)),
                                    ),
                            )
                            .when(has_stderr, |el| {
                                el.child(
                                    Button::new("async-stderr-copy")
                                        .ghost()
                                        .xsmall()
                                        .icon(
                                            Icon::new(if copied {
                                                IconName::Check
                                            } else {
                                                IconName::Copy
                                            })
                                            .xsmall(),
                                        )
                                        .label(if copied { "已复制" } else { "复制" })
                                        .on_click(move |_, _, cx| {
                                            cards_for_copy_err.update(cx, |c, cx| {
                                                let clean = strip_ansi(&c.output.stderr);
                                                c.copy_text(CopySlot::Stderr, clean, cx);
                                            });
                                        }),
                                )
                            }),
                    );

                let body: gpui::AnyElement = if !has_stderr {
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(if !output_loaded {
                            "正在读取标准错误…"
                        } else if is_active {
                            "等待标准错误输出…"
                        } else {
                            "暂无标准错误输出"
                        })
                        .into_any_element()
                } else {
                    selectable_ansi_text(
                        named_id(format!("async-wb-stderr:{task_id}")),
                        &cards.output.stderr,
                        is_dark,
                        stderr_body_color,
                        theme.sidebar,
                    )
                    .into_any_element()
                };

                stderr_card = stderr_card.child(
                    div()
                        .w_full()
                        .px_3()
                        .py_2()
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .line_height(px(19.))
                        .text_color(stderr_body_color)
                        .child(body),
                );
                content = content.child(stderr_card);
            }
        } else {
            // Non-shell background task (e.g. browser_agent / computer_agent)
            if !row.action.trim().is_empty() {
                content = content.child(
                    v_flex()
                        .w_full()
                        .p_3()
                        .gap_1()
                        .rounded_lg()
                        .border_1()
                        .border_color(subtle_card_border(is_dark))
                        .bg(theme.sidebar)
                        .child(
                            div()
                                .text_xs()
                                .font_medium()
                                .text_color(theme.muted_foreground)
                                .child("当前进度"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.foreground)
                                .child(row.action.clone()),
                        ),
                );
            }

            if let Some(usage) = row.usage.as_ref()
                && let Some(total) = usage["totalTokens"].as_u64()
            {
                let input = usage["inputTokens"].as_u64().unwrap_or(0);
                let output = usage["outputTokens"].as_u64().unwrap_or(0);
                content = content.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .px_3()
                        .py_2()
                        .rounded_lg()
                        .border_1()
                        .border_color(subtle_card_border(is_dark))
                        .bg(theme.sidebar)
                        .text_xs()
                        .child(div().text_color(theme.muted_foreground).child("模型用量"))
                        .child(
                            div()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.foreground)
                                .child(format!(
                                    "{total} tokens（输入 {input} / 输出 {output}）"
                                )),
                        ),
                );
            }

            if shots_len > 0 {
                content = content.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .px_3()
                        .py_2()
                        .rounded_lg()
                        .border_1()
                        .border_color(subtle_card_border(is_dark))
                        .bg(theme.sidebar)
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .text_xs()
                                .text_color(theme.foreground)
                                .child(Icon::new(IconName::Image).xsmall())
                                .child(format!("已捕获 {shots_len} 张执行截图")),
                        )
                        .child(
                            Button::new("async-wb-shots")
                                .secondary()
                                .xsmall()
                                .label("查看大图")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open_async_task_shots(cx);
                                })),
                        ),
                );
            }

            let copied = copied_slot == Some(CopySlot::Summary);
            content = content.child(
                v_flex()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(subtle_card_border(is_dark))
                    .bg(theme.sidebar)
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .px_3()
                            .py_1p5()
                            .border_b_1()
                            .border_color(theme.border.opacity(0.6))
                            .bg(theme.secondary.opacity(0.45))
                            .child(
                                div()
                                    .text_xs()
                                    .font_medium()
                                    .text_color(theme.foreground)
                                    .child("执行输出"),
                            )
                            .when(!summary_text.is_empty(), |el| {
                                el.child(
                                    Button::new("async-summary-copy")
                                        .ghost()
                                        .xsmall()
                                        .icon(
                                            Icon::new(if copied {
                                                IconName::Check
                                            } else {
                                                IconName::Copy
                                            })
                                            .xsmall(),
                                        )
                                        .label(if copied { "已复制" } else { "复制" })
                                        .on_click(move |_, _, cx| {
                                            cards_for_copy_sum.update(cx, |c, cx| {
                                                let clean = strip_ansi(&c.output.summary);
                                                c.copy_text(CopySlot::Summary, clean, cx);
                                            });
                                        }),
                                )
                            }),
                    )
                    .child(
                        div()
                            .w_full()
                            .px_3()
                            .py_2()
                            .font_family(theme.mono_font_family.clone())
                            .text_xs()
                            .line_height(px(19.))
                            .text_color(theme.foreground)
                            .child(if summary_text.is_empty() {
                                div()
                                    .text_color(theme.muted_foreground)
                                    .child(if is_active {
                                        "后台任务执行中…"
                                    } else {
                                        "暂无摘要输出"
                                    })
                                    .into_any_element()
                            } else {
                                selectable_ansi_text(
                                    named_id(format!("async-wb-summary:{task_id}")),
                                    &summary_text,
                                    is_dark,
                                    theme.foreground,
                                    theme.sidebar,
                                )
                                .into_any_element()
                            }),
                    ),
            );
        }

        v_flex()
            .id(named_id(format!("wb-async-body:{task_id}")))
            .size_full()
            .min_h_0()
            .bg(theme.background)
            .child(header)
            .child(
                div()
                    .id(named_id(format!("wb-async-scroll:{task_id}")))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .p_3p5()
                    .child(content),
            )
            .into_any_element()
    }

    pub(super) fn render_shell_task_tab_body(
        &mut self,
        tab_id: &str,
        sid: &str,
        invocation_id: &str,
        call_id: &str,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let target_key = (sid.to_string(), invocation_id.to_string(), call_id.to_string());
        if self.right_wb.shell_inspector.target.as_ref() != Some(&target_key) {
            self.right_wb.shell_inspector.set_target(Some(target_key));
        }

        let Some(vm) = self.chat_vm(sid) else {
            let theme = cx.theme();
            return v_flex()
                .id(named_id(format!("wb-shell-empty:{tab_id}")))
                .size_full()
                .min_h_0()
                .bg(theme.background)
                .p_6()
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("未找到对应的会话记录"),
                )
                .into_any_element();
        };
        let vm_running = vm.running;
        let Some(tc) = vm.tool_call(invocation_id, call_id).cloned() else {
            let theme = cx.theme();
            return v_flex()
                .id(named_id(format!("wb-shell-missing:{tab_id}")))
                .size_full()
                .min_h_0()
                .bg(theme.background)
                .p_6()
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("未找到对应的终端命令记录"),
                )
                .into_any_element();
        };

        let is_running = !tc.completed && vm_running;
        let is_interrupted = tc.is_interrupted_result() || (!tc.completed && !vm_running);
        if is_running
            && !self.right_wb.shell_inspector.pending
            && (!self.right_wb.shell_inspector.loaded || self.right_wb.shell_inspector.dirty)
        {
            self.fetch_inline_shell_output(cx);
        }

        let theme = cx.theme();
        let is_dark = self.is_dark;
        let quiet = quiet_text(is_dark);
        let card_border = subtle_card_border(is_dark);

        let args = tc.args.as_ref();
        let command = args
            .and_then(|a| a.get("command"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let cwd = args
            .and_then(|a| a.get("working_directory"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let timeout_seconds = args
            .and_then(|a| a.get("timeout_seconds"))
            .and_then(|v| v.as_u64());
        let background_arg = args.and_then(|a| a.get("background")).and_then(|v| v.as_bool());
        let extra_params: Vec<(String, String)> = args
            .and_then(|a| a.as_object())
            .map(|obj| {
                obj.iter()
                    .filter(|(k, _)| {
                        !matches!(
                            k.as_str(),
                            "command" | "working_directory" | "timeout_seconds" | "background"
                        )
                    })
                    .map(|(k, v)| {
                        let val = match v {
                            serde_json::Value::String(s) => s.clone(),
                            other => other.to_string(),
                        };
                        (k.clone(), val)
                    })
                    .collect()
            })
            .unwrap_or_default();

        let result = tc.result.as_ref();
        let exit_code = result.and_then(|r| r.get("exit_code")).and_then(|v| v.as_i64());
        let timed_out = result
            .and_then(|r| r.get("timed_out"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let truncated = result
            .and_then(|r| r.get("truncated"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let error_text = result
            .and_then(|r| r.get("error"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let interrupted_by = result
            .and_then(|r| r.get("interrupted_by"))
            .and_then(|v| v.as_str())
            .map(str::to_owned);

        let result_stdout = result
            .and_then(|r| r.get("stdout").or_else(|| r.get("stdout_tail")))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let result_stderr = result
            .and_then(|r| r.get("stderr").or_else(|| r.get("stderr_tail")))
            .and_then(|v| v.as_str())
            .unwrap_or("");

        let inspector = &self.right_wb.shell_inspector;
        let live_stdout = if tc.completed {
            if !result_stdout.is_empty() {
                result_stdout
            } else if is_interrupted {
                inspector.stdout.as_str()
            } else {
                ""
            }
        } else {
            inspector.stdout.as_str()
        };
        let live_stderr = if tc.completed {
            if !result_stderr.is_empty() {
                result_stderr
            } else if is_interrupted {
                inspector.stderr.as_str()
            } else {
                ""
            }
        } else {
            inspector.stderr.as_str()
        };
        let stdout_bytes = if tc.completed {
            live_stdout.len() as u64
        } else {
            inspector.stdout_total.max(live_stdout.len() as u64)
        };
        let stderr_bytes = if tc.completed {
            live_stderr.len() as u64
        } else {
            inspector.stderr_total.max(live_stderr.len() as u64)
        };
        let has_stdout = !live_stdout.is_empty();
        let has_stderr = !live_stderr.is_empty();
        let output_loaded = tc.completed || inspector.loaded;
        let copied_slot = inspector.copied.map(|(slot, _)| slot);
        let live_status = inspector.live_status.as_str();

        let (status_label, status_key) = if is_running {
            if live_status == "queued" {
                ("排队中", "queued")
            } else {
                ("运行中", "running")
            }
        } else if is_interrupted {
            ("已停止", "interrupted")
        } else if timed_out {
            ("已超时", "timed_out")
        } else if error_text.is_some() || exit_code.is_some_and(|c| c != 0) {
            ("失败", "failed")
        } else {
            ("已完成", "succeeded")
        };
        let (badge_bg, badge_fg) = status_badge_colors(status_key, theme);

        // ---- Pinned Header ----
        let is_bg_arg = background_arg == Some(true);
        let header_title = if is_bg_arg { "后台命令" } else { "前台命令" };
        let header_icon = if is_bg_arg {
            IconName::Clock
        } else {
            IconName::Terminal
        };
        let mut header_left = h_flex()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .items_center()
            .gap_1p5()
            .child(if is_running {
                Spinner::new().xsmall().color(theme.primary).into_any_element()
            } else {
                Icon::new(header_icon)
                    .xsmall()
                    .text_color(theme.primary)
                    .into_any_element()
            })
            .child(
                div()
                    .text_xs()
                    .font_semibold()
                    .text_color(theme.foreground)
                    .truncate()
                    .child(header_title),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .px_1p5()
                    .py_px()
                    .rounded_full()
                    .bg(badge_bg)
                    .text_xs()
                    .font_medium()
                    .text_color(badge_fg)
                    .child(status_label),
            );

        if timed_out {
            header_left = header_left.child(
                div()
                    .flex_shrink_0()
                    .px_1p5()
                    .py_px()
                    .rounded_sm()
                    .bg(theme.warning.opacity(0.16))
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .text_color(theme.warning)
                    .child("timeout"),
            );
        }
        if let Some(code) = exit_code {
            let ok = code == 0;
            header_left = header_left.child(
                div()
                    .flex_shrink_0()
                    .px_1p5()
                    .py_px()
                    .rounded_sm()
                    .bg(if ok {
                        theme.success.opacity(0.14)
                    } else {
                        theme.danger.opacity(0.14)
                    })
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .text_color(if ok { theme.success } else { theme.danger })
                    .child(format!("exit {code}")),
            );
        }
        if truncated {
            header_left = header_left.child(
                div()
                    .flex_shrink_0()
                    .px_1p5()
                    .py_px()
                    .rounded_sm()
                    .bg(theme.warning.opacity(0.14))
                    .text_xs()
                    .text_color(theme.warning)
                    .child("输出已截断"),
            );
        }

        let header = h_flex()
            .h(px(36.))
            .px_3()
            .w_full()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .gap_2()
            .border_b_1()
            .border_color(theme.border.opacity(0.75))
            .child(header_left)
            .when(is_running, |el| {
                el.child(
                    h_flex().flex_shrink_0().items_center().gap_1().child(
                        Button::new(named_id(format!("wb-shell-refresh:{tab_id}")))
                            .ghost()
                            .xsmall()
                            .tooltip("刷新实时输出")
                            .icon(Icon::new(IconName::RefreshCw).xsmall())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.fetch_inline_shell_output(cx);
                            })),
                    ),
                )
            });

        // ---- Scrollable Body ----
        let mut content = v_flex().w_full().gap_3();

        if let Some(err) = error_text.as_ref() {
            let banner_color = if is_interrupted {
                theme.warning
            } else {
                theme.danger
            };
            let title = if interrupted_by.as_deref() == Some("steer") {
                format!("已因新指令中断：{err}")
            } else {
                err.clone()
            };
            content = content.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(banner_color.opacity(0.35))
                    .bg(banner_color.opacity(0.08))
                    .text_xs()
                    .text_color(banner_color)
                    .child(Icon::new(IconName::CircleAlert).xsmall())
                    .child(title),
            );
        }

        // 1. Command & Parameters Card
        let sid_copy_cmd = sid.to_string();
        let inv_copy_cmd = invocation_id.to_string();
        let call_copy_cmd = call_id.to_string();
        let mut param_pills = h_flex()
            .w_full()
            .flex_wrap()
            .items_center()
            .gap_1p5()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(theme.border.opacity(0.5))
            .bg(theme.secondary.opacity(0.22));
        let make_param_chip = |label: &str, value: String, mono: bool| {
            h_flex()
                .items_center()
                .gap_1()
                .px_1p5()
                .py_0p5()
                .rounded_sm()
                .bg(subtle_pill_bg(is_dark))
                .border_1()
                .border_color(card_border.opacity(0.75))
                .text_xs()
                .child(div().text_color(theme.muted_foreground).child(label.to_owned()))
                .child(
                    div()
                        .when(mono, |el| el.font_family(theme.mono_font_family.clone()))
                        .text_color(theme.foreground)
                        .child(value),
                )
        };
        let timeout_text = match timeout_seconds {
            Some(secs) => format!("{secs}s"),
            None => "180s (默认)".to_string(),
        };
        param_pills = param_pills
            .child(make_param_chip("超时", timeout_text, true))
            .child(make_param_chip(
                "模式",
                match background_arg {
                    Some(true) => "后台".to_string(),
                    _ => "前台同步".to_string(),
                },
                false,
            ));
        if tc.name != "shell" {
            param_pills = param_pills.child(make_param_chip("工具", tc.name.clone(), true));
        }
        if !cwd.is_empty() {
            let full_cwd = cwd.clone();
            param_pills = param_pills.child(
                h_flex()
                    .id(named_id(format!("shell-cwd-chip:{invocation_id}:{call_id}")))
                    .max_w_full()
                    .items_center()
                    .gap_1()
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .bg(subtle_pill_bg(is_dark))
                    .border_1()
                    .border_color(card_border.opacity(0.75))
                    .text_xs()
                    .tooltip(move |window, cx| Tooltip::new(full_cwd.clone()).build(window, cx))
                    .child(div().flex_shrink_0().text_color(theme.muted_foreground).child("目录"))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(theme.mono_font_family.clone())
                            .text_color(theme.foreground)
                            .child(abbreviate_home(&cwd)),
                    ),
            );
        }
        for (k, v) in extra_params {
            param_pills = param_pills.child(make_param_chip(&k, v, true));
        }

        let cmd_card = v_flex()
            .w_full()
            .rounded_lg()
            .border_1()
            .border_color(card_border)
            .bg(theme.sidebar)
            .overflow_hidden()
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_1p5()
                    .border_b_1()
                    .border_color(theme.border.opacity(0.6))
                    .bg(theme.secondary.opacity(0.45))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_2()
                            .child(
                                Icon::new(IconName::Terminal)
                                    .xsmall()
                                    .text_color(theme.primary),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_medium()
                                    .text_color(theme.foreground)
                                    .child("命令与参数"),
                            ),
                    )
                    .when(!command.is_empty(), |el| {
                        let copied = copied_slot == Some(CopySlot::Command);
                        el.child(
                            Button::new("shell-wb-cmd-copy")
                                .ghost()
                                .xsmall()
                                .icon(
                                    Icon::new(if copied {
                                        IconName::Check
                                    } else {
                                        IconName::Copy
                                    })
                                    .xsmall(),
                                )
                                .label(if copied { "已复制" } else { "复制" })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(cmd) = this
                                        .chat_vm(&sid_copy_cmd)
                                        .and_then(|vm| vm.tool_call(&inv_copy_cmd, &call_copy_cmd))
                                        .and_then(|tc| tc.args.as_ref()?.get("command")?.as_str())
                                        .map(str::to_owned)
                                    {
                                        this.copy_shell_inspector_text(CopySlot::Command, cmd, cx);
                                    }
                                })),
                        )
                    }),
            )
            .child(param_pills)
            .child(
                div()
                    .id(named_id(format!("shell-wb-cmd:{invocation_id}:{call_id}")))
                    .w_full()
                    .max_h(px(200.))
                    .px_3()
                    .py_2()
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .line_height(px(19.))
                    .text_color(if command.is_empty() {
                        theme.muted_foreground
                    } else {
                        theme.foreground
                    })
                    .restrict_scroll_to_axis()
                    .overflow_y_scrollbar()
                    .child(if command.is_empty() {
                        div().child("（未记录命令原文）").into_any_element()
                    } else {
                        selectable_text(
                            named_id(format!("shell-wb-cmd-sel:{invocation_id}:{call_id}")),
                            command,
                        )
                        .into_any_element()
                    }),
            );
        content = content.child(cmd_card);

        // 2. Standard Output Card
        {
            let copied = copied_slot == Some(CopySlot::Stdout);
            let sid_copy = sid.to_string();
            let inv_copy = invocation_id.to_string();
            let call_copy = call_id.to_string();
            let body: gpui::AnyElement = if !has_stdout {
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(if !output_loaded {
                        "正在读取标准输出…"
                    } else if is_running {
                        "等待标准输出…"
                    } else {
                        "暂无标准输出"
                    })
                    .into_any_element()
            } else {
                selectable_ansi_text(
                    named_id(format!("shell-wb-stdout:{invocation_id}:{call_id}")),
                    live_stdout,
                    is_dark,
                    theme.foreground,
                    theme.sidebar,
                )
                .into_any_element()
            };

            let stdout_card = v_flex()
                .w_full()
                .rounded_lg()
                .border_1()
                .border_color(card_border)
                .bg(theme.sidebar)
                .overflow_hidden()
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_3()
                        .py_1p5()
                        .border_b_1()
                        .border_color(theme.border.opacity(0.6))
                        .bg(theme.secondary.opacity(0.45))
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_medium()
                                        .text_color(theme.foreground)
                                        .child("标准输出"),
                                )
                                .child(
                                    div()
                                        .px_1p5()
                                        .py_px()
                                        .rounded_sm()
                                        .bg(subtle_pill_bg(is_dark))
                                        .font_family(theme.mono_font_family.clone())
                                        .text_xs()
                                        .text_color(quiet)
                                        .child(format_stream_bytes(stdout_bytes)),
                                ),
                        )
                        .when(has_stdout, |el| {
                            el.child(
                                Button::new("shell-wb-stdout-copy")
                                    .ghost()
                                    .xsmall()
                                    .icon(
                                        Icon::new(if copied {
                                            IconName::Check
                                        } else {
                                            IconName::Copy
                                        })
                                        .xsmall(),
                                    )
                                    .label(if copied { "已复制" } else { "复制" })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let text = this
                                            .chat_vm(&sid_copy)
                                            .and_then(|vm| vm.tool_call(&inv_copy, &call_copy))
                                            .and_then(|tc| {
                                                if tc.completed {
                                                    tc.result
                                                        .as_ref()?
                                                        .get("stdout")
                                                        .or_else(|| {
                                                            tc.result.as_ref()?.get("stdout_tail")
                                                        })
                                                        .and_then(|v| v.as_str())
                                                        .filter(|s| !s.is_empty())
                                                        .map(str::to_owned)
                                                } else {
                                                    None
                                                }
                                            })
                                            .unwrap_or_else(|| {
                                                this.right_wb.shell_inspector.stdout.clone()
                                            });
                                        let clean = strip_ansi(&text);
                                        this.copy_shell_inspector_text(CopySlot::Stdout, clean, cx);
                                    })),
                            )
                        }),
                )
                .child(
                    div()
                        .w_full()
                        .px_3()
                        .py_2()
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .line_height(px(19.))
                        .text_color(theme.foreground)
                        .child(body),
                );
            content = content.child(stdout_card);
        }

        // 3. Standard Error Card
        {
            let copied = copied_slot == Some(CopySlot::Stderr);
            let sid_copy = sid.to_string();
            let inv_copy = invocation_id.to_string();
            let call_copy = call_id.to_string();
            let failed_status = status_key == "failed";
            let stderr_label_color = if failed_status {
                theme.danger
            } else if timed_out || stderr_bytes > 0 {
                theme.warning
            } else {
                theme.muted_foreground
            };
            let stderr_body_color =
                if has_stderr && !has_ansi(live_stderr) && failed_status {
                    theme.danger
                } else {
                    theme.foreground
                };

            let body: gpui::AnyElement = if !has_stderr {
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(if !output_loaded {
                        "正在读取标准错误…"
                    } else if is_running {
                        "等待标准错误输出…"
                    } else {
                        "暂无标准错误输出"
                    })
                    .into_any_element()
            } else {
                selectable_ansi_text(
                    named_id(format!("shell-wb-stderr:{invocation_id}:{call_id}")),
                    live_stderr,
                    is_dark,
                    stderr_body_color,
                    theme.sidebar,
                )
                .into_any_element()
            };

            let stderr_card = v_flex()
                .w_full()
                .rounded_lg()
                .border_1()
                .border_color(card_border)
                .bg(theme.sidebar)
                .overflow_hidden()
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_3()
                        .py_1p5()
                        .border_b_1()
                        .border_color(theme.border.opacity(0.6))
                        .bg(theme.secondary.opacity(0.45))
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_medium()
                                        .text_color(stderr_label_color)
                                        .child("标准错误"),
                                )
                                .child(
                                    div()
                                        .px_1p5()
                                        .py_px()
                                        .rounded_sm()
                                        .bg(subtle_pill_bg(is_dark))
                                        .font_family(theme.mono_font_family.clone())
                                        .text_xs()
                                        .text_color(quiet)
                                        .child(format_stream_bytes(stderr_bytes)),
                                ),
                        )
                        .when(has_stderr, |el| {
                            el.child(
                                Button::new("shell-wb-stderr-copy")
                                    .ghost()
                                    .xsmall()
                                    .icon(
                                        Icon::new(if copied {
                                            IconName::Check
                                        } else {
                                            IconName::Copy
                                        })
                                        .xsmall(),
                                    )
                                    .label(if copied { "已复制" } else { "复制" })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let text = this
                                            .chat_vm(&sid_copy)
                                            .and_then(|vm| vm.tool_call(&inv_copy, &call_copy))
                                            .and_then(|tc| {
                                                if tc.completed {
                                                    tc.result
                                                        .as_ref()?
                                                        .get("stderr")
                                                        .or_else(|| {
                                                            tc.result.as_ref()?.get("stderr_tail")
                                                        })
                                                        .and_then(|v| v.as_str())
                                                        .filter(|s| !s.is_empty())
                                                        .map(str::to_owned)
                                                } else {
                                                    None
                                                }
                                            })
                                            .unwrap_or_else(|| {
                                                this.right_wb.shell_inspector.stderr.clone()
                                            });
                                        let clean = strip_ansi(&text);
                                        this.copy_shell_inspector_text(CopySlot::Stderr, clean, cx);
                                    })),
                            )
                        }),
                )
                .child(
                    div()
                        .w_full()
                        .px_3()
                        .py_2()
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .line_height(px(19.))
                        .text_color(stderr_body_color)
                        .child(body),
                );
            content = content.child(stderr_card);
        }

        v_flex()
            .id(named_id(format!("wb-shell-body:{invocation_id}:{call_id}")))
            .size_full()
            .min_h_0()
            .bg(theme.background)
            .child(header)
            .child(
                div()
                    .id(named_id(format!("wb-shell-scroll:{invocation_id}:{call_id}")))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .p_3p5()
                    .child(content),
            )
            .into_any_element()
    }
}

// Status and byte offsets advance independently. A late snapshot must not
// reopen a terminal task or rewind an output stream between revisions.
fn merge_view(old: &AsyncTaskView, mut next: AsyncTaskView) -> AsyncTaskView {
    if old.session_id != next.session_id || old.task_id != next.task_id {
        return next;
    }
    let stdout = old.stdout_bytes.max(next.stdout_bytes);
    let stderr = old.stderr_bytes.max(next.stderr_bytes);
    let command = if next.command.is_empty() {
        old.command.clone()
    } else {
        next.command.clone()
    };
    let cwd = if next.working_directory.is_empty() {
        old.working_directory.clone()
    } else {
        next.working_directory.clone()
    };
    let timeout_seconds = next.timeout_seconds.or(old.timeout_seconds);
    let started_at = if next.started_at == 0 {
        old.started_at
    } else {
        next.started_at
    };
    if old.revision > next.revision || (old.finished_at.is_some() && next.finished_at.is_none()) {
        next = old.clone();
    }
    next.stdout_bytes = stdout;
    next.stderr_bytes = stderr;
    if next.command.is_empty() {
        next.command = command;
    }
    if next.working_directory.is_empty() {
        next.working_directory = cwd;
    }
    if next.timeout_seconds.is_none() {
        next.timeout_seconds = timeout_seconds;
    }
    if next.started_at == 0 {
        next.started_at = started_at;
    }
    next
}

fn valid_shot(path: &str, prefix: &str) -> bool {
    let Some((id, ext)) = path.strip_prefix(prefix).and_then(|s| s.rsplit_once('.')) else {
        return false;
    };
    id.len() == 36
        && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
        && matches!(ext, "png" | "jpg" | "jpeg" | "webp" | "gif")
}

/// Trims a rolling output tail to at most `max_bytes`, preferring a newline
/// boundary so ANSI escape sequences at the start of a line are not sliced in half.
fn trim_tail_window(tail: &mut String, max_bytes: usize) {
    if tail.len() <= max_bytes {
        return;
    }
    let min_cut = tail.ceil_char_boundary(tail.len() - max_bytes);
    let cut = tail[min_cut..]
        .find('\n')
        .map(|rel| min_cut + rel + 1)
        .filter(|&pos| pos < tail.len())
        .unwrap_or(min_cut);
    tail.drain(..cut);
}

pub(super) fn async_tool_display(tool: &str) -> (&str, IconName) {
    match tool {
        "shell" | "bash" | "bash_session" => ("后台命令", IconName::Terminal),
        "browser_agent" => ("后台浏览器", IconName::Globe),
        "computer_agent" => ("后台桌面", IconName::Laptop),
        other => (other, IconName::Wrench),
    }
}

fn format_stream_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn format_running_elapsed_ms(ms: u64) -> String {
    let total_secs = ms / 1000;
    if total_secs < 1 {
        "<1s".to_string()
    } else if total_secs < 60 {
        format!("{total_secs}s")
    } else {
        let mins = total_secs / 60;
        let secs = total_secs % 60;
        format!("{mins}m {secs}s")
    }
}

fn format_async_task_elapsed(row: &AsyncTaskView, now_ms: u64) -> Option<String> {
    if row.started_at == 0 {
        return None;
    }
    match row.finished_at {
        Some(finished) if finished > 0 => Some(format!(
            "耗时 {}",
            format_elapsed_ms(finished.saturating_sub(row.started_at))
        )),
        _ => Some(format!(
            "耗时 {}",
            format_running_elapsed_ms(now_ms.saturating_sub(row.started_at))
        )),
    }
}

fn format_async_task_meta_text(row: &AsyncTaskView, now_ms: u64) -> String {
    let mut parts = Vec::new();
    if let Some(elapsed) = format_async_task_elapsed(row, now_ms) {
        parts.push(elapsed);
    }
    if row.tool == "shell" {
        if row.stdout_bytes > 0 {
            parts.push(format!("out {}", format_stream_bytes(row.stdout_bytes)));
        }
        if row.stderr_bytes > 0 {
            parts.push(format!("err {}", format_stream_bytes(row.stderr_bytes)));
        }
    }
    parts.join(" · ")
}

fn status_badge_colors(status: &str, theme: &gpui_component::Theme) -> (gpui::Hsla, gpui::Hsla) {
    match status {
        "running" => (theme.primary.opacity(0.12), theme.primary),
        "succeeded" => (theme.success.opacity(0.14), theme.success),
        "failed" => (theme.danger.opacity(0.14), theme.danger),
        "cancelling" | "timed_out" | "partial" | "interrupted" => {
            (theme.warning.opacity(0.15), theme.warning)
        }
        _ => (theme.muted, theme.muted_foreground),
    }
}

fn apply_shell_chunk(
    buf: &mut String,
    cursor: &mut Option<u64>,
    total: &mut u64,
    prev_cursor: Option<u64>,
    chunk: &serde_json::Value,
) -> bool {
    let from = chunk["from"].as_u64();
    if prev_cursor.is_none() || from != prev_cursor || chunk["gap"] == true {
        *buf = if from.unwrap_or(0) > 0 {
            "…\n".into()
        } else {
            String::new()
        };
    }
    if let Some(text) = chunk["text"].as_str() {
        buf.push_str(text);
    }
    trim_tail_window(buf, TAIL_WINDOW_BYTES);
    let total_bytes = chunk["totalBytes"].as_u64().unwrap_or(0);
    *total = (*total).max(total_bytes);
    let next = chunk["next"].as_u64();
    *cursor = next.filter(|p| p.saturating_add(4096) >= total_bytes);
    // One coalesced SSE event may cover many pages. Catch up with the next
    // page or jump to the tail. Never spin on a partial UTF-8 character.
    prev_cursor.is_some()
        && matches!((from, next), (Some(start), Some(end)) if start < end && end < total_bytes)
}

enum FetchedOutput {
    Shell {
        stdout: anyhow::Result<serde_json::Value>,
        stderr: anyhow::Result<serde_json::Value>,
    },
    Generic(anyhow::Result<serde_json::Value>),
}

impl FetchedOutput {
    async fn fetch_unlisted(api: &ApiClient, sid: &str, id: &str) -> Self {
        // Without a stream parameter the daemon returns stdout for shell tasks.
        let output = api.async_output(sid, id, false, false, None).await;
        if let Ok(chunk) = &output
            && chunk["task"]["sessionId"] == sid
            && chunk["task"]["taskId"] == id
            && chunk["task"]["tool"] == "shell"
        {
            return Self::Shell {
                stdout: output,
                stderr: api.async_output(sid, id, true, true, None).await,
            };
        }
        Self::Generic(output)
    }
}

impl Cards {
    pub(super) fn set_open(&mut self, task_id: Option<String>, cx: &mut Context<Self>) {
        let next = task_id.unwrap_or_default();
        if self.open == next {
            return;
        }
        self.open = next;
        self.output.clear();
        if !self.open.is_empty() {
            self.fetch(false, cx);
        }
        cx.notify();
    }

    pub(super) fn ensure_open(&mut self, task_id: String, cx: &mut Context<Self>) {
        if self.open == task_id {
            return;
        }
        self.open = task_id;
        self.output.clear();
        if !self.open.is_empty() {
            self.fetch(false, cx);
        }
    }

    pub(super) fn receive(&mut self, task: AsyncTaskView, cx: &mut Context<Self>) {
        if task.session_id != self.sid
            || self.generation != self.api.generation()
            || !is_shell_async_task(&task)
        {
            return;
        }
        let show = self.open == task.task_id;
        if let Some(row) = self.rows.iter_mut().find(|r| r.task_id == task.task_id) {
            let task = merge_view(row, task);
            if *row == task {
                return;
            }
            let redraw = row.status != task.status
                || row.action != task.action
                || row.matches != task.matches
                || row.usage != task.usage
                || row.screenshot_count != task.screenshot_count
                || row.stdout_bytes != task.stdout_bytes
                || row.stderr_bytes != task.stderr_bytes
                || row.exit_code != task.exit_code
                || row.started_at != task.started_at
                || row.finished_at != task.finished_at;
            *row = task;
            self.sync_elapsed_ticker(cx);
            if redraw {
                cx.notify();
            }
        } else {
            self.rows.insert(0, task);
            self.rows.truncate(64);
            self.sync_elapsed_ticker(cx);
            cx.notify();
        }
        if show {
            self.fetch(false, cx);
        }
    }

    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.fetch(true, cx);
    }

    fn sync_elapsed_ticker(&mut self, cx: &mut Context<Self>) {
        let has_active = self
            .rows
            .iter()
            .any(|t| t.finished_at.is_none() && t.started_at > 0);
        if !has_active {
            self.elapsed_ticker = None;
            return;
        }
        if self.elapsed_ticker.is_some() {
            return;
        }
        let sid = self.sid.clone();
        let owner = self.owner.clone();
        self.elapsed_ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(1))
                    .await;
                let keep_going = this.update(cx, |cards, _| {
                    let active = cards
                        .rows
                        .iter()
                        .any(|t| t.finished_at.is_none() && t.started_at > 0);
                    if !active {
                        cards.elapsed_ticker = None;
                    }
                    active
                });
                if !matches!(keep_going, Ok(true)) {
                    break;
                }
                let _ = owner.update(cx, |app, cx| {
                    let showing_overview =
                        app.right_wb.overview_open && app.current_vm.session_id == sid;
                    let showing_list =
                        app.is_async_tasks_tab_active() && app.current_vm.session_id == sid;
                    let showing_detail = app.active_async_task_id_for(&sid).is_some();
                    if app.window_visible && (showing_overview || showing_list || showing_detail) {
                        cx.notify();
                    }
                });
            }
        }));
    }

    fn fetch(&mut self, snapshot: bool, cx: &mut Context<Self>) {
        if !snapshot && !self.snapshot_due && self.open.is_empty() {
            return;
        }
        self.snapshot_due |= snapshot;
        if self.pending {
            self.dirty = true;
            return;
        }
        self.pending = true;
        let snapshot = std::mem::take(&mut self.snapshot_due);
        let known_ids = snapshot.then(|| {
            self.rows
                .iter()
                .map(|r| r.task_id.clone())
                .collect::<Vec<_>>()
        });
        let api = self.api.clone();
        let rt = self.rt.clone();
        let sid = self.sid.clone();
        let open = self.open.clone();
        let open_is_shell = self
            .output
            .task_view(&self.rows, &open)
            .is_some_and(is_shell_async_task);
        let stdout_cursor = open_is_shell.then_some(self.output.stdout_cursor).flatten();
        let stderr_cursor = open_is_shell.then_some(self.output.stderr_cursor).flatten();
        let request_id = open.clone();
        let job = rt.spawn(async move {
            let rows = if snapshot {
                if !api.async_enabled().await {
                    return Ok::<_, anyhow::Error>((Some(Vec::new()), None));
                }
                Some(api.async_tasks(&sid).await?)
            } else {
                None
            };
            let is_shell = if open_is_shell {
                true
            } else {
                rows.as_ref()
                    .and_then(|list| list.iter().find(|r| r.task_id == request_id))
                    .is_some_and(|r| r.tool == "shell")
            };
            let fetched = if request_id.is_empty() {
                None
            } else if is_shell {
                let (stdout, stderr) = tokio::join!(
                    api.async_output(&sid, &request_id, true, false, stdout_cursor),
                    api.async_output(&sid, &request_id, true, true, stderr_cursor),
                );
                Some(FetchedOutput::Shell { stdout, stderr })
            } else {
                Some(FetchedOutput::fetch_unlisted(&api, &sid, &request_id).await)
            };
            Ok((rows, fetched))
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                if this.api.generation() != this.generation {
                    return;
                }
                let mut changed = false;
                if let Ok(Ok((rows, fetched))) = result {
                    if let (Some(mut rows), Some(known_ids)) = (rows, known_ids) {
                        rows.retain(|r| r.session_id == this.sid && is_shell_async_task(r));
                        for row in &mut rows {
                            if let Some(old) = this.rows.iter().find(|v| v.task_id == row.task_id) {
                                *row = merge_view(old, row.clone());
                            }
                        }
                        // Preserve tasks first announced via SSE while the list was in flight.
                        for row in this.rows.iter().rev() {
                            if !known_ids.contains(&row.task_id)
                                && !rows.iter().any(|r| r.task_id == row.task_id)
                            {
                                rows.insert(0, row.clone());
                            }
                        }
                        rows.truncate(64);
                        if this.rows != rows {
                            this.rows = rows;
                            changed = true;
                        }
                        this.sync_elapsed_ticker(cx);
                    }
                    if this.open == open
                        && let Some(fetched) = fetched
                    {
                        let mut next = TaskOutputState {
                            error: None,
                            loaded: true,
                            ..this.output.clone()
                        };
                        match fetched {
                            FetchedOutput::Shell { stdout, stderr } => {
                                if this.output.stdout_cursor == stdout_cursor {
                                    match stdout {
                                        Ok(chunk) if next.remember_task(&chunk, &this.sid, &open, true) => {
                                            apply_shell_chunk(
                                                &mut next.stdout,
                                                &mut next.stdout_cursor,
                                                &mut next.stdout_total,
                                                stdout_cursor,
                                                &chunk,
                                            );
                                        }
                                        Err(_) => {
                                            next.error = Some("读取输出失败或输出已过期".into());
                                            next.stdout_cursor = None;
                                        }
                                        _ => {}
                                    }
                                }
                                if this.output.stderr_cursor == stderr_cursor {
                                    match stderr {
                                        Ok(chunk) if next.remember_task(&chunk, &this.sid, &open, true) => {
                                            apply_shell_chunk(
                                                &mut next.stderr,
                                                &mut next.stderr_cursor,
                                                &mut next.stderr_total,
                                                stderr_cursor,
                                                &chunk,
                                            );
                                        }
                                        Err(_) if next.error.is_none() => {
                                            next.error = Some("读取错误流失败或输出已过期".into());
                                            next.stderr_cursor = None;
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            FetchedOutput::Generic(res) => match res {
                                Ok(chunk) if next.remember_task(&chunk, &this.sid, &open, false) => {
                                    let prefix = format!("/__tuka_async__/{}/{open}/", this.sid);
                                    next.shots = chunk["result"]["screenshots"]
                                        .as_array()
                                        .map(|paths| {
                                            paths
                                                .iter()
                                                .filter_map(|v| v.as_str())
                                                .filter(|s| valid_shot(s, &prefix))
                                                .take(32)
                                                .map(str::to_owned)
                                                .collect()
                                        })
                                        .unwrap_or_default();
                                    next.summary = chunk["result"]["summary"]
                                        .as_str()
                                        .or_else(|| chunk["text"].as_str())
                                        .unwrap_or_default()
                                        .to_owned();
                                }
                                Err(_) => {
                                    next.error = Some("读取输出失败或输出已过期".into());
                                }
                                _ => {}
                            },
                        }
                        if this.output != next {
                            this.output = next;
                            changed = true;
                        }
                    }
                }
                if changed {
                    cx.notify();
                }
                if std::mem::take(&mut this.dirty) {
                    this.fetch(false, cx)
                }
            });
        })
        .detach();
    }

    pub(super) fn stop(&mut self, id: String, cx: &mut Context<Self>) {
        let api = self.api.clone();
        let sid = self.sid.clone();
        let rt = self.rt.clone();
        if api.generation() != self.generation {
            return;
        }
        let job = rt.spawn(async move { api.cancel_task(&sid, &id).await });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                this.error = !matches!(result, Ok(Ok(())));
                this.refresh(cx);
                cx.notify()
            });
        })
        .detach();
    }

    fn copy_text(&mut self, slot: CopySlot, text: String, cx: &mut Context<Self>) {
        if text.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        let now = Instant::now();
        self.copied = Some((slot, now));
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1600))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.copied == Some((slot, now)) {
                    this.copied = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

impl Render for Cards {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active_rows: Vec<&AsyncTaskView> = self
            .rows
            .iter()
            .filter(|t| t.finished_at.is_none())
            .collect();
        if active_rows.is_empty() {
            #[cfg(feature = "timeline-bench")]
            self.banner_bounds.set(gpui::Bounds::default());
            return div().id("background-tasks").into_any_element();
        }

        let theme = cx.theme();
        let is_dark = theme.mode.is_dark();
        let quiet = quiet_text(is_dark);
        let active = active_rows.len();
        let single_preview = if active == 1 {
            let row = active_rows[0];
            if !row.command.is_empty() {
                Some(clean_shell_preview(&row.command).chars().take(60).collect::<String>())
            } else if !row.action.trim().is_empty() {
                Some(row.action.trim().chars().take(60).collect::<String>())
            } else {
                None
            }
        } else {
            None
        };

        let owner = self.owner.clone();
        #[allow(unused_mut)]
        let mut banner = h_flex()
            .id("background-tasks-banner")
            .role(Role::Button)
            .aria_label(format!("{active} 个后台任务进行中，点击查看任务列表"))
            .relative()
            .w_full()
            .px_3()
            .py_1p5()
            .justify_between()
            .items_center()
            .gap_2()
            .rounded_lg()
            .border_1()
            .border_color(subtle_card_border(is_dark))
            .bg(composer_shell_bg(is_dark))
            .cursor_pointer()
            .hover(|s| s.bg(theme.secondary.opacity(0.85)))
            .on_click(move |_, _, cx| {
                // Invoke on `TukaApp` without holding a mutable borrow on `Entity<Cards>`,
                // because `open_async_tasks_tab` refreshes `self.task_cards`.
                let _ = owner.update(cx, |app, cx| {
                    app.open_async_tasks_tab(cx);
                });
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .child(Spinner::new().xsmall().color(theme.primary))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .font_medium()
                            .text_color(theme.foreground)
                            .child(format!("{active} 个后台任务进行中…")),
                    )
                    .when_some(single_preview, |row, preview| {
                        row.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(theme.mono_font_family.clone())
                                .text_xs()
                                .text_color(quiet)
                                .child(preview),
                        )
                    }),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .text_xs()
                    .text_color(quiet)
                    .child("查看任务列表")
                    .child(
                        Icon::new(IconName::ChevronRight)
                            .xsmall()
                            .text_color(theme.muted_foreground),
                    ),
            );

        #[cfg(feature = "timeline-bench")]
        {
            let bounds_slot = self.banner_bounds.clone();
            banner = banner.child(
                gpui::canvas(
                    move |bounds, _, _| {
                        bounds_slot.set(bounds);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            );
        }

        v_flex()
            .id("background-tasks")
            .w_full()
            .pb_1p5()
            .child(banner)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn unlisted_task_uses_its_own_metadata_and_both_streams() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = ApiClient::new(crate::sidecar::DaemonEndpoint {
            base_url: format!("http://{}", listener.local_addr().unwrap()),
            token: String::new(),
            data_dir: String::new(),
            managed: false,
        });
        let server = tokio::spawn(async move {
            for (query, text) in [("", "out"), ("?stream=stderr", "err")] {
                let (conn, _) = listener.accept().await.unwrap();
                let mut conn = BufReader::new(conn);
                let mut line = String::new();
                conn.read_line(&mut line).await.unwrap();
                assert!(line.starts_with(&format!("GET /api/chat/sessions/s/async-tasks/old/output{query} ")));
                while line != "\r\n" {
                    line.clear();
                    assert!(conn.read_line(&mut line).await.unwrap() > 0);
                }
                let body = serde_json::json!({
                    "task": {"sessionId":"s", "taskId":"old", "invocationId":"inv",
                             "callId":"call", "tool":"shell", "status":"succeeded",
                             "finishedAt":10, "revision":2, "command":"cargo test"},
                    "from":0, "next":3, "totalBytes":3, "text":text
                }).to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                conn.get_mut().write_all(response.as_bytes()).await.unwrap();
            }
        });
        let FetchedOutput::Shell { stdout, stderr } =
            FetchedOutput::fetch_unlisted(&api, "s", "old").await
        else {
            panic!("expected both shell streams");
        };
        server.await.unwrap();
        let (stdout, stderr) = (stdout.unwrap(), stderr.unwrap());
        assert_eq!(stdout["text"], "out");
        assert_eq!(stderr["text"], "err");
        let mut output = TaskOutputState::default();
        assert!(!output.remember_task(&stdout, "other", "old", true));
        assert!(!output.remember_task(&stdout, "s", "new", true));
        assert!(!output.remember_task(&stdout, "s", "old", false));
        assert!(output.task.is_none());
        assert!(output.remember_task(&stdout, "s", "old", true));
        let mut page = vec![output.task.clone().unwrap(); 64];
        for (i, row) in page.iter_mut().enumerate() {
            row.task_id = format!("recent-{i}");
            row.command.clear();
        }
        assert_eq!(output.task_view(&page, "old").unwrap().command, "cargo test");
        assert!(output.task_view(&page, "missing").is_none());
        output.clear();
        assert!(output.task_view(&page, "old").is_none());
    }

    #[test]
    fn inline_shell_reconnect_resumes_without_accepting_stale_reads() {
        let mut st = ShellTaskInspectorState::default();
        st.set_target(Some(("s".into(), "inv".into(), "call".into())));
        st.loaded = true;
        st.stdout_cursor = Some(12);
        st.stderr_cursor = Some(5);
        st.pending = true;
        let old = st.request_gen;
        st.reconnect();
        assert!(!st.pending && st.dirty);
        assert_eq!((st.stdout_cursor, st.stderr_cursor), (Some(12), Some(5)));
        st.pending = true;
        st.dirty = false;
        assert!(!st.finish_request(old, false));
        assert!(st.pending && !st.dirty);
        assert!(st.finish_request(st.request_gen, true));
        assert!(!st.pending);

        // The read may also finish before the reconnect event reaches the UI.
        st.pending = true;
        assert!(!st.finish_request(st.request_gen, false));
        assert!(!st.pending && st.dirty);
        st.dirty = false;
        st.reconnect();
        assert!(st.dirty);
    }

    #[test]
    fn shell_task_inspector_state_resets_only_on_target_change() {
        let mut st = ShellTaskInspectorState::default();
        let t1 = ("s1".to_string(), "inv1".to_string(), "call1".to_string());
        let t2 = ("s1".to_string(), "inv1".to_string(), "call2".to_string());
        assert!(st.set_target(Some(t1.clone())));
        let gen1 = st.request_gen;
        st.stdout = "hello".into();
        st.stdout_cursor = Some(5);
        st.stdout_total = 5;
        st.loaded = true;
        // Same target should be a no-op and preserve streamed buffer.
        assert!(!st.set_target(Some(t1)));
        assert_eq!(st.request_gen, gen1);
        assert_eq!(st.stdout, "hello");
        // Different target overwrites cleanly and bumps request_gen.
        assert!(st.set_target(Some(t2)));
        assert_ne!(st.request_gen, gen1);
        assert!(st.stdout.is_empty());
        assert_eq!(st.stdout_cursor, None);
        assert!(!st.loaded);
    }
    #[test]
    fn inline_shell_burst_catches_up_without_another_event() {
        let mut st = ShellTaskInspectorState::default();
        let page = "x".repeat(4096);
        st.apply_chunk(
            false,
            None,
            &serde_json::json!({"from":0,"next":5,"totalBytes":5,"text":"hello"}),
        );
        assert!(!st.dirty);
        // A single event announces 12 KiB. Skip stale pages and fetch the latest tail.
        st.apply_chunk(
            false,
            Some(5),
            &serde_json::json!({
                "from":5, "next":4101, "totalBytes":12293, "text":page
            }),
        );
        st.apply_chunk(
            true,
            None,
            &serde_json::json!({"from":0,"next":3,"totalBytes":3,"text":"err"}),
        );
        assert!(std::mem::take(&mut st.dirty));
        assert_eq!(st.stdout_cursor, None);
        st.apply_chunk(
            false,
            None,
            &serde_json::json!({
                "from":8197, "next":12293, "totalBytes":12293, "text":"y".repeat(4096)
            }),
        );
        assert!(!st.dirty);
        assert_eq!(st.stdout, format!("…\n{}", "y".repeat(4096)));
        assert_eq!(st.stdout_cursor, Some(12293));

        // A smaller backlog is contiguous. A partial UTF-8 suffix must not cause a busy loop.
        st.apply_chunk(
            true,
            Some(3),
            &serde_json::json!({
                "from":3, "next":4099, "totalBytes":4102, "text":page
            }),
        );
        assert!(std::mem::take(&mut st.dirty));
        assert_eq!(st.stderr_cursor, Some(4099));
        st.apply_chunk(
            true,
            Some(4099),
            &serde_json::json!({
                "from":4099, "next":4102, "totalBytes":4102, "text":"end"
            }),
        );
        assert_eq!(st.stderr, format!("err{page}end"));
        st.apply_chunk(
            true,
            Some(4102),
            &serde_json::json!({
                "from":4102, "next":4102, "totalBytes":4103, "text":""
            }),
        );
        assert!(!st.dirty);
    }

    #[test]
    fn async_cards_preserve_terminal_and_independent_cursors() {
        let running: AsyncTaskView = serde_json::from_value(serde_json::json!({
            "sessionId":"s", "taskId":"first", "invocationId":"inv", "callId":"call",
            "tool":"shell", "status":"running", "revision":2, "stdoutBytes":20,
            "command":"cargo build", "workingDirectory":"/tmp/proj",
            "matches":[{"rule":0,"stream":"stdout","offset":8}]
        }))
        .unwrap();
        let mut next = running.clone();
        next.stdout_bytes = 10;
        next.stderr_bytes = 12;
        next.command.clear();
        let mut merged = merge_view(&running, next);
        assert_eq!((merged.stdout_bytes, merged.stderr_bytes), (20, 12));
        assert_eq!(merged.command, "cargo build");
        assert_eq!(merged.working_directory, "/tmp/proj");
        merged.finished_at = Some(3);
        merged.revision = 3;
        merged.status = "cancelled".into();
        assert_eq!(merge_view(&merged, running.clone()), merged);
        let mut other = running.clone();
        other.session_id = "other".into();
        assert_eq!(merge_view(&merged, other.clone()), other);
    }
    #[test]
    fn async_cards_bind_gallery_to_open_task() {
        let prefix = "/__tuka_async__/s/task/";
        let path = format!("{prefix}4b2c2d5a-64a7-449d-8948-90988d553ff1.png");
        assert!(valid_shot(&path, prefix));
        assert!(!valid_shot(&path, "/__tuka_async__/s/other/"));
        assert!(!valid_shot(&format!("{path}/../file.png"), prefix));
    }
    #[test]
    fn trim_tail_window_prefers_newline_boundary() {
        let mut tail = "line1\n\x1b[31merr2\x1b[0m\nline3\n".to_string();
        trim_tail_window(&mut tail, 16);
        assert_eq!(tail, "line3\n");
    }

    #[test]
    fn async_task_list_only_includes_shell_tasks() {
        let make = |tool: &str| -> AsyncTaskView {
            serde_json::from_value(serde_json::json!({
                "sessionId": "s",
                "taskId": format!("id-{tool}"),
                "invocationId": "inv",
                "callId": "call",
                "tool": tool,
                "status": "running",
                "revision": 1
            }))
            .unwrap()
        };
        assert!(is_shell_async_task(&make("shell")));
        assert!(!is_shell_async_task(&make("browser_agent")));
        assert!(!is_shell_async_task(&make("computer_agent")));
    }

    #[test]
    fn async_task_elapsed_and_meta_format_completed_and_running_tasks() {
        let mut task: AsyncTaskView = serde_json::from_value(serde_json::json!({
            "sessionId": "s",
            "taskId": "25794f",
            "invocationId": "inv",
            "callId": "call",
            "tool": "shell",
            "status": "running",
            "revision": 1,
            "startedAt": 1_000,
            "stdoutBytes": 280
        }))
        .unwrap();
        assert_eq!(
            format_async_task_elapsed(&task, 1_400).as_deref(),
            Some("耗时 <1s")
        );
        assert_eq!(
            format_async_task_elapsed(&task, 5_300).as_deref(),
            Some("耗时 4s")
        );
        assert_eq!(
            format_async_task_meta_text(&task, 5_300),
            "耗时 4s · out 280 B"
        );

        task.status = "succeeded".into();
        task.finished_at = Some(9_100);
        assert_eq!(
            format_async_task_elapsed(&task, 99_000).as_deref(),
            Some("耗时 8.1s")
        );
        assert_eq!(
            format_async_task_meta_text(&task, 99_000),
            "耗时 8.1s · out 280 B"
        );

        // Missing started_at degrades gracefully without bogus duration.
        task.started_at = 0;
        assert_eq!(format_async_task_elapsed(&task, 99_000), None);
        assert_eq!(format_async_task_meta_text(&task, 99_000), "out 280 B");
    }

    #[test]
    fn merge_view_preserves_started_at_when_update_omits_it() {
        let initial: AsyncTaskView = serde_json::from_value(serde_json::json!({
            "sessionId": "s",
            "taskId": "t1",
            "invocationId": "inv",
            "callId": "call",
            "tool": "shell",
            "status": "running",
            "revision": 1,
            "startedAt": 1_000
        }))
        .unwrap();
        let next: AsyncTaskView = serde_json::from_value(serde_json::json!({
            "sessionId": "s",
            "taskId": "t1",
            "invocationId": "inv",
            "callId": "call",
            "tool": "shell",
            "status": "succeeded",
            "revision": 2,
            "finishedAt": 9_100
        }))
        .unwrap();
        let merged = merge_view(&initial, next);
        assert_eq!(merged.started_at, 1_000);
        assert_eq!(merged.finished_at, Some(9_100));
    }
}

// Explicit cross-client replay only. The normal offline bench has neither a
// target nor a preferences path and cannot create background tasks.
#[cfg(feature = "timeline-bench")]
impl TukaApp {
    pub(crate) fn replay_start_async_fixture(
        &mut self,
        cx: &mut Context<Self>,
    ) -> tokio::task::JoinHandle<anyhow::Result<()>> {
        self.api.update_endpoint(crate::sidecar::DaemonEndpoint {
            base_url: "http://127.0.0.1:24687".into(),
            token: "q".repeat(32),
            managed: false,
            data_dir: String::new(),
        });
        self.current_vm.session_id = "chat".into();
        self.window_visible = true;
        let api = self.api.clone();
        cx.notify();
        self.rt.spawn(async move {
            let (tx, _rx) = async_channel::unbounded();
            api.run_sse(
                RunSSERequest {
                    message: "native fixture".into(),
                    session_id: Some("chat".into()),
                    project_id: None,
                    mode: None,
                    model: None,
                    chat_model: None,
                    images: vec![],
                    files: vec![],
                },
                tx,
            )
            .await
        })
    }
    pub(crate) fn replay_async_banner(&self, cx: &App) -> Option<gpui::Bounds<gpui::Pixels>> {
        let bounds = self.task_cards.as_ref()?.read(cx).banner_bounds.get();
        (bounds.size.width > px(0.) && bounds.size.height > px(0.)).then_some(bounds)
    }
    pub(crate) fn replay_open_first_async_task(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((sid, tid)) = self.task_cards.as_ref().and_then(|v| {
            let row = v.read(cx).rows.first()?;
            Some((row.session_id.clone(), row.task_id.clone()))
        }) else {
            return false;
        };
        self.open_async_task_workbench_tab(sid, tid, cx);
        true
    }
    pub(crate) fn replay_async_tail(&self, cx: &App) -> bool {
        self.task_cards
            .as_ref()
            .is_some_and(|v| v.read(cx).output.stdout.contains("READY-native"))
    }
}
