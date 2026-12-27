use super::*;
use crate::api::client::session_runs::operation;
use crate::state::session_runs::{Projections, Snapshot};
use serde_json::json;

#[derive(Default)]
pub(super) struct SharedRuns {
    #[cfg(feature = "timeline-bench")]
    bounds: std::rc::Rc<std::cell::RefCell<HashMap<String, gpui::Bounds<gpui::Pixels>>>>,
    pub(super) snapshots: Projections,
    uncreated: Vec<Snapshot>,
    recovery_generation: u64,
    pub(super) pending: HashMap<String, (String, RunSSERequest)>,
    pub(super) leases: HashMap<String, String>,
    pub(super) editors: HashMap<String, Entity<InputState>>,
    pub(super) edit_sessions: HashMap<String, String>,
}
impl TukaApp {
    pub(super) fn reconcile_shared(&mut self, cx: &mut Context<Self>) {
        if self.shared.pending.is_empty() || !self.window_visible {
            return;
        }
        let ids: Vec<_> = self.shared.pending.keys().cloned().collect();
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
                for (id, sid) in found {
                    if this.shared.pending.remove(&id).is_some() && !sid.is_empty() {
                        this.sync_run(&sid, cx);
                    }
                }
            });
        })
        .detach();
    }
    pub(super) fn sync_runs(&mut self, cx: &mut Context<Self>) {
        if !self.window_visible {
            return;
        }
        let sid = self.current_vm.session_id.clone();
        self.sync_uncreated(cx);
        self.sync_run(&sid, cx);
        if let Some(key) = self.right_wb.active_side_chat_key() {
            self.sync_run(&key, cx);
        }
    }
    fn sync_uncreated(&mut self, cx: &mut Context<Self>) {
        if !self.window_visible || !self.api.shared_runs() {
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
        if !self.api.shared_runs() || self.shared.uncreated.is_empty() {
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
            let preview = head.input["message"].as_str().unwrap_or("");
            let row = h_flex()
                .gap_1()
                .child(div().flex_1().truncate().child(format!(
                    "未建会话 · {} · {} {} {}",
                    head.origin, snap.pause_reason, head.error_code, preview
                )));
            strip = strip.child(match head.state.as_str() {
                "queued" => row
                    .child(button("恢复", "resume"))
                    .child(button("移除", "remove")),
                "blocked" if head.error_code == "lease_expired" => row
                    .when(self.api.remote.is_some(), |row| {
                        row.child(button("以当前设备权限接管", "take_over"))
                    })
                    .child(button("移除", "remove")),
                "blocked" => row
                    .child(button("重试", "retry_blocked"))
                    .child(button("移除", "remove")),
                "needs_review" => row.child(button("已核对，不重发", "resolve_review")),
                _ => row.child("请在原设备完成编辑"),
            });
        }
        Some(strip.into_any_element())
    }
    pub(super) fn sync_run(&mut self, sid: &str, cx: &mut Context<Self>) {
        if !self.window_visible || sid.is_empty() {
            return;
        }
        let api = self.api.clone();
        let target = (api.remote_id().to_owned(), api.generation());
        let sid = sid.to_owned();
        let task = self.rt.spawn(async move {
            api.async_enabled().await;
            if !api.shared_runs() {
                return None;
            }
            api.run_state(&sid).await.ok()
        });
        cx.spawn(async move |this, cx| {
            let Ok(Some(snap)) = task.await else { return };
            let _ = this.update(cx, |this, cx| {
                if this.api.remote_id() != target.0 || this.api.generation() != target.1 {
                    return;
                }
                let (instance, boot) = this.api.shared_identity();
                let sid = snap.session_id.clone();
                let compacting = snap
                    .active
                    .as_ref()
                    .is_some_and(|a| a.kind == "manual_compaction");
                let old = this.shared.snapshots.0.get(&sid);
                let run_changed = old.and_then(|s| s.active.as_ref()).map(|r| &r.run_id)
                    != snap.active.as_ref().map(|r| &r.run_id);
                let settled = old.is_some_and(|s| {
                    s.history_epoch != snap.history_epoch
                        || s.active.is_some() && snap.active.is_none()
                });
                let running = snap.active.is_some();
                if this.shared.snapshots.apply(snap, &instance, &boot) {
                    if sid == this.current_vm.session_id && !this.session_loading {
                        if running && (run_changed || !this.current_vm.running) {
                            this.running_sessions.insert(sid.clone());
                            this.attach_running_session_stream(sid.clone(), cx);
                        } else if settled && !running {
                            this.run_stream_gen += 1;
                            this.current_vm.running = false;
                            this.running_sessions.remove(&sid);
                            this.cancelling_sessions.remove(&sid);
                            this.pending_steers.remove(&sid);
                            this.reload_session(sid.clone(), None, cx);
                        }
                    } else if (run_changed || settled)
                        && this
                            .right_wb
                            .side_chat_tabs
                            .get(&sid)
                            .is_some_and(|t| t.can_refresh())
                    {
                        this.load_side_chat_detail(&sid, cx);
                    }
                    if compacting {
                        this.compacting_sessions.insert(sid);
                    } else {
                        this.compacting_sessions.remove(&sid);
                    }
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
        let snapshot = self.shared.snapshots.0.get(&sid);
        let epoch = snapshot.map(|s| s.history_epoch);
        let active = snapshot
            .and_then(|s| s.active.as_ref())
            .filter(|run| run.can_steer)
            .map(|run| run.run_id.clone());
        self.shared
            .pending
            .insert(op.clone(), (sid.clone(), req.clone()));
        let id = op.clone();
        let key = sid.clone();
        let task = self.rt.spawn(async move {
            let epoch = match epoch {
                Some(n) => n,
                None => api.run_state(&key).await?.history_epoch,
            };
            if steer {
                let run=active.ok_or_else(||anyhow::anyhow!("当前运行不接受实时引导"))?;
                anyhow::ensure!(req.mode.as_deref()!=Some("plan") && req.files.is_empty() && req.images.is_empty(),"附件与 Plan 不能用作实时引导");
                api.run_action(&key,json!({"action":"steer","message":req.message,"targetRunId":run,"historyEpoch":epoch,"operationId":id})).await
            }else{api.submit_shared(&req, &id, epoch).await.map(|_|())}
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.api.remote_id() != target.0 || this.api.generation() != target.1 {
                    return;
                }
                match result {
                    Ok(Ok(_)) => {
                        this.shared.pending.remove(&op);
                        this.sync_run(&sid, cx);
                    }
                    _ => this.set_banner(
                        "提交未确认，请核对会话后恢复草稿。不会自动重发。",
                        true,
                        cx,
                    ),
                }
                cx.notify();
            });
        })
        .detach();
    }
    pub(super) fn stop_shared(&mut self, sid: &str, cx: &mut Context<Self>) -> bool {
        if !self.api.shared_runs() {
            return false;
        }
        if self.pending_questions.contains_key(sid)
            || self
                .shared
                .snapshots
                .0
                .get(sid)
                .is_some_and(|s| s.question_id.is_some())
        {
            self.shared_action(sid, "cancel_question", "", cx);
        } else if self
            .shared
            .snapshots
            .0
            .get(sid)
            .is_some_and(|s| s.active.is_some())
        {
            self.shared_action(sid, "stop", "", cx)
        } else if let Some((op, _)) = self.shared.pending.iter().find(|(_, v)| v.0 == sid) {
            let op = op.clone();
            let api = self.api.clone();
            self.rt.spawn(async move {
                let _ = api.cancel_operation(&op).await;
            });
        } else {
            self.sync_run(sid, cx);
            self.set_banner("正在核对当前运行，请确认后再停止", false, cx);
        }
        true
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
            body["itemId"] = json!(id);
            body["itemVersion"] = json!(item.item_version);
            if action == "begin_edit" {
                let lease = operation();
                body["operationId"] = json!(lease);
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
                if !matches!(result, Ok(Ok(()))) {
                    if action == "begin_edit" {
                        this.shared.leases.remove(&id);
                    }
                    this.set_banner("队列已变化或操作未确认，已重新读取", true, cx);
                } else if matches!(action, "abort_edit" | "save_edit" | "remove") {
                    this.shared.editors.remove(&id);
                    this.shared.edit_sessions.remove(&id);
                    this.shared.leases.remove(&id);
                }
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
        if !self.api.shared_runs() {
            return None;
        }
        let s = self.shared.snapshots.0.get(sid)?;
        let pending = self.shared.pending.iter().find(|(_, v)| v.0 == sid);
        let conflicts: Vec<_> = self
            .shared
            .edit_sessions
            .iter()
            .filter(|(id, session)| {
                session.as_str() == sid
                    && (!self.shared.leases.contains_key(*id)
                        || !s
                            .queue
                            .iter()
                            .any(|item| item.item_id == **id && item.state == "editing"))
            })
            .collect();
        if s.queue.is_empty()
            && pending.is_none()
            && conflicts.is_empty()
            && s.last_run_error.is_none()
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
                        this.shared.edit_sessions.insert(id.clone(), sid.clone());
                        let value = this
                            .shared
                            .snapshots
                            .0
                            .get(&sid)
                            .and_then(|s| s.queue.iter().find(|i| i.item_id == id))
                            .and_then(|i| i.input["message"].as_str())
                            .unwrap_or_default()
                            .to_string();
                        this.shared.editors.entry(id.clone()).or_insert_with(|| {
                            cx.new(|cx| InputState::new(window, cx).default_value(value))
                        });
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
        if let Some(error) = &s.last_run_error {
            strip = strip.child(match error.code.as_str() {
                "delivery_unknown" => "原渠道投递未确认，请先核对，不会自动重发".to_owned(),
                "interrupted" | "needs_review" => {
                    "上次运行中断，请核对历史和已执行的操作".to_owned()
                }
                code => format!("上次运行未完成 · {code}"),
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
        if let Some((id, _)) = pending {
            let id = id.clone();
            strip = strip.child(
                Button::new("restore-unconfirmed")
                    .xsmall()
                    .label("提交核对中 · 取回草稿")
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
        if !s.queue.is_empty() {
            strip = strip.child(
                h_flex()
                    .justify_between()
                    .child(format!("共享队列 · {}  {}", s.queue.len(), s.pause_reason))
                    .child(if s.pause_reason.is_empty() {
                        button("暂停", "pause", "")
                    } else {
                        button("恢复", "resume", "")
                    }),
            );
        }
        for item in &s.queue {
            let id = &item.item_id;
            let mut row = h_flex()
                .gap_1()
                .child(div().flex_1().truncate().child(format!(
                    "{} · {} {} {}",
                    item.origin,
                    item.state,
                    item.error_code,
                    item.input["message"].as_str().unwrap_or("附件")
                )));
            match item.state.as_str() {
                "needs_review" => row = row.child(button("已核对，不重发", "resolve_review", id)),
                "converting" => {}
                "editing" => {
                    if let Some(editor) = self.shared.editors.get(id)
                        && self.shared.leases.contains_key(id)
                    {
                        strip = strip.child(Input::new(editor));
                        row = row.child(button("保存", "save_edit", id)).child(button(
                            "取消编辑",
                            "abort_edit",
                            id,
                        ));
                    } else {
                        row = row.child("其他设备编辑中");
                    }
                }
                _ => {
                    if item.state == "blocked" {
                        if item.error_code == "model_switch_context_exceeded" {
                            let selected =
                                item.input["chatModel"]["id"].as_str().unwrap_or("跟随设置");
                            strip = strip.child(format!(
                                "{selected} 上下文不足 · 原模型 {}",
                                item.previous_model
                            ));
                            row = row.child(button("改回原模型", "retry_previous_model", id));
                        }
                        if item.error_code == "lease_expired" {
                            row = row.when(self.api.remote.is_some(), |row| {
                                row.child(button("以当前设备权限接管", "take_over", id))
                            });
                        } else {
                            row = row.child(button("重试", "retry_blocked", id))
                        }
                    } else if s.active.as_ref().is_some_and(|a| a.can_steer)
                        && item.origin == "client"
                        && item.input["mode"] != "plan"
                        && item.input["images"].is_null()
                        && item.input["files"].is_null()
                    {
                        row = row.child(button("实时引导", "convert_to_steer", id))
                    } else if s.active.is_none() {
                        row = row.child(button("优先发送", "send_now", id))
                    };
                    if item.origin == "client" {
                        row = row.child(button("编辑", "begin_edit", id))
                    };
                    row = row.child(button("移除", "remove", id))
                }
            }
            strip = strip.child(row)
        }
        Some(strip.into_any_element())
    }
}

#[cfg(feature = "timeline-bench")]
impl TukaApp {
    pub(crate) fn replay_queue_start(
        &mut self,
        cx: &mut Context<Self>,
    ) -> tokio::task::JoinHandle<anyhow::Result<String>> {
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
}
