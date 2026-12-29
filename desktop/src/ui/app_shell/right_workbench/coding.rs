use super::*;
use serde::Deserialize;
use serde_json::Value;

#[derive(Default)]
pub(super) struct CodingSubagentTabState {
    vm: SessionViewModel,
    plan_cache: TimelinePlanCache,
    scroll: ScrollHandle,
    expanded_thinking: HashSet<String>,
    expanded_tools: HashSet<String>,
    activity_overrides: ActivityOverrides,
    subagent_session_id: Option<String>,
    meta: Option<SubagentSessionMeta>,
    tokens: i32,
    loading: bool,
    detail: page_read::DetailRead,
    error: Option<String>,
    generation: Rc<()>,
    terminal: bool,
    // Preserve deltas arriving while the snapshot is in flight. The VM deduplicates
    // canonical events by ID, including events already present in that snapshot.
    pending: Vec<EventView>,
    paused: bool,
}

impl CodingSubagentTabState {
    fn apply_payload(&mut self, payload: &Value) {
        let Some(event) = payload
            .get("event")
            .and_then(|v| EventView::deserialize(v).ok())
        else {
            return;
        };
        if self.terminal
            || self
                .subagent_session_id
                .as_deref()
                .is_some_and(|id| payload["subagentSessionId"] != id)
        {
            return;
        }
        self.vm.apply_event(&event);
        // A manual refresh can also begin halfway through a streamed response.
        // Keep its unfinished deltas until reset or canonical replacement.
        if !event.partial || event.reset {
            self.pending
                .retain(|p| !p.partial || p.response_id != event.response_id);
        }
        if self.loading || (event.partial && !event.reset) {
            self.pending.push(event);
        }
        if !self.paused {
            self.scroll.scroll_to_bottom();
        }
    }

    fn hydrate(&mut self, mut vm: SessionViewModel) {
        if vm.running && !self.terminal {
            vm.apply_events(&self.pending);
        } else {
            vm.running = false;
            self.terminal = true;
        }
        self.vm = vm;
        self.plan_cache.invalidate_replay();
        if !self.paused {
            self.scroll.scroll_to_bottom();
        }
    }
}

impl TukaApp {
    pub(in crate::ui::app_shell) fn receive_coding_event(
        &mut self,
        payload: &Value,
        cx: &mut Context<Self>,
    ) -> bool {
        let field = |name: &str| payload[name].as_str().filter(|s| !s.is_empty());
        let (Some(parent), Some(inv), Some(call)) =
            (field("sessionId"), field("invocationId"), field("callId"))
        else {
            return false;
        };
        let key = (parent.to_owned(), inv.to_owned(), call.to_owned());
        if let Some(id) =
            field("subagentSessionId").or_else(|| payload["result"]["subagent_session_id"].as_str())
        {
            self.right_wb
                .coding_ids
                .entry(key.clone())
                .or_insert_with(|| id.to_owned());
        }
        let Some(st) = self.right_wb.coding_tabs.get_mut(&key) else {
            return false;
        };
        if let (Some(expected), Some(actual)) =
            (&st.subagent_session_id, field("subagentSessionId"))
            && expected != actual
        {
            return false;
        }
        if payload["completed"] == true && !st.terminal {
            st.terminal = true;
            st.vm.running = false;
            self.sync_coding_tab(&key, Some(Intent::Changed), cx);
        } else if !st.terminal {
            if st.subagent_session_id.is_none() {
                self.sync_coding_tab(&key, None, cx);
            }
            if let Some(st) = self.right_wb.coding_tabs.get_mut(&key) {
                st.apply_payload(payload);
            }
        }
        self.current_vm.session_id == parent || self.has_side_chat_session(parent)
    }

    pub(in crate::ui::app_shell) fn sync_coding_tabs(
        &mut self,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        let keys: Vec<_> = self
            .right_wb
            .tabs
            .iter()
            .filter_map(|tab| tab.kind.coding_key())
            .collect();
        for key in keys {
            self.right_wb.coding_tabs.entry(key.clone()).or_default();
            self.sync_coding_tab(&key, force.then_some(Intent::Changed), cx);
        }
    }

    pub(super) fn sync_coding_tab(
        &mut self,
        key: &AgentProgressKey,
        intent: Option<Intent>,
        cx: &mut Context<Self>,
    ) {
        let tc = self
            .chat_vm(&key.0)
            .and_then(|vm| vm.tool_call(&key.1, &key.2));
        let terminal =
            tc.is_some_and(|t| t.completed && t.active_background_subagent_task_id().is_none());
        let id = tc
            .and_then(|t| t.result.as_ref()?["subagent_session_id"].as_str())
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .or_else(|| self.right_wb.coding_ids.get(key).cloned());
        let Some(st) = self.right_wb.coding_tabs.get_mut(key) else {
            return;
        };
        let Some(id) = id.or_else(|| st.subagent_session_id.clone()) else {
            if terminal {
                st.terminal = true;
                st.error = Some("没有可回放的编码子会话".into());
            }
            return;
        };
        if intent.is_none()
            && st.subagent_session_id.as_ref() == Some(&id)
            && (!terminal || st.terminal)
        {
            return;
        }
        let instance = self.api.read_generation();
        let intent = if terminal && !st.terminal {
            Intent::Changed
        } else {
            intent.unwrap_or(Intent::Read)
        };
        st.terminal |= terminal;
        let Some(ticket) = st.detail.begin((instance, id.clone()), intent) else {
            return;
        };
        st.vm.running = !st.terminal;
        st.subagent_session_id = Some(id.clone());
        st.loading = true;
        st.error = None;
        st.generation = Rc::new(());
        let generation = st.generation.clone();
        let api = self.api.clone();
        let parent = key.0.clone();
        let key = key.clone();
        let job = self.rt.spawn(async move {
            let detail = api.get_subagent_session(&parent, &id).await?;
            let vm = replay_side_chat(&detail, &api);
            Ok::<_, anyhow::Error>((vm, detail.subagent, detail.usage))
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                let Some(st) = this.right_wb.coding_tabs.get_mut(&key) else {
                    return;
                };
                if !Rc::ptr_eq(&generation, &st.generation) {
                    return;
                }
                let Some(dirty) = st.detail.finish(ticket) else {
                    return;
                };
                st.loading = false;
                if this.api.read_generation() != instance {
                    cx.notify();
                    return;
                }
                if dirty {
                    this.sync_coding_tab(&key, Some(Intent::Read), cx);
                    return;
                }
                match result {
                    Ok(Ok((vm, meta, usage))) => {
                        st.meta = meta;
                        st.tokens = usage.map_or(0, |u| u.total_tokens);
                        st.hydrate(vm);
                    }
                    Ok(Err(e)) => st.error = Some(e.to_string()),
                    Err(e) => st.error = Some(e.to_string()),
                }
                st.pending
                    .retain(|event| event.partial && !event.reset && !st.terminal);
                cx.notify();
            });
        })
        .detach();
    }

    fn coding_callbacks(
        &self,
        key: &AgentProgressKey,
        scope: &str,
        cx: &Context<Self>,
    ) -> ChatTimelineCallbacks {
        let st = &self.right_wb.coding_tabs[key];
        let copy = cx.entity().clone();
        let inspect = copy.clone();
        let thinking = copy.clone();
        let tool = copy.clone();
        let activity = copy.clone();
        let thinking_key = key.clone();
        let tool_key = key.clone();
        let activity_key = key.clone();
        ChatTimelineCallbacks {
            on_stage_terminal: None,
            on_work_action: Rc::new(|_, _, _, _| {}),
            latest_steps: Default::default(),
            subagent_live_stats: Default::default(),
            subagent_usage: Default::default(),
            subagent_compaction: Default::default(),
            background_tasks: Default::default(),
            selected_agent: None,
            selected_shell: None,
            running: st.vm.running,
            steps_mode: self.conversation_steps_mode,
            copied_key: cx
                .try_global::<CopyFeedback>()
                .and_then(|f| f.copied_key.clone()),
            on_copy_text: Rc::new(move |id, text, cx| {
                copy.update(cx, |app, cx| app.copy_with_feedback(id, text, cx))
            }),
            on_open_agent: Rc::new(|_, _, _| {}),
            on_cancel_subagent: Rc::new(|_, _| {}),
            on_open_shell: None,
            on_open_background_task: Rc::new(|_, _| {}),
            on_toggle_thinking: Rc::new(move |id, cx| {
                thinking.update(cx, |app, cx| {
                    if let Some(st) = app.right_wb.coding_tabs.get_mut(&thinking_key) {
                        if !st.expanded_thinking.remove(&id) {
                            st.expanded_thinking.insert(id);
                        }
                        st.plan_cache.invalidate_disclosures();
                        cx.notify();
                    }
                })
            }),
            on_toggle_tool: Rc::new(move |id, cx| {
                tool.update(cx, |app, cx| {
                    if let Some(st) = app.right_wb.coding_tabs.get_mut(&tool_key) {
                        if !st.expanded_tools.remove(&id) {
                            st.expanded_tools.insert(id);
                        }
                        st.plan_cache.invalidate_disclosures();
                        cx.notify();
                    }
                })
            }),
            on_toggle_activity: Rc::new(move |id, expansion, tail, action, cx| {
                activity.update(cx, |app, cx| {
                    if let Some(st) = app.right_wb.coding_tabs.get_mut(&activity_key) {
                        toggle_activity_override(
                            &mut st.activity_overrides,
                            id,
                            expansion,
                            tail,
                            app.conversation_steps_mode,
                            action,
                        );
                        st.plan_cache.invalidate_activity_rows();
                        cx.notify();
                    }
                })
            }),
            on_rollback: Rc::new(|_, _, _| {}),
            expanded_tools: st.expanded_tools.clone(),
            pending_call_id: None,
            on_focus_question: Rc::new(|_, _| {}),
            on_open_settings: Rc::new(|_| {}),
            on_inspect_file: Rc::new(move |path, cx| {
                inspect.update(cx, |app, cx| app.load_file_diff(path, cx))
            }),
            on_preview_image: Self::work_preview(cx),
            id_prefix: Some(format!("{scope}:")),
            a11y_prefix: Some(format!("tuka.{scope}")),
            allow_rollback: false,
        }
    }

    pub(super) fn render_coding_tab(
        &mut self,
        key: AgentProgressKey,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let scope = format!("coding:{}:{}:{}", key.0, key.1, key.2);
        let callbacks = self.coding_callbacks(&key, &scope, cx);
        let st = &self.right_wb.coding_tabs[&key];
        let tc = self
            .chat_vm(&key.0)
            .and_then(|vm| vm.tool_call(&key.1, &key.2));
        let result = tc.and_then(|t| t.result.as_ref()).unwrap_or(&Value::Null);
        let meta = st.meta.as_ref();
        let title = tc
            .and_then(|t| t.args.as_ref()?["task"].as_str())
            .filter(|t| !t.is_empty())
            .unwrap_or(if st.vm.title.is_empty() {
                "编码子代理"
            } else {
                &st.vm.title
            })
            .to_owned();
        let task = tc
            .and_then(ToolCallItem::active_background_subagent_task_id)
            .or_else(|| meta?.task_id.as_deref())
            .filter(|id| !id.is_empty() && !st.terminal)
            .map(str::to_owned);
        let status = if st.terminal && result["completed"] != true {
            meta.and_then(|m| m.status.as_deref())
                .or_else(|| result["status"].as_str())
        } else {
            result["status"]
                .as_str()
                .or_else(|| meta?.status.as_deref())
        }
        .unwrap_or("");
        let label = if st.terminal {
            if tc.is_some_and(ToolCallItem::is_interrupted_result)
                || matches!(status, "cancelled" | "interrupted")
            {
                "已停止"
            } else if status == "failed" || result["error"].as_str().is_some_and(|e| !e.is_empty())
            {
                "失败"
            } else if tc.is_some_and(ToolCallItem::is_partial_subagent_status)
                || matches!(status, "partial" | "timed_out")
            {
                "部分完成"
            } else {
                "已完成"
            }
        } else if status == "cancelling" {
            "正在停止"
        } else if !self.agent_steps.contains_key(&key)
            && self
                .agent_status
                .get(&key)
                .map_or(status == "queued", |a| a == "queued")
        {
            "排队中"
        } else {
            "运行中"
        };
        let steps = result["steps"]
            .as_u64()
            .or_else(|| result["step"].as_u64())
            .unwrap_or(0)
            .max(
                self.agent_steps
                    .get(&key)
                    .and_then(|s| s.keys().next_back())
                    .copied()
                    .unwrap_or(0),
            );
        let steps = if steps == 0 {
            st.vm.tool_call_count() as u64
        } else {
            steps
        };
        let files = result["changed_files"]
            .as_array()
            .map(Vec::len)
            .or_else(|| meta?.changed_files.as_ref().map(Vec::len));
        let tokens = self
            .agent_usage
            .get(&key)
            .map_or(0, ReplyUsage::effective_total_tokens)
            .max(st.tokens)
            .max(
                ReplyUsage::from_subagent_usage_json(&result["usage"])
                    .map_or(0, |u| u.effective_total_tokens()),
            );
        let actual_model = result["model"]
            .as_str()
            .filter(|m| !m.is_empty() && *m != "selected")
            .or_else(|| {
                (!st.vm.model.is_empty() && st.vm.model != "selected")
                    .then_some(st.vm.model.as_str())
            });
        let mut stats = String::new();
        if let Some(m) = actual_model {
            stats.push_str(m);
            stats.push_str(" · ");
        }
        stats.push_str(&format!("{steps} 步"));
        if let Some(n) = files {
            stats.push_str(&format!(" · 改动 {n} 个文件"));
        }
        if tokens > 0 {
            stats.push_str(&format!(" · {tokens} Tokens"));
        }
        let parent = key.0.clone();
        let refresh = key.clone();
        let theme = cx.theme();
        let color = match label {
            "失败" => theme.danger,
            "已完成" => theme.success,
            "已停止" | "部分完成" => theme.warning,
            _ => theme.primary,
        };
        let header = v_flex()
            .w_full()
            .px_3()
            .py_2()
            .gap_1()
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .gap_2()
                    .w_full()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_semibold()
                            .child(title),
                    )
                    .child(
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_full()
                            .bg(color.opacity(0.12))
                            .text_color(color)
                            .text_xs()
                            .child(label),
                    )
                    .when_some(task.filter(|_| status != "cancelling"), |el, id| {
                        el.child(
                            Button::new(named_id(format!("{scope}:stop")))
                                .ghost()
                                .xsmall()
                                .label("停止")
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    app.cancel_background_subagent(parent.clone(), id.clone(), cx)
                                })),
                        )
                    })
                    .child(
                        Button::new(named_id(format!("{scope}:refresh")))
                            .ghost()
                            .xsmall()
                            .tooltip("刷新编码子会话")
                            .icon(Icon::new(IconName::RefreshCw).xsmall())
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.sync_coding_tab(&refresh, Some(Intent::Read), cx)
                            })),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(stats),
            );
        let st = self.right_wb.coding_tabs.get_mut(&key).unwrap();
        let mut body = v_flex().w_full().min_w_0().pb_4();
        if let Some(err) = &st.error {
            body = body.child(
                div()
                    .p_3()
                    .text_xs()
                    .text_color(theme.danger)
                    .child(err.clone()),
            );
        }
        if !st.vm.turns.is_empty() {
            let ctx = ChatEmptyStateContext {
                primary_root: st.vm.workspace_roots.first().cloned().unwrap_or_default(),
                show_model_setup_hint: false,
            };
            body = body.child(
                gpui::image_cache(self.subagent_image_cache.clone())
                    .w_full()
                    .min_w_0()
                    .child(render_side_chat_timeline(
                        &st.vm,
                        &mut st.plan_cache,
                        &self.api,
                        &ctx,
                        &st.expanded_thinking,
                        &st.expanded_tools,
                        &st.activity_overrides,
                        &callbacks,
                        &mut HashMap::new(),
                        cx,
                    )),
            );
        }
        if st.loading
            || (st.error.is_none()
                && !st.terminal
                && (label == "排队中" || st.vm.turns.last().is_none_or(|t| t.is_user())))
        {
            body = body.child(
                h_flex()
                    .px_4()
                    .pt_2()
                    .gap_2()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(Spinner::new().xsmall())
                    .child(if st.loading {
                        "正在加载编码子会话…"
                    } else if label == "排队中" {
                        "排队中…"
                    } else {
                        "正在后台运行编码子代理…"
                    }),
            );
        }
        v_flex()
            .size_full()
            .min_h_0()
            .child(header)
            .child(
                div()
                    .id(named_id(format!("{scope}:scroll")))
                    .flex_1()
                    .min_h_0()
                    .track_scroll(&st.scroll)
                    .overflow_y_scrollbar()
                    .on_scroll(cx.listener(move |app, event: &gpui::ScrollEvent, _, _| {
                        if let Some(st) = app.right_wb.coding_tabs.get_mut(&key) {
                            let dy = event.delta.pixel_delta(px(20.)).y;
                            if dy > px(0.) {
                                st.paused = true;
                            } else if dy < px(0.)
                                && st.scroll.max_offset().y + st.scroll.offset().y <= px(48.)
                            {
                                st.paused = false;
                            }
                        }
                    }))
                    .child(body),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn coding_agent_event_stream_survives_replay_reset_and_terminal_calibration() {
        let mut state = CodingSubagentTabState {
            subagent_session_id: Some("R".into()),
            ..Default::default()
        };
        let delta = |id: &str, text: &str, reset: bool| {
            json!({
                "sessionId":"parent","invocationId":"outer","callId":"call","subagentSessionId":id,
                "event":{"id":"E","responseId":"A","invocationId":"inner","author":"tuka_coding_subagent",
                    "partial":true,"reset":reset,"parts":[{"type":"text","text":text}]}
            })
        };
        state.apply_payload(&delta("other", "不应出现", false));
        assert!(state.vm.turns.is_empty());
        state.apply_payload(&delta("R", "检查", false));
        state.loading = true;
        state.apply_payload(&delta("R", "解析器", false));
        assert_eq!(state.vm.turns[0].raw_text(), "检查解析器");
        let mut vm = SessionViewModel::new("R");
        vm.running = true;
        state.hydrate(vm);
        assert_eq!(state.vm.turns[0].raw_text(), "检查解析器");
        assert_eq!(state.vm.turns[0].invocation_id, "inner");
        state.apply_payload(&delta("R", "", true));
        assert!(state.vm.turns.is_empty());
        state.apply_payload(&delta("R", "草稿", false));
        let detail: SessionDetailResponse = serde_json::from_value(json!({
            "session":{"id":"R","title":"修复","updatedAt":"now"},
            "subagent":{"parentSessionId":"parent","taskId":"T","changedFiles":["main.rs"]},
            "events":[{"id":"E","responseId":"A","invocationId":"inner","author":"tuka_coding_subagent",
                "parts":[{"type":"text","text":"完成"}]}]
        })).unwrap();
        let meta = detail.subagent.unwrap();
        assert_eq!(meta.task_id.as_deref(), Some("T"));
        assert_eq!(meta.changed_files.unwrap(), ["main.rs"]);
        let mut vm = SessionViewModel::new("R");
        vm.apply_events(&detail.events);
        state.hydrate(vm);
        state.apply_payload(&delta("R", "迟到", false));
        assert!(state.terminal);
        assert_eq!(state.vm.turns.len(), 1);
        assert_eq!(state.vm.turns[0].raw_text(), "完成");
    }
}
