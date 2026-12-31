use super::*;
use crate::api::client::session_runs::operation;
use crate::state::session_runs::{Item, Projections, Snapshot};
use serde_json::json;

pub(super) enum RunNotice {
    Run(String),
    // A rejected submission has no run. An idle read cannot dismiss it.
    Request(String),
}

impl RunNotice {
    pub(super) fn failure(code: &str, message: &str) -> Option<String> {
        (code != "cancelled" && !message.trim().is_empty()).then(|| message.to_owned())
    }

    pub(super) fn message(&self) -> &str {
        match self {
            Self::Run(message) | Self::Request(message) => message,
        }
    }
}

#[derive(Default)]
pub(super) struct SharedRuns {
    #[cfg(feature = "timeline-bench")]
    bounds: std::rc::Rc<std::cell::RefCell<HashMap<String, gpui::Bounds<gpui::Pixels>>>>,
    pub(super) snapshots: Projections,
    uncreated: Vec<Snapshot>,
    pub(super) first_main: Option<u64>,
    pub(super) streams: HashMap<String, gpui::Task<()>>,
    pub(super) reset_runs: HashMap<String, String>,
    pub(super) submitting: HashSet<String>,
    pending_edits: HashSet<String>,
    confirmed_edits: HashSet<String>,
    pub(super) suspended: HashSet<String>,
    pub(super) deleting: HashSet<String>,
    recovery_generation: u64,
    pub(super) pending: HashMap<String, (String, RunSSERequest)>,
    pub(super) leases: HashMap<String, String>,
    pub(super) editors: HashMap<String, Entity<InputState>>,
    pub(super) edit_sessions: HashMap<String, String>,
}
impl SharedRuns {
    fn forget_edit(&mut self, id: &str) {
        self.pending_edits.remove(id);
        self.confirmed_edits.remove(id);
        self.leases.remove(id);
        self.editors.remove(id);
        self.edit_sessions.remove(id);
    }

    fn conflict(&self, sid: &str, id: &str) -> bool {
        !self.pending_edits.contains(id)
            && (!self.leases.contains_key(id)
                || !self.snapshots.0.get(sid).is_some_and(|s| {
                    s.queue
                        .iter()
                        .any(|i| i.item_id == id && i.state == "editing")
                }))
    }

    pub(super) fn remove_session(&mut self, sid: &str) {
        self.snapshots.0.remove(sid);
        self.uncreated.retain(|s| s.session_id != sid);
        self.deleting.remove(sid);
        self.streams.remove(sid);
        self.suspended.remove(sid);
        self.reset_runs.remove(sid);
        self.pending.retain(|_, (session, _)| session != sid);
        self.submitting.retain(|id| self.pending.contains_key(id));
        let edits: Vec<_> = self
            .edit_sessions
            .iter()
            .filter(|(_, session)| *session == sid)
            .map(|(id, _)| id.clone())
            .collect();
        for id in edits {
            self.forget_edit(&id);
        }
    }

    fn finish_submission(
        &mut self,
        id: &str,
        result: &anyhow::Result<()>,
    ) -> Option<RunSSERequest> {
        self.submitting.remove(id);
        match result {
            Ok(()) => {
                self.pending.remove(id);
                None
            }
            Err(e) if crate::api::client::session_runs::rejected(e) => {
                self.pending.remove(id).map(|(_, req)| req)
            }
            Err(_) => None,
        }
    }

    pub(super) fn blocks_compaction(&self, sid: &str) -> bool {
        self.snapshots
            .0
            .get(sid)
            .is_some_and(|s| !s.queue.is_empty() && s.pause_reason.is_empty())
    }
}

fn run_label(code: &str) -> &'static str {
    match code {
        "" => "",
        "client" => "客户端",
        "feishu" => "飞书",
        "weixin" | "wechat" => "微信",
        "schedule" => "定时任务",
        "async_task" => "后台任务",
        "manual" => "手动暂停",
        "restart" => "服务重启后暂停",
        "stopped" | "cancelled" => "已停止",
        "stopping" => "正在停止",
        "error" | "failed" => "运行失败",
        "mutation_failed" => "会话变更失败",
        "edit_expired" => "编辑已过期",
        "interrupted" => "运行中断",
        "needs_review" | "review_required" => "需核对结果",
        "waiting_for_user" => "等待回答",
        "queued" => "排队中",
        "editing" => "编辑中",
        "converting" => "正在转为引导",
        "blocked" => "已阻塞",
        "claimed" | "preparing" | "admitting" => "准备中",
        "executing" | "running" => "运行中",
        "completed" => "已完成",
        "model_switch_context_exceeded" => "所选模型上下文不足",
        "lease_expired" => "设备授权已过期",
        "media_missing" => "附件已失效",
        "forbidden" => "没有操作权限",
        "origin_unavailable" => "来源渠道不可用",
        "reply_unavailable" => "回复目标不可用",
        "channel_failed" => "渠道处理失败",
        "delivery_unknown" => "投递结果待核对",
        "schedule_failed" => "定时任务失败",
        "model_locked" => "模型已锁定",
        "project_locked" => "项目已锁定",
        "model_unavailable" | "no_models_configured" => "无可用模型",
        "unsupported_capability" => "模型不支持此能力",
        "rate_limited" => "请求过于频繁",
        "timeout" => "请求超时",
        "upstream_error" | "unavailable" => "服务暂不可用",
        "history_changed" | "stale_revision" | "stale_run" => "会话已变化",
        "session_busy" | "queue_wait" => "会话忙碌",
        "invalid_argument" => "请求参数无效",
        "conflict" => "会话已变化，请刷新后重试",
        "auth_required" | "authentication_failed" => "模型服务鉴权失败",
        "permission_denied" => "模型服务拒绝了请求",
        "budget_exceeded" | "context_exceeded" => "请求超出模型预算",
        "output_limit" => "回答达到模型输出上限",
        "provider_protocol_error" => "模型响应异常",
        "internal" => "运行出错",
        "queue_full" => "队列已满",
        "disabled" => "共享队列已冻结",
        "recovering" => "服务恢复中",
        "not_found" => "会话不存在",
        "item_claimed" => "消息已被领取",
        _ => "请核对会话",
    }
}

fn item_label(item: &Item) -> String {
    let mut label = format!("{} · {}", run_label(&item.origin), run_label(&item.state));
    if !item.error_code.is_empty() {
        label.push_str(" · ");
        label.push_str(run_label(&item.error_code));
    }
    let text = item.input["message"].as_str().unwrap_or_default().trim();
    if !text.is_empty() {
        label.push_str(" · ");
        label.extend(text.chars().take(100));
    } else if item.attachments() > 0 {
        label.push_str(&format!(" · 附件（{}）", item.attachments()));
    } else if item.origin != "client" {
        label.push_str(" · 正文已隐藏");
    }
    label
}

#[derive(Debug, PartialEq, Eq)]
enum RunUpdate {
    Reload,
    Attach,
    None,
}

// An active run supersedes the previous failure even on reattachment. A
// whole retry can also occur between reads. A queue edit is not a retry.
fn notice_superseded(old: Option<&Snapshot>, snap: &Snapshot) -> bool {
    snap.active.is_some()
        || old.is_some_and(|s| {
            s.history_epoch != snap.history_epoch
                || s.last_finish_at != snap.last_finish_at
                || s.last_run_error.as_ref().map(|e| &e.run_id)
                    != snap.last_run_error.as_ref().map(|e| &e.run_id)
        })
}

fn run_update(old: Option<&Snapshot>, snap: &Snapshot, following: bool) -> RunUpdate {
    let run_changed = old.and_then(|s| s.active.as_ref()).map(|r| &r.run_id)
        != snap.active.as_ref().map(|r| &r.run_id);
    let history_changed = old.is_some_and(|s| {
        s.history_epoch != snap.history_epoch
            || s.last_finish_at != snap.last_finish_at
            || s.gate != snap.gate
            || s.question_id != snap.question_id
            || (snap.last_finish_at == 0
                && s.revision != snap.revision
                && s.queue == snap.queue
                && s.pause_reason == snap.pause_reason)
    });
    let error_changed = old.is_some_and(|s| s.last_run_error != snap.last_run_error);
    let settled = (old.is_some_and(|s| s.active.is_some()) || following) && snap.active.is_none();
    if snap.active.is_some() {
        if run_changed && old.is_some_and(|s| s.active.is_some()) {
            RunUpdate::Reload
        } else if run_changed || !following {
            RunUpdate::Attach
        } else {
            RunUpdate::None
        }
    } else if settled || history_changed || error_changed {
        RunUpdate::Reload
    } else {
        RunUpdate::None
    }
}

impl TukaApp {
    pub(super) fn set_run_notice(&mut self, sid: &str, message: Option<String>) -> bool {
        self.chat_models.switch_back.remove(sid);
        if let Some(tab) = self.right_wb.side_chat_tabs.get_mut(sid) {
            let changed = tab.error != message;
            tab.error = message;
            changed
        } else if let Some(message) = message {
            self.run_notices
                .insert(sid.to_owned(), RunNotice::Run(message));
            true
        } else {
            self.run_notices.remove(sid).is_some()
        }
    }

    pub(super) fn reconcile_run_notice(
        &mut self,
        sid: &str,
        running: bool,
        error: Option<&ErrorView>,
    ) {
        // Legacy servers can omit lastRunError even for a failed run.
        if !running
            && (matches!(self.run_notices.get(sid), Some(RunNotice::Request(_)))
                || error.is_none() && !self.api.shared_runs())
        {
            return;
        }
        let message = error
            .filter(|_| !running)
            .and_then(|e| RunNotice::failure(&e.code, &e.message));
        self.set_run_notice(sid, message);
    }

    // Both panes consume the same read-only transport. Keep the receiver on the
    // view so replacing a stream also closes its bounded background producer.
    pub(super) fn follow_session(
        &mut self,
        sid: String,
        side: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let api = self.api.clone();
        let key = sid.clone();
        let reset = self.shared.reset_runs.get(&sid).cloned();
        let binding = self.shared.snapshots.0.get(&sid).and_then(|s| {
            s.active
                .as_ref()
                .map(|a| (s.boot_id.clone(), a.run_id.clone()))
        });
        let epoch = self.view_epoch;
        let generation = self.run_stream_gen;
        let (tx, rx) = async_channel::bounded(256);
        self.rt.spawn(async move {
            let read = async {
                api.async_enabled().await;
                if !api.shared_runs() {
                    return api.poll_run_events(&key, Default::default(), &tx).await;
                }
                let (boot, run) = match binding {
                    Some(pair) => pair,
                    None => {
                        let snapshot = api.run_state(&key).await?;
                        let Some(active) = snapshot.active else {
                            tx.send(RunStreamMessage::Done).await?;
                            return Ok(());
                        };
                        (snapshot.boot_id, active.run_id)
                    }
                };
                let mut cursor = 0;
                if reset.as_ref() == Some(&run) {
                    // After history reload, attach at the live tail instead of
                    // the eviction lower bound so a sliding ring does not reset
                    // immediately again.
                    let mut page = api.get_run_events(&key, 0).await?;
                    // A queued turn can take over during the reload. Older
                    // daemons do not identify their session-only snapshots.
                    if page.reset_required
                        || (!page.boot_id.is_empty() && page.boot_id != boot)
                        || (!page.run_id.is_empty() && page.run_id != run)
                    {
                        tx.send(RunStreamMessage::Reset(run)).await?;
                        return Ok(());
                    }
                    for ev in std::mem::take(&mut page.events) {
                        tx.send(RunStreamMessage::Event(Box::new(ev))).await?;
                    }
                    cursor = page.next_cursor;
                    tx.send(RunStreamMessage::Continuation(Box::new(page)))
                        .await?;
                }
                api.stream_run_events(&key, &boot, &run, cursor, tx.clone())
                    .await
            };
            tokio::select! {
                _ = tx.closed() => (),
                result = read => if let Err(e) = result {
                    let _ = tx.send(RunStreamMessage::Error(ErrorView {
                        code:"transport_error".into(), message:e.to_string(), ..Default::default()
                    })).await;
                }
            }
        });
        let key = sid.clone();
        let task = cx.spawn(async move |this, cx| {
            let mut last_flush = None::<Instant>;
            while let Ok(first) = rx.recv().await {
                if is_coalesceable_stream_msg(&first)
                    && let Some(t) = last_flush
                {
                    let delay = STREAM_UI_FLUSH_INTERVAL.saturating_sub(t.elapsed());
                    if !delay.is_zero() {
                        cx.background_executor().timer(delay).await;
                    }
                }
                let mut events = Vec::new();
                let mut continuation = None;
                let mut terminal = None;
                let mut committed = false;
                for msg in std::iter::once(first)
                    .chain(std::iter::from_fn(|| rx.try_recv().ok()))
                    .take(256)
                {
                    match msg {
                        RunStreamMessage::Event(ev) => events.push(*ev),
                        RunStreamMessage::Continuation(page) => continuation = Some(page),
                        RunStreamMessage::Session(_) => (),
                        RunStreamMessage::InputCommitted => committed = true,
                        msg => {
                            terminal = Some(msg);
                            break;
                        }
                    }
                }
                if events.is_empty() && continuation.is_none() && !committed && terminal.is_none() {
                    continue;
                }
                if !events.is_empty() || continuation.is_some() {
                    last_flush = Some(Instant::now());
                }
                let keep = this
                    .update(cx, |this, cx| {
                        if let Some(g) = side {
                            if !this
                                .right_wb
                                .side_chat_tabs
                                .get(&sid)
                                .is_some_and(|st| st.stream_current(g))
                            {
                                return false;
                            }
                        } else if this.view_epoch != epoch
                            || this.run_stream_gen != generation
                            || this.current_vm.session_id != sid
                        {
                            return false;
                        }
                        let before = this.current_vm.revision();
                        if !events.is_empty() {
                            for ev in &events {
                                seed_event_image_dimensions(ev, &this.api);
                            }
                            if let Some(st) = this
                                .right_wb
                                .side_chat_tabs
                                .get_mut(&sid)
                                .filter(|_| side.is_some())
                            {
                                st.vm.apply_events(&events);
                            } else {
                                this.current_vm.apply_events(&events);
                            }
                            this.sync_promoted_shell_tab_from_vm(&sid, cx);
                        }
                        let changed =
                            continuation.is_some_and(|page| this.apply_continuation(&sid, *page));
                        if committed && terminal.is_none() {
                            this.sync_run(&sid, cx);
                        }
                        if let Some(msg) = terminal {
                            let mut reload = true;
                            let mut keep_sync = false;
                            match msg {
                                RunStreamMessage::Reset(id) => {
                                    reload = this
                                        .shared
                                        .reset_runs
                                        .insert(sid.clone(), id.clone())
                                        .as_ref()
                                        != Some(&id);
                                    if !reload {
                                        // Do not assume the run ended on a repeat reset;
                                        // let sync_run confirm whether it is still active.
                                        keep_sync = true;
                                    }
                                }
                                RunStreamMessage::Error(err) if err.code != "cancelled" => {
                                    reload = err.code != "transport_error";
                                    this.set_run_notice(&sid, Some(err.message));
                                }
                                _ => (),
                            }
                            this.shared.streams.remove(&sid);
                            if !keep_sync {
                                this.running_sessions.remove(&sid);
                                this.compacting_sessions.remove(&sid);
                                this.cancelling_sessions.remove(&sid);
                                this.pending_steers.remove(&sid);
                                if side.is_some() {
                                    this.finish_side_stream(&sid);
                                } else {
                                    this.current_vm.running = false;
                                }
                            }
                            if (reload || keep_sync) && this.window_visible {
                                this.sync_run(&sid, cx);
                                if reload {
                                    if side.is_some() {
                                        this.load_side_chat_detail(&sid, Intent::Changed, cx);
                                        this.load_side_chats(Intent::Changed, cx);
                                        this.send_next_queued_side_chat_message(sid.clone(), cx);
                                    } else {
                                        this.reload_session(sid.clone(), Intent::Changed, None, cx);
                                        this.refresh_git_status_if_visible(cx);
                                    }
                                }
                            }
                            this.notify_if_visible(cx);
                            return false;
                        }
                        if changed || !events.is_empty() {
                            if !changed && side.is_none() && this.window_visible {
                                this.notify_stream(before, cx);
                            } else {
                                this.notify_if_visible(cx);
                            }
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        });
        self.shared.streams.insert(key, task);
    }

    pub(super) fn apply_continuation(&mut self, sid: &str, page: RunEventsResponse) -> bool {
        let mut changed = false;
        let vm = if sid == self.current_vm.session_id {
            &mut self.current_vm
        } else if let Some(st) = self.right_wb.side_chat_tabs.get_mut(sid) {
            &mut st.vm
        } else {
            return false;
        };
        for item in page.early_tool_results {
            changed |= vm.apply_early_tool_result(&item.invocation_id, &item.call_id, item.result);
        }
        if let Some(q) = page.pending_question {
            if self.pending_questions.get(sid) != Some(&q) {
                self.pending_questions.insert(sid.to_owned(), q);
                changed = true;
            }
        } else if page.running
            && let Some(old) = self.pending_questions.remove(sid)
        {
            self.question_drafts.remove(&old.request_id);
            clear_reply_banner(&mut self.action_banners, sid);
            changed = true;
        }
        if page.pending_steers.is_empty() {
            if page.running {
                changed |= self.pending_steers.remove(sid).is_some();
            }
        } else if self.pending_steers.get(sid) != Some(&page.pending_steers) {
            self.pending_steers
                .insert(sid.to_owned(), page.pending_steers);
            changed = true;
        }
        changed
    }

    pub(super) fn reconcile_shared(&mut self, cx: &mut Context<Self>) {
        if self.shared.pending.is_empty() || !self.window_visible {
            return;
        }
        let ids: Vec<_> = self
            .shared
            .pending
            .keys()
            .filter(|id| !self.shared.submitting.contains(*id))
            .cloned()
            .collect();
        let api = self.api.clone();
        let target = (api.remote_id().to_owned(), api.generation());
        let task = self.rt.spawn(async move {
            let mut found = Vec::new();
            for id in ids {
                if let Ok(r) = api.operation_receipt(&id).await
                    && (r.session_ready
                        || matches!(r.state.as_str(), "cancelled" | "deleted" | "rolled_back"))
                {
                    found.push((id, r.session_id));
                }
            }
            found
        });
        cx.spawn(async move |this, cx| {
            let Ok(found) = task.await else { return };
            let _ = this.update(cx, |this, cx| {
                if this.api.remote_id() != target.0 || this.api.generation() != target.1 {
                    return;
                }
                let mut changed = false;
                for (id, sid) in found {
                    if this.shared.pending.remove(&id).is_some() {
                        changed = true;
                        if !sid.is_empty() {
                            this.submitted_model(&sid);
                            this.sync_run(&sid, cx);
                        }
                    }
                }
                if changed {
                    this.notify_if_visible(cx);
                }
            });
        })
        .detach();
    }
    pub(super) fn suspend_readers(&mut self) {
        for (sid, _) in self.shared.streams.drain() {
            if self.current_vm.session_id == sid && self.current_vm.running
                || self
                    .right_wb
                    .side_chat_tabs
                    .get(&sid)
                    .is_some_and(|st| st.vm.running)
            {
                self.shared.suspended.insert(sid);
            }
        }
        for sid in self.shared.suspended.clone() {
            if sid != self.current_vm.session_id {
                self.finish_side_stream(&sid);
            }
        }
    }

    pub(super) fn sync_runs(&mut self, cx: &mut Context<Self>) {
        if !self.window_visible {
            return;
        }
        let sid = self.current_vm.session_id.clone();
        for key in std::mem::take(&mut self.shared.suspended) {
            if self.api.shared_runs() {
                if key != sid && self.right_wb.active_side_chat_key().as_ref() != Some(&key) {
                    self.request_run_snapshot(&key, false, Intent::Read, cx);
                }
            } else if key == sid {
                self.reload_session(key, Intent::Changed, None, cx);
            } else {
                self.load_side_chat_detail(&key, Intent::Changed, cx);
            }
        }
        self.sync_uncreated(cx);
        self.request_run_snapshot(&sid, false, Intent::Read, cx);
        if let Some(key) = self.right_wb.active_side_chat_key() {
            self.request_run_snapshot(&key, false, Intent::Read, cx);
        }
    }
    fn sync_uncreated(&mut self, cx: &mut Context<Self>) {
        if !self.window_visible || self.api.shared_identity().1.is_empty() {
            return;
        }
        self.shared.recovery_generation += 1;
        let generation = self.shared.recovery_generation;
        let api = self.api.clone();
        let target = (
            api.remote_id().to_owned(),
            api.generation(),
            api.shared_identity(),
        );
        let task = self.rt.spawn(async move { api.pending_sessions().await });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(rows)) = task.await else { return };
            let _ = this.update(cx, |this, cx| {
                if generation != this.shared.recovery_generation
                    || this.api.remote_id() != target.0
                    || this.api.generation() != target.1
                    || this.api.shared_identity() != target.2
                    || rows
                        .iter()
                        .any(|s| s.instance_id != target.2.0 || s.boot_id != target.2.1)
                    || rows == this.shared.uncreated
                {
                    return;
                }
                this.shared.uncreated = rows;
                this.notify_if_visible(cx);
            });
        })
        .detach();
    }

    pub(super) fn pending_strip(&self, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        if self.shared.uncreated.is_empty() {
            return None;
        }
        let mut strip = v_flex()
            .id("pending-sessions")
            .max_h(px(112.))
            .overflow_y_scroll()
            .text_xs();
        for snap in &self.shared.uncreated {
            let Some(head) = snap.queue.first() else {
                continue;
            };
            let button =
                |label: &'static str, action: &'static str| {
                    let sid = snap.session_id.clone();
                    let id = head.item_id.clone();
                    Button::new(named_id(format!("pending:{action}:{id}")))
                        .secondary()
                        .xsmall()
                        .label(label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.shared_action(&sid, action, &id, cx)
                        }))
                };
            let mut row = h_flex()
                .gap_1()
                .child(div().flex_1().truncate().child(format!(
                    "未建会话 · {} · {}",
                    run_label(&snap.pause_reason),
                    item_label(head)
                )));
            let enabled = self.api.shared_runs();
            if enabled && snap.queue_action("resume") {
                row = row.child(button("恢复", "resume"));
            }
            for (action, label) in [
                ("take_over", "以当前设备权限接管"),
                ("retry_blocked", "重试"),
                ("retry_previous_model", "改回原模型"),
                ("remove", "移除"),
                ("resolve_review", "已核对，不重发"),
            ] {
                if snap.item_action(0, action, enabled, self.api.remote.is_some()) {
                    row = row.child(button(label, action));
                }
            }
            strip = strip.child(row);
        }
        Some(strip.into_any_element())
    }
    pub(super) fn sync_run(&mut self, sid: &str, cx: &mut Context<Self>) {
        self.request_run_snapshot(sid, false, Intent::Reload, cx);
    }

    pub(super) fn request_run_snapshot(
        &mut self,
        sid: &str,
        replayed: bool,
        intent: Intent,
        cx: &mut Context<Self>,
    ) {
        if !self.window_visible || sid.is_empty() {
            return;
        }
        let api = self.api.clone();
        let target = api.read_generation();
        let remote_id = api.remote_id().to_owned();
        let sid = sid.to_owned();
        let epoch = self.view_epoch;
        let (slot, owner) = if self.current_vm.session_id == sid {
            (&mut self.reads.run, None)
        } else if let Some(tab) = self.right_wb.side_chat_tabs.get_mut(&sid) {
            (&mut tab.run_read, Some(tab.composer.entity_id()))
        } else {
            return;
        };
        let Some(ticket) = slot.begin((target, sid.clone(), epoch), intent) else { return };
        let requested = sid.clone();
        let task = self.rt.spawn(async move {
            api.async_enabled().await;
            // A disabled controller still serves read-only snapshots for cleanup.
            api.run_state(&sid).await.ok()
        });
        cx.spawn(async move |this, cx| {
            let response = task.await;
            let _ = this.update(cx, |this, cx| {
                let slot = if let Some(owner) = owner {
                    let Some(tab) = this.right_wb.side_chat_tabs.get_mut(&requested) else { return };
                    if tab.composer.entity_id() != owner { return; }
                    &mut tab.run_read
                } else {
                    &mut this.reads.run
                };
                let Some(dirty) = slot.finish(ticket) else { return };
                if this.api.remote_id() != remote_id || this.api.read_generation() != target
                    || (owner.is_none() && this.view_epoch != epoch) || !this.window_visible
                {
                    return;
                }
                if dirty {
                    this.request_run_snapshot(&requested, false, Intent::Read, cx);
                }
                let Ok(Some(snap)) = response else {
                    if dirty { return; }
                    let stuck: Vec<_> = this
                        .shared
                        .confirmed_edits
                        .iter()
                        .filter(|id| this.shared.edit_sessions.get(*id) == Some(&requested))
                        .cloned()
                        .collect();
                    if !stuck.is_empty() {
                        for id in stuck {
                            this.shared.pending_edits.remove(&id);
                            this.shared.confirmed_edits.remove(&id);
                        }
                        this.notify_if_visible(cx);
                    }
                    return;
                };
                let sid = snap.session_id.clone();
                if sid != requested { return; }
                let main = sid == this.current_vm.session_id;
                let side = this.right_wb.side_chat_tabs.get(&sid);
                if !main && side.is_none() {
                    return;
                }
                // Winning history replays always request a fresh snapshot.
                if main && (this.session_loading || this.rolling_back_sessions.contains(&sid))
                    || side.is_some_and(|st| st.is_loading() || st.rolling_back())
                {
                    return;
                }
                let (instance, boot) = this.api.shared_identity();
                let old = this.shared.snapshots.0.get(&sid);
                let following = if main {
                    this.current_vm.running
                } else {
                    side.is_some_and(|st| st.vm.running)
                };
                // A replay can say "running" before any reader exists. Conversely the
                // first submission already owns its reader until it hands off.
                let attached = following && this.shared.streams.contains_key(&sid);
                let update = run_update(old, &snap, attached);
                // A freshly replayed idle detail already includes the settled history.
                let history_current = replayed
                    && !following
                    && snap.active.is_none()
                    && old.is_none_or(|s| s.active.is_some());
                let running = snap.active.is_some();
                let superseded = notice_superseded(old, &snap);
                let stopping = snap.active.as_ref().is_some_and(|a| a.phase == "stopping");
                let compacting = snap
                    .active
                    .as_ref()
                    .is_some_and(|a| a.kind == "manual_compaction");
                let same = old == Some(&snap);
                let first_reader = following
                    && (old.is_none_or(|s| s.active.is_none()) || update != RunUpdate::Reload)
                    && (main && this.shared.first_main == Some(this.run_stream_gen)
                        || side.is_some_and(|st| st.has_submission()));
                if !same && !this.shared.snapshots.apply(snap, &instance, &boot) {
                    return;
                }
                let ready: Vec<_> = this
                    .shared
                    .confirmed_edits
                    .iter()
                    .filter(|id| this.shared.edit_sessions.get(*id) == Some(&sid))
                    .cloned()
                    .collect();
                for id in ready {
                    if same
                        && this.shared.snapshots.0[&sid]
                            .queue
                            .iter()
                            .any(|i| i.item_id == id && i.state != "editing")
                    {
                        continue;
                    }
                    this.shared.pending_edits.remove(&id);
                    this.shared.confirmed_edits.remove(&id);
                    if let Some(input) = this.shared.editors.get(&id)
                        && this.shared.snapshots.0[&sid]
                            .queue
                            .iter()
                            .any(|i| i.item_id == id && i.state == "editing")
                    {
                        let handle = this.window_handle;
                        let focus = input.focus_handle(cx);
                        cx.defer(move |cx| {
                            let _ = handle.update(cx, |_, window, cx| focus.focus(window, cx));
                        });
                    }
                    this.notify_if_visible(cx);
                }
                if !this.api.shared_runs() {
                    if !same {
                        this.notify_if_visible(cx);
                    }
                    return;
                }
                if !running {
                    this.shared.reset_runs.remove(&sid);
                }
                let mut changed = !same;
                if superseded {
                    let message = this.shared.snapshots.0[&sid]
                        .last_run_error
                        .as_ref()
                        .filter(|_| !running)
                        .and_then(|e| RunNotice::failure(&e.code, &e.message));
                    changed |= this.set_run_notice(&sid, message);
                }
                if compacting {
                    changed |= this.compacting_sessions.insert(sid.clone());
                } else {
                    changed |= this.compacting_sessions.remove(&sid);
                }
                if main {
                    if running {
                        changed |= this.running_sessions.insert(sid.clone());
                    } else {
                        changed |= this.running_sessions.remove(&sid);
                    }
                    if stopping {
                        changed |= this.cancelling_sessions.insert(sid.clone());
                    } else {
                        changed |= this.cancelling_sessions.remove(&sid);
                    }
                } else if let Some(st) = this.right_wb.side_chat_tabs.get_mut(&sid) {
                    changed |= st.cancelling != stopping;
                    st.cancelling = stopping;
                }
                if !running {
                    changed |= this.pending_steers.remove(&sid).is_some();
                }
                match update {
                    RunUpdate::Reload if !history_current && !first_reader => {
                        this.shared.streams.remove(&sid);
                        if main {
                            this.run_stream_gen += 1;
                            this.current_vm.running = running;
                            this.reload_session(sid, Intent::Changed, None, cx);
                        } else {
                            this.finish_side_stream(&sid);
                            this.load_side_chat_detail(&sid, Intent::Changed, cx);
                        }
                    }
                    RunUpdate::Attach if !first_reader => {
                        if main {
                            this.attach_running_session_stream(sid, cx);
                        } else {
                            this.attach_side_chat_running_stream(&sid, cx);
                        }
                        changed = true;
                    }
                    _ => (),
                }
                if changed {
                    this.notify_if_visible(cx);
                }
            });
        })
        .detach();
    }
    // Explicit per-row migration only. Move the whole request into the
    // unconfirmed map before dispatch; never leave a second legacy sender.
    pub(super) fn import_legacy_message(&mut self, sid: &str, id: usize, cx: &mut Context<Self>) {
        if !self.api.shared_runs() {
            return;
        }
        self.message_queue.pause(sid);
        if let Some(req) = self.message_queue.take_for_edit(sid, id) {
            self.submit_shared_request(req, false, cx);
            cx.notify();
        }
    }
    pub(super) fn validate_steer(
        &mut self,
        sid: &str,
        plan: bool,
        attachments: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let snap = self.shared.snapshots.0.get(sid);
        let reason = if attachments && !self.api.steer_attachments() {
            "当前服务端不支持带附件的实时引导，请按 Enter 排队"
        } else if !self.api.shared_runs() {
            return true;
        } else if plan {
            "实时引导不支持 Plan，请按 Enter 排队"
        } else if self.compacting_sessions.contains(sid) {
            "正在压缩上下文，暂不能实时引导"
        } else if snap.is_none() {
            self.sync_run(sid, cx);
            "正在核对运行状态，请稍后再引导"
        } else if snap.is_some_and(|s| s.can_steer()) {
            return true;
        } else {
            "当前运行不接受实时引导，请按 Enter 排队"
        };
        self.set_banner(reason, false, cx);
        false
    }

    fn submitted_model(&mut self, sid: &str) {
        if self.current_vm.session_id == sid {
            self.chat_models.dirty = false;
        } else if let Some(tab) = self.right_wb.side_chat_tabs.get_mut(sid) {
            tab.chat_model_dirty = false;
        }
    }

    pub(super) fn submit_shared_request(
        &mut self,
        req: RunSSERequest,
        steer: bool,
        cx: &mut Context<Self>,
    ) {
        let sid = req.session_id.clone().expect("existing session");
        let op = operation();
        let api = self.api.clone();
        let target = (api.remote_id().to_owned(), api.generation());
        let observed = self
            .shared
            .snapshots
            .0
            .get(&sid)
            .map(|s| (s.history_epoch, s.active.clone()));
        self.shared
            .pending
            .insert(op.clone(), (sid.clone(), req.clone()));
        self.shared.submitting.insert(op.clone());
        let id = op.clone();
        let key = sid.clone();
        let task = self.rt.spawn(async move {
            let (epoch, active) = match observed {
                Some(pair) => pair,
                None => {
                    let state = api.run_state(&key).await?;
                    (state.history_epoch, state.active)
                }
            };
            if steer {
                let run = active
                    .filter(|a| a.can_steer && a.kind != "manual_compaction")
                    .ok_or_else(|| anyhow::anyhow!("当前运行不接受实时引导"))?;
                let mut body = req.steer_payload();
                body["action"] = json!("steer");
                body["targetRunId"] = json!(run.run_id);
                body["historyEpoch"] = json!(epoch);
                body["operationId"] = json!(id);
                api.run_action(&key, body).await
            } else {
                api.submit_shared(&req, &id, epoch).await.map(|_| ())
            }
        });
        let handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    if this.api.remote_id() != target.0
                        || this.api.generation() != target.1
                        || !this.shared.submitting.contains(&op)
                    {
                        return;
                    }
                    let draft = this.shared.finish_submission(&op, &result);
                    match (result, draft) {
                        (Ok(()), _) if !steer => this.submitted_model(&sid),
                        (Ok(()), _) => {}
                        (Err(e), Some(req)) => {
                            if this.current_vm.session_id == sid {
                                this.restore_request(req, window, cx);
                            } else if this.right_wb.side_chat_tabs.contains_key(&sid) {
                                this.restore_side_chat_request(&sid, req, window, cx);
                            } else {
                                this.chat_models.rejected.insert(sid.clone(), req);
                            }
                            this.set_banner(e.to_string(), true, cx);
                        }
                        (Err(e), None) => this.set_banner(
                            format!("提交未确认，请核对后取回草稿。不会自动重发。{e}"),
                            true,
                            cx,
                        ),
                    }
                    this.sync_run(&sid, cx);
                    this.notify_if_visible(cx);
                });
            });
        })
        .detach();
    }

    fn set_stopping(&mut self, sid: &str, stopping: bool, cx: &mut Context<Self>) {
        if let Some(st) = self.right_wb.side_chat_tabs.get_mut(sid) {
            st.cancelling = stopping;
        } else if stopping {
            self.cancelling_sessions.insert(sid.to_owned());
        } else {
            self.cancelling_sessions.remove(sid);
        }
        self.notify_if_visible(cx);
    }

    pub(super) fn stop_shared(&mut self, sid: &str, cx: &mut Context<Self>) -> bool {
        if !self.api.shared_runs() {
            return false;
        }
        let state = self.shared.snapshots.0.get(sid);
        if state
            .is_some_and(|s| s.question_id.is_some() || self.pending_questions.contains_key(sid))
        {
            self.set_stopping(sid, true, cx);
            self.shared_action(sid, "cancel_question", "", cx);
        } else if state.is_some_and(|s| s.active.is_some()) {
            self.set_stopping(sid, true, cx);
            self.shared_action(sid, "stop", "", cx);
        } else if let Some((op, _)) = self.shared.pending.iter().find(|(_, v)| v.0 == sid) {
            let op = op.clone();
            let api = self.api.clone();
            let key = op.clone();
            let sid = sid.to_owned();
            self.set_stopping(&sid, true, cx);
            let target = (api.remote_id().to_owned(), api.generation());
            let job = self
                .rt
                .spawn(async move { api.cancel_operation(&key).await });
            cx.spawn(async move |this, cx| {
                let result = job.await.map_err(anyhow::Error::from).and_then(|r| r);
                let _ = this.update(cx, |this, cx| {
                    if this.api.remote_id() != target.0 || this.api.generation() != target.1 {
                        return;
                    }
                    this.set_stopping(&sid, false, cx);
                    match result {
                        Ok(()) => {
                            this.shared.pending.remove(&op);
                            this.shared.submitting.remove(&op);
                            this.set_banner("已处理取消请求，请核对会话状态", false, cx);
                        }
                        Err(e) => this.set_banner(format!("取消未确认：{e}"), true, cx),
                    }
                    this.sync_run(&sid, cx);
                });
            })
            .detach();
        } else {
            self.set_stopping(sid, false, cx);
            self.sync_run(sid, cx);
            self.set_banner("正在核对当前运行，请确认后再停止", false, cx);
        }
        true
    }

    pub(super) fn open_shared_editor(
        &mut self,
        sid: &str,
        id: &str,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
        let key = sid.to_owned();
        let item = id.to_owned();
        cx.subscribe(&input, move |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                this.shared_action(&key, "save_edit", &item, cx);
            }
        })
        .detach();
        self.shared.editors.insert(id.to_owned(), input);
    }

    fn shared_action(&mut self, sid: &str, action: &'static str, id: &str, cx: &mut Context<Self>) {
        let pending = self.shared.uncreated.iter().find(|s| s.session_id == sid);
        let uncreated = pending.is_some();
        let Some(s) = pending.or_else(|| self.shared.snapshots.0.get(sid)) else {
            return;
        };
        let mut body =
            json!({"action":action,"historyEpoch":s.history_epoch,"expectedRevision":s.revision});
        if action == "cancel_question" {
            body["targetQuestionId"] = json!(s.question_id.as_deref().or_else(|| {
                self.pending_questions
                    .get(sid)
                    .map(|q| q.request_id.as_str())
            }));
        }
        if let Some(a) = &s.active {
            body["targetRunId"] = json!(a.run_id)
        }
        if !id.is_empty() {
            let Some(item) = s.queue.iter().find(|item| item.item_id == id) else {
                return;
            };
            if matches!(action, "save_edit" | "abort_edit")
                && (item.state != "editing"
                    || !item.allowed_actions.is_empty()
                        && !item.allowed_actions.iter().any(|a| a == action))
            {
                return;
            }
            body["itemId"] = json!(id);
            body["itemVersion"] = json!(item.item_version);
            if action == "begin_edit" {
                let lease = operation();
                body["operationId"] = json!(lease);
                self.shared.pending_edits.insert(id.to_owned());
                self.shared.leases.insert(id.to_owned(), lease);
            } else if matches!(action, "save_edit" | "abort_edit") {
                body["editId"] = json!(self.shared.leases.get(id));
            }
            if action == "save_edit"
                && let Some(editor) = self.shared.editors.get(id)
            {
                body["message"] = json!(editor.read(cx).value().to_string());
            }
        }
        let api = self.api.clone();
        let target = (api.remote_id().to_owned(), api.generation());
        let sid = sid.to_owned();
        let key = sid.clone();
        let id = id.to_owned();
        let task = self
            .rt
            .spawn(async move { api.run_action(&key, body).await });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.api.remote_id() != target.0 || this.api.generation() != target.1 {
                    return;
                }
                if let Err(e) = result.map_err(anyhow::Error::from).and_then(|r| r) {
                    if action == "begin_edit" {
                        this.shared.forget_edit(&id);
                    }
                    if matches!(action, "stop" | "cancel_question") {
                        this.set_stopping(&sid, false, cx);
                    }
                    this.set_banner(format!("操作未完成：{e}"), true, cx);
                } else if matches!(action, "abort_edit" | "save_edit" | "remove") {
                    this.shared.forget_edit(&id);
                } else if action == "begin_edit" {
                    this.shared.confirmed_edits.insert(id.clone());
                } else if action == "retry_previous_model" {
                    this.submitted_model(&sid);
                    if this.current_vm.session_id == sid {
                        this.reload_session(sid.clone(), Intent::Reload, None, cx);
                    } else {
                        this.load_side_chat_detail(&sid, Intent::Reload, cx);
                    }
                } else if action == "cancel_question" {
                    this.set_stopping(&sid, false, cx);
                }
                this.notify_if_visible(cx);
                if uncreated {
                    this.sync_uncreated(cx);
                } else {
                    this.sync_run(&sid, cx);
                }
            });
        })
        .detach();
    }
    pub(super) fn shared_strip(&self, sid: &str, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        let enabled = self.api.shared_runs();
        let snapshot = self.shared.snapshots.0.get(sid);
        // Detail and the live stream also show a notice next to the failed
        // turn. Keep queue controls visible without repeating its explanation.
        let (running, notice) = if sid == self.current_vm.session_id {
            (
                self.current_vm.running,
                self.run_notices.get(sid).map(RunNotice::message),
            )
        } else {
            self.right_wb
                .side_chat_tabs
                .get(sid)
                .map_or((false, None), |st| (st.vm.running, st.error.as_deref()))
        };
        let last_error = snapshot
            .filter(|s| enabled && !running && s.active.is_none())
            .and_then(|s| s.last_run_error.as_ref())
            .filter(|e| {
                e.code != "cancelled" && (e.message.is_empty() || notice != Some(e.message.as_str()))
            });
        let mut pending = self
            .shared
            .pending
            .iter()
            .filter(|(_, v)| v.0 == sid)
            .peekable();
        let mut conflicts = self
            .shared
            .edit_sessions
            .iter()
            .filter(|(id, session)| session.as_str() == sid && self.shared.conflict(sid, id))
            .peekable();
        if snapshot.is_none_or(|s| s.queue.is_empty())
            && last_error.is_none()
            && pending.peek().is_none()
            && conflicts.peek().is_none()
        {
            return None;
        }
        let button = |label: &'static str, action: &'static str, item: &str| {
            let id = item.to_owned();
            let sid = sid.to_owned();
            let button = Button::new(named_id(format!("shared:{sid}:{action}:{item}")))
                .secondary()
                .xsmall()
                .label(label)
                .on_click(cx.listener(move |this, _, window, cx| {
                    if matches!(action, "keep_draft" | "discard_draft") {
                        this.shared.edit_sessions.remove(&id);
                        this.shared.leases.remove(&id);
                        if let Some(editor) = this.shared.editors.remove(&id)
                            && action == "keep_draft"
                        {
                            let req = RunSSERequest {
                                message: editor.read(cx).value().to_string(),
                                session_id: Some(sid.clone()),
                                project_id: None,
                                mode: None,
                                model: None,
                                chat_model: None,
                                images: vec![],
                                files: vec![],
                            };
                            if this.current_vm.session_id == sid {
                                this.restore_request(req, window, cx);
                            } else {
                                this.restore_side_chat_request(&sid, req, window, cx);
                            }
                        }
                        this.sync_run(&sid, cx);
                        cx.notify();
                        return;
                    }
                    if action == "begin_edit" {
                        if this.shared.edit_sessions.contains_key(&id) {
                            return;
                        }
                        let Some(value) = this
                            .shared
                            .snapshots
                            .0
                            .get(&sid)
                            .and_then(|s| s.queue.iter().find(|i| i.item_id == id))
                            .map(|i| {
                                i.input["message"]
                                    .as_str()
                                    .unwrap_or_default()
                                    .to_string()
                            })
                        else {
                            return;
                        };
                        this.shared.edit_sessions.insert(id.clone(), sid.clone());
                        this.open_shared_editor(&sid, &id, value, window, cx);
                        this.notify_if_visible(cx);
                    }
                    this.shared_action(&sid, action, &id, cx);
                }));
            #[cfg(feature = "timeline-bench")]
            {
                let slot = self.shared.bounds.clone();
                div().relative().child(button).child(
                    gpui::canvas(
                        move |bounds, _, _| {
                            slot.borrow_mut().insert(action.to_owned(), bounds);
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                )
            }
            #[cfg(not(feature = "timeline-bench"))]
            button
        };
        let mut strip = v_flex()
            .id(named_id(format!("shared-queue:{sid}")))
            .accessibility_id("tuka.chat.shared-queue")
            .max_h(px(172.))
            .overflow_y_scroll()
            .gap_1()
            .text_xs();
        if let Some(error) = last_error {
            strip = strip.child(match error.code.as_str() {
                "delivery_unknown" => "原渠道投递未确认，请先核对，不会自动重发".to_owned(),
                code if !error.message.trim().is_empty() && error.message != code => {
                    error.message.clone()
                }
                "interrupted" | "needs_review" => {
                    "上次运行中断，请核对历史和已执行的操作".to_owned()
                }
                code => format!("上次运行未完成 · {}", run_label(code)),
            });
        }
        for (id, _) in conflicts {
            strip = strip.child(
                h_flex()
                    .gap_1()
                    .child("本地编辑未确认")
                    .child(button("另存草稿", "keep_draft", id))
                    .child(button("重新加载远端版本", "discard_draft", id)),
            );
        }
        for (id, (_, req)) in pending {
            if self.shared.submitting.contains(id) {
                let preview: String = req.message.chars().take(80).collect();
                strip = strip.child(div().truncate().child(if preview.is_empty() {
                    format!("正在提交附件（{}）…", req.images.len() + req.files.len())
                } else {
                    format!("正在提交 · {preview}")
                }));
                continue;
            }
            let id = id.clone();
            strip = strip.child(
                Button::new(named_id(format!("restore-unconfirmed:{sid}:{id}")))
                    .xsmall()
                    .label(format!(
                        "取回未确认草稿 · {}",
                        if req.message.is_empty() {
                            format!("附件（{}）", req.images.len() + req.files.len())
                        } else {
                            req.message.chars().take(36).collect()
                        }
                    ))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some((sid, req)) = this.shared.pending.remove(&id) {
                            if this.current_vm.session_id == sid {
                                this.restore_request(req, window, cx)
                            } else {
                                this.restore_side_chat_request(&sid, req, window, cx)
                            }
                        }
                    })),
            );
        }
        let Some(s) = snapshot else {
            return Some(strip.into_any_element());
        };
        if !s.queue.is_empty() {
            let title = if enabled {
                "共享队列"
            } else {
                "共享队列已冻结，仅可清理"
            };
            let mut header = h_flex().justify_between().child(format!(
                "{title} · {}  {}",
                s.queue.len(),
                run_label(&s.pause_reason)
            ));
            for (action, label) in [("pause", "暂停"), ("resume", "恢复")] {
                if enabled && s.queue_action(action) {
                    header = header.child(button(label, action, ""));
                }
            }
            strip = strip.child(header);
        }
        for (index, item) in s.queue.iter().enumerate() {
            let id = &item.item_id;
            let allowed = |action| s.item_action(index, action, enabled, self.api.remote.is_some());
            let mut row = h_flex()
                .gap_1()
                .child(div().flex_1().truncate().child(item_label(item)));
            if self.shared.pending_edits.contains(id) {
                row = row.child("正在申请编辑…");
            } else if item.state == "editing" {
                if let Some(editor) = self.shared.editors.get(id)
                    && self.shared.leases.contains_key(id)
                    && (allowed("save_edit") || allowed("abort_edit"))
                {
                    let sid = sid.to_owned();
                    let key = id.clone();
                    strip = strip.child(div().child(Input::new(editor)).on_action(cx.listener(
                        move |this, _: &InputEscape, _, cx| {
                            cx.stop_propagation();
                            this.shared_action(&sid, "abort_edit", &key, cx);
                        },
                    )));
                    if allowed("save_edit") {
                        row = row.child(button("保存", "save_edit", id));
                    }
                    if allowed("abort_edit") {
                        row = row.child(button("取消编辑", "abort_edit", id));
                    }
                } else {
                    row = row.child("请在原设备完成编辑");
                }
            } else {
                if allowed("retry_previous_model") {
                    let selected = item.input["chatModel"]["id"].as_str().unwrap_or("跟随设置");
                    strip = strip.child(format!(
                        "{selected} 上下文不足 · 原模型 {}",
                        item.previous_model
                    ));
                }
                for (action, label) in [
                    ("resolve_review", "已核对，不重发"),
                    ("retry_previous_model", "改回原模型"),
                    ("take_over", "以当前设备权限接管"),
                    ("retry_blocked", "重试"),
                    ("convert_to_steer", "实时引导"),
                    ("send_now", "优先发送"),
                    ("begin_edit", "编辑"),
                    ("remove", "移除"),
                ] {
                    if allowed(action) {
                        row = row.child(button(label, action, id));
                    }
                }
            }
            strip = strip.child(row);
        }
        Some(strip.into_any_element())
    }
}

#[cfg(feature = "timeline-bench")]
impl TukaApp {
    pub(super) fn connect_replay_fixture(&mut self) {
        let path = std::env::var_os("TUKA_RUN_HANDOFF").unwrap();
        let data: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        self.api.update_endpoint(crate::sidecar::DaemonEndpoint {
            base_url: format!("http://127.0.0.1:{}", data["port"].as_u64().unwrap()),
            token: data["token"].as_str().unwrap().into(),
            managed: false,
            data_dir: String::new(),
        });
        self.window_visible = true;
    }
    pub(crate) fn replay_queue_start(
        &mut self,
        cx: &mut Context<Self>,
    ) -> tokio::task::JoinHandle<anyhow::Result<String>> {
        self.connect_replay_fixture();
        let api = self.api.clone();
        cx.notify();
        self.rt.spawn(async move {
            api.async_enabled().await;
            anyhow::ensure!(api.shared_runs(), "fixture did not advertise sessionRunsV1");
            let pending = api.pending_sessions().await?;
            anyhow::ensure!(
                pending.len() == 1
                    && pending[0].pause_reason == "restart"
                    && pending[0]
                        .queue
                        .first()
                        .is_some_and(|i| i.input["message"] == "recover me"),
                "missing pre-create queue"
            );
            let sides = api.list_side_chats("chat").await?;
            Ok(sides
                .first()
                .map(|s| s.id.clone())
                .unwrap_or_else(|| "chat".to_string()))
        })
    }
    pub(crate) fn replay_queue_step(
        &mut self,
        sid: &str,
        step: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (bool, Option<gpui::Bounds<gpui::Pixels>>) {
        if self.current_vm.session_id != sid {
            self.current_vm.session_id = sid.to_string();
        }
        if step == 0 && !self.shared.snapshots.0.contains_key(sid) {
            self.sync_run(sid, cx);
            return (false, None);
        }
        let Some(s) = self.shared.snapshots.0.get(sid) else {
            return (false, None);
        };
        let Some(item) = s.queue.first() else {
            return (false, None);
        };
        let action = match step {
            0 if s.active.is_some() && s.pause_reason.is_empty() => "pause",
            1 if s.pause_reason == "manual" && item.state == "queued" => "begin_edit",
            2 if item.state == "editing" => {
                let Some(editor) = self.shared.editors.get(&item.item_id) else {
                    return (false, None);
                };
                editor.update(cx, |e, cx| e.set_value("edited", window, cx));
                "save_edit"
            }
            3 if item.state == "queued"
                && item.input["message"] == "edited"
                && s.pause_reason == "manual" =>
            {
                return (true, None);
            }
            _ => return (false, None),
        };
        (
            false,
            self.shared
                .bounds
                .borrow()
                .get(action)
                .copied()
                .filter(|b| b.size.width > px(0.)),
        )
    }

    pub(crate) fn replay_opening(&mut self, title_first: bool, cx: &mut Context<Self>) {
        if title_first {
            self.start_global_event_listener(cx);
        }
        self.sidebar_visible = true;
        self.sidebar_group_by = SidebarGroupBy::Flat;
        self.start_new_chat(cx);
        self.start_run_request(
            RunSSERequest {
                message: if title_first { "native-title-first" } else { "native-body-first" }.into(),
                session_id: None,
                project_id: None,
                mode: None,
                model: Some("openai".into()),
                chat_model: None,
                images: vec![],
                files: vec![],
            },
            cx,
        );
    }

    pub(crate) fn replay_opening_state(&self, expected: &str) -> (bool, bool, bool) {
        let vm = &self.current_vm;
        let sidebar = self.task_lists.get(&TaskListScope::Global).is_some_and(|list| {
            list.page.sessions.iter().any(|s| s.id == vm.session_id && s.title == expected)
        });
        (vm.title == expected, sidebar, !vm.session_id.is_empty() && !vm.running)
    }

    pub(crate) fn replay_notice_step(&mut self, step: usize, cx: &mut Context<Self>) -> bool {
        let sid = &self.current_vm.session_id;
        let Some(snap) = self.shared.snapshots.0.get(sid) else {
            return false;
        };
        let notice = self.run_notices.get(sid);
        let message = match step {
            0 if snap.active.is_none() && !self.session_loading => "native-quota",
            1 if snap
                .last_run_error
                .as_ref()
                .is_some_and(|e| e.code == "rate_limited")
                && notice.is_some_and(|n| n.message().contains("额度"))
                && !self.session_loading =>
            {
                "native-recover"
            }
            2 if snap.active.is_some() && self.current_vm.running => {
                assert!(
                    notice.is_none(),
                    "previous failure still shown during retry"
                );
                return true;
            }
            3 if snap.active.is_none() && !self.current_vm.running && !self.session_loading => {
                assert!(
                    snap.last_run_error.is_none() && notice.is_none(),
                    "failure after recovery"
                );
                return true;
            }
            _ => return false,
        };
        self.submit_shared_request(
            RunSSERequest {
                session_id: Some(sid.clone()),
                message: message.into(),
                project_id: None,
                mode: None,
                model: None,
                chat_model: None,
                images: vec![],
                files: vec![],
            },
            false,
            cx,
        );
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::session_runs::Attempt;

    fn snapshot() -> Snapshot {
        serde_json::from_str(include_str!(
            "../../../../testdata/session-runs/v1/expected/snapshot.json"
        ))
        .unwrap()
    }

    #[test]
    fn run_notices_follow_attempts_not_queue_edits_or_error_codes() {
        let mut failed = snapshot();
        let error = failed.last_run_error.as_mut().unwrap();
        error.code = "no_compaction_savings".into();
        error.message = "压缩失败".into();
        let mut next = failed.clone();
        next.revision += 1;
        next.queue.clear();
        assert!(!notice_superseded(Some(&failed), &next));

        // No active poll between two failures, even with the same error code.
        next.last_run_error.as_mut().unwrap().run_id = "retry".into();
        assert!(notice_superseded(Some(&failed), &next));
        next.last_run_error = None;
        assert!(notice_superseded(Some(&failed), &next));
        let idle = next.clone();
        next.last_finish_at += 1;
        assert!(notice_superseded(Some(&idle), &next));
        next = idle.clone();
        next.history_epoch += 1;
        assert!(notice_superseded(Some(&idle), &next));

        next.active = Some(Attempt {
            run_id: "active".into(),
            kind: "manual_compaction".into(),
            phase: "running".into(),
            can_steer: false,
        });
        assert!(notice_superseded(None, &next));
        assert!(notice_superseded(Some(&next), &next));
        assert_eq!(
            RunNotice::failure("future_error", "失败").as_deref(),
            Some("失败")
        );
        assert!(RunNotice::failure("cancelled", "已取消").is_none());
        assert!(RunNotice::failure("internal", " ").is_none());
    }

    #[test]
    fn sync_run_covers_handoff_quick_completion_and_reattachment() {
        let mut old = snapshot();
        let mut new = old.clone();
        assert_eq!(run_update(None, &new, false), RunUpdate::None);
        assert_eq!(run_update(None, &new, true), RunUpdate::Reload);
        assert_eq!(run_update(Some(&old), &new, false), RunUpdate::None);
        // Idle queue edit/pause should not trigger full-page reload flicker.
        new.revision += 1;
        new.pause_reason = "manual".into();
        assert_eq!(run_update(Some(&old), &new, false), RunUpdate::None);
        // Fast/background completion advances last_finish_at and must reload.
        new = old.clone();
        new.revision += 1;
        new.last_finish_at = 1_700_000_000_000;
        assert_eq!(run_update(Some(&old), &new, false), RunUpdate::Reload);
        // Legacy daemon without lastFinishAt still reloads when queue/pause unchanged.
        new = old.clone();
        new.revision += 1;
        assert_eq!(run_update(Some(&old), &new, false), RunUpdate::Reload);
        new = old.clone();
        new.history_epoch += 1;
        assert_eq!(run_update(Some(&old), &new, false), RunUpdate::Reload);
        new = old.clone();
        new.last_run_error = None;
        assert_eq!(run_update(Some(&old), &new, false), RunUpdate::Reload);
        new.active = Some(Attempt {
            run_id: "one".into(),
            kind: "message".into(),
            phase: "running".into(),
            can_steer: true,
        });
        assert_eq!(run_update(Some(&old), &new, false), RunUpdate::Attach);
        old = new.clone();
        assert_eq!(run_update(Some(&old), &new, false), RunUpdate::Attach);
        assert_eq!(run_update(Some(&old), &new, true), RunUpdate::None);
        new.active.as_mut().unwrap().run_id = "two".into();
        assert_eq!(run_update(Some(&old), &new, true), RunUpdate::Reload);
        new.active = None;
        assert_eq!(run_update(Some(&old), &new, true), RunUpdate::Reload);
    }

    #[test]
    fn begin_edit_does_not_flash_conflict_and_failure_clears_lease() {
        let mut ui = SharedRuns::default();
        ui.edit_sessions.insert("item".into(), "side".into());
        ui.pending_edits.insert("item".into());
        ui.leases.insert("item".into(), "lease".into());
        assert!(!ui.conflict("side", "item"));
        ui.snapshots.0.insert("side".into(), snapshot());
        assert!(!ui.conflict("side", "item"));
        ui.forget_edit("item");
        assert!(ui.pending_edits.is_empty() && ui.edit_sessions.is_empty() && ui.leases.is_empty());
        ui.edit_sessions.insert("item".into(), "side".into());
        assert!(ui.conflict("side", "item"));
        ui.remove_session("side");
        assert!(ui.edit_sessions.is_empty() && ui.snapshots.0.is_empty());
    }

    #[test]
    fn pending_draft_is_restored_only_for_definite_rejection() {
        use crate::api::client::session_runs::RunRpcError;
        let mut ui = SharedRuns::default();
        for id in ["accepted", "rejected", "unknown"] {
            ui.submitting.insert(id.into());
            ui.pending.insert(
                id.into(),
                (
                    "side".into(),
                    RunSSERequest {
                        session_id: Some("side".into()),
                        project_id: None,
                        mode: Some("plan".into()),
                        message: id.into(),
                        model: None,
                        chat_model: None,
                        images: vec![],
                        files: vec![],
                    },
                ),
            );
        }
        assert!(ui.finish_submission("accepted", &Ok(())).is_none());
        let err = RunRpcError {
            status: reqwest::StatusCode::CONFLICT,
            error: Default::default(),
        };
        let draft = ui.finish_submission("rejected", &Err(err.into())).unwrap();
        assert_eq!(draft.message, "rejected");
        assert_eq!(draft.mode.as_deref(), Some("plan"));
        assert!(
            ui.finish_submission("unknown", &Err(anyhow::anyhow!("timeout")))
                .is_none()
        );
        assert!(ui.submitting.is_empty());
        assert_eq!(ui.pending.len(), 1);
        assert!(ui.pending.contains_key("unknown") && ui.snapshots.0.is_empty());
        ui.remove_session("side");
        assert!(ui.pending.is_empty());
    }

    #[test]
    fn shared_strip_translates_errors_and_summarizes_attachments() {
        let mut s = snapshot();
        let item = &mut s.queue[0];
        item.input = json!({"message":"  ","images":[{}],"files":[{},{}]});
        item.error_code = "media_missing".into();
        assert_eq!(item_label(item), "客户端 · 排队中 · 附件已失效 · 附件（3）");
        item.origin = "weixin".into();
        item.input = serde_json::Value::Null;
        assert!(item_label(item).contains("正文已隐藏"));
        for code in [
            "restart",
            "manual",
            "mutation_failed",
            "edit_expired",
            "needs_review",
            "forbidden",
            "origin_unavailable",
            "reply_unavailable",
            "channel_failed",
            "lease_expired",
            "schedule_failed",
            "auth_required",
            "permission_denied",
            "output_limit",
            "provider_protocol_error",
            "budget_exceeded",
        ] {
            assert_ne!(run_label(code), "请核对会话");
        }
        let mut ui = SharedRuns::default();
        ui.snapshots.0.insert("side".into(), s);
        assert!(!ui.blocks_compaction("side"));
        ui.snapshots.0.get_mut("side").unwrap().pause_reason.clear();
        assert!(ui.blocks_compaction("side"));
    }
}
