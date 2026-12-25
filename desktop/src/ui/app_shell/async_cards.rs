use super::*;

// Each entity owns exactly one session on one target. Dropping it invalidates
// outstanding responses without cancelling the actual daemon task.
pub(super) struct Cards {
    api: ApiClient,
    rt: tokio::runtime::Handle,
    sid: String,
    epoch: u64,
    generation: u64,
    rows: Vec<AsyncTaskView>,
    list: gpui::ListState,
    owner: gpui::WeakEntity<TukaApp>,
    shots: Vec<String>,
    expanded: bool,
    open: String,
    stderr: bool,
    tail: String,
    cursor: Option<u64>,
    error: bool,
    pending: bool,
    dirty: bool,
    snapshot_due: bool,
}

impl TukaApp {
    pub(super) fn async_cards(&mut self, cx: &mut Context<Self>) -> Option<Entity<Cards>> {
        let sid = &self.current_vm.session_id;
        if sid.is_empty()
            || !self.window_visible
            || !self.api.online()
            || (self.preferences_path.is_none()
                && !(cfg!(feature = "timeline-bench")
                    && self.api.endpoint().base_url == "http://127.0.0.1:24687"
                    && std::env::var("TUKA_BENCH_VERIFY").as_deref() == Ok("async-client")))
        {
            self.task_cards = None;
            return None;
        }
        if let Some(entity) = &self.task_cards {
            let card = entity.read(cx);
            if card.sid == *sid
                && card.epoch == self.view_epoch
                && card.api.remote_id() == self.api.remote_id()
                && card.generation == self.api.generation()
            {
                return Some(entity.clone());
            }
        }
        let owner = cx.weak_entity();
        let entity = cx.new(|cx| {
            let mut cards = Cards {
                api: self.api.clone(),
                rt: self.rt.clone(),
                sid: sid.clone(),
                epoch: self.view_epoch,
                generation: self.api.generation(),
                rows: vec![],
                owner,
                list: gpui::ListState::new(0, gpui::ListAlignment::Top, px(28.))
                    .with_uniform_item_height(px(28.)),
                shots: Vec::new(),
                expanded: false,
                open: String::new(),
                stderr: false,
                tail: String::new(),
                cursor: None,
                error: false,
                pending: false,
                dirty: false,
                snapshot_due: false,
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
            if this.view_epoch != cards.epoch
                || this.api.generation() != cards.generation
                || this.api.remote_id() != cards.api.remote_id()
            {
                return;
            }
            let mut changed = false;
            for task in &cards.rows {
                changed |= this.current_vm.apply_background_status(task);
                if let Some(usage) = task
                    .usage
                    .as_ref()
                    .and_then(ReplyUsage::from_subagent_usage_json)
                {
                    let key = (
                        task.session_id.clone(),
                        task.invocation_id.clone(),
                        task.call_id.clone(),
                    );
                    if this.agent_usage.get(&key) != Some(&usage) {
                        this.agent_usage.insert(key, usage);
                        changed = true;
                    }
                }
            }
            if changed {
                cx.notify()
            }
        })
        .detach();
        self.task_cards = Some(entity.clone());
        Some(entity)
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
    if old.revision > next.revision || (old.finished_at.is_some() && next.finished_at.is_none()) {
        next = old.clone();
    }
    next.stdout_bytes = stdout;
    next.stderr_bytes = stderr;
    next
}

fn visible_row(rows: &[AsyncTaskView], expanded: bool, i: usize) -> Option<&AsyncTaskView> {
    if expanded {
        rows.get(i)
    } else {
        rows.iter().filter(|row| row.finished_at.is_none()).nth(i)
    }
}

fn valid_shot(path: &str, prefix: &str) -> bool {
    let Some((id, ext)) = path.strip_prefix(prefix).and_then(|s| s.rsplit_once('.')) else {
        return false;
    };
    id.len() == 36
        && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
        && matches!(ext, "png" | "jpg" | "jpeg" | "webp" | "gif")
}

impl Cards {
    pub(super) fn receive(&mut self, task: AsyncTaskView, cx: &mut Context<Self>) {
        if task.session_id != self.sid || self.generation != self.api.generation() {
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
                || row.screenshot_count != task.screenshot_count;
            *row = task;
            if redraw {
                cx.notify();
            }
        } else {
            self.rows.insert(0, task);
            self.rows.truncate(64);
            cx.notify();
        }
        if show {
            self.fetch(false, cx);
        }
    }
    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.fetch(true, cx);
    }
    fn fetch(&mut self, snapshot: bool, cx: &mut Context<Self>) {
        if !self.expanded
            && self
                .rows
                .iter()
                .any(|r| r.task_id == self.open && r.finished_at.is_some())
        {
            self.open.clear();
            self.tail.clear();
            self.shots.clear();
            self.cursor = None;
        }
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
            .rows
            .iter()
            .find(|r| r.task_id == open)
            .is_some_and(|r| r.tool == "shell");
        let stderr = self.stderr;
        let request_id = open.clone();
        let cursor = open_is_shell.then_some(self.cursor).flatten();
        let job = rt.spawn(async move {
            let rows = if snapshot {
                if !api.async_enabled().await {
                    return Ok::<_, anyhow::Error>((Some(Vec::new()), None));
                }
                Some(api.async_tasks(&sid).await?)
            } else {
                None
            };
            let tail = if request_id.is_empty() {
                None
            } else {
                Some(
                    api.async_output(&sid, &request_id, open_is_shell, stderr, cursor)
                        .await,
                )
            };
            Ok((rows, tail))
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                if this.api.generation() != this.generation {
                    return;
                }
                if let Ok(Ok((rows, tail))) = result {
                    if let (Some(mut rows), Some(known_ids)) = (rows, known_ids) {
                        rows.retain(|r| r.session_id == this.sid);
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
                            if !this.open.is_empty()
                                && !this.rows.iter().any(|r| {
                                    r.task_id == this.open
                                        && (this.expanded || r.finished_at.is_none())
                                })
                            {
                                this.open.clear();
                                this.shots.clear();
                                this.tail.clear();
                                this.cursor = None;
                            }
                            cx.notify()
                        }
                    }
                    if this.open == open
                        && this.cursor == cursor
                        && this.stderr == stderr
                        && let Some(result) = tail
                    {
                        let before = this.tail.clone();
                        let mut shots = Vec::new();
                        if let Ok(chunk) = result {
                            if chunk["task"]["taskId"].as_str() != Some(open.as_str())
                                || chunk["task"]["sessionId"].as_str() != Some(this.sid.as_str())
                            {
                                return;
                            }
                            let prefix = format!("/__tuka_async__/{}/{open}/", this.sid);
                            if let Some(paths) = chunk["result"]["screenshots"].as_array() {
                                shots = paths
                                    .iter()
                                    .filter_map(|v| v.as_str())
                                    .filter(|s| valid_shot(s, &prefix))
                                    .take(32)
                                    .map(str::to_owned)
                                    .collect();
                            }
                            let from = chunk["from"].as_u64();
                            if cursor.is_none() || from != cursor || chunk["gap"] == true {
                                this.tail = if from.unwrap_or(0) > 0 {
                                    "…\n".into()
                                } else {
                                    String::new()
                                };
                            }
                            if let Some(text) = chunk["text"]
                                .as_str()
                                .or_else(|| chunk["result"]["summary"].as_str())
                            {
                                this.tail.push_str(text);
                            }
                            if this.tail.len() > 8192 {
                                this.tail
                                    .drain(..this.tail.ceil_char_boundary(this.tail.len() - 8192));
                            }
                            this.cursor = chunk["next"].as_u64().filter(|p| {
                                p.saturating_add(4096) >= chunk["totalBytes"].as_u64().unwrap_or(0)
                            });
                        } else {
                            this.tail = "读取失败或输出已过期".into();
                            this.cursor = None;
                        }
                        if this.tail != before || shots != this.shots {
                            this.shots = shots;
                            cx.notify()
                        }
                    }
                }
                if std::mem::take(&mut this.dirty) {
                    this.fetch(false, cx)
                }
            });
        })
        .detach();
    }
    fn stop(&mut self, id: String, cx: &mut Context<Self>) {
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
}
impl Render for Cards {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut root = v_flex()
            .id("background-tasks")
            .w_full()
            .max_h(px(200.))
            .text_xs();
        if self.rows.is_empty() {
            return root;
        }
        let active = self.rows.iter().filter(|t| t.finished_at.is_none()).count();
        root = root.child(
            Button::new("task-list-toggle")
                .ghost()
                .xsmall()
                .label(format!(
                    "后台任务 · {active} 进行中 / {} 条 {}",
                    self.rows.len(),
                    if self.expanded { "▴" } else { "▾" }
                ))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.expanded = !this.expanded;
                    this.open.clear();
                    this.shots.clear();
                    this.tail.clear();
                    this.cursor = None;
                    cx.notify()
                })),
        );
        if self.error {
            root = root.child("停止失败，请重试")
        }
        // Only the fixed-height headers are virtual rows. The selected output
        // has its own scroll region, so new bytes never invalidate row heights.
        let count = if self.expanded {
            self.rows.len()
        } else {
            active
        };
        let previous = self.list.item_count();
        if previous != count {
            self.list.splice(
                previous.min(count)..previous,
                count.saturating_sub(previous),
            );
        }
        let entity = cx.weak_entity();
        if count > 0 {
            let height = 28. * count.min(if self.open.is_empty() { 5 } else { 2 }) as f32;
            root = root.child(
                gpui::list(self.list.clone(), move |i, _, cx| {
                    entity
                        .update(cx, |this, cx| this.render_header(i, cx))
                        .unwrap_or_else(|_| div().into_any_element())
                })
                .w_full()
                .h(px(height))
                .flex_shrink_0(),
            );
        }
        if let Some(row) = self
            .rows
            .iter()
            .find(|row| row.task_id == self.open && (self.expanded || row.finished_at.is_none()))
        {
            let mut bar = h_flex()
                .gap_2()
                .child(format!("{} · {}", row.tool, row.label()));
            if row.tool == "shell" {
                bar = bar.child(
                    Button::new("task-stream")
                        .ghost()
                        .xsmall()
                        .label(if self.stderr {
                            "查看 stdout"
                        } else {
                            "查看 stderr"
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.stderr = !this.stderr;
                            this.tail.clear();
                            this.cursor = None;
                            this.fetch(false, cx);
                            cx.notify();
                        })),
                );
            }
            if let Some(total) = row.usage.as_ref().and_then(|v| v["totalTokens"].as_u64()) {
                bar = bar.child(format!("{total} tokens"));
            }
            if !self.shots.is_empty() {
                bar = bar.child(
                    Button::new("task-shots")
                        .ghost()
                        .xsmall()
                        .label(format!("查看截图（{}）", self.shots.len()))
                        .on_click(cx.listener(|this, _, _, cx| {
                            if this.generation != this.api.generation() {
                                return;
                            }
                            let items = this
                                .shots
                                .iter()
                                .enumerate()
                                .map(|(i, path)| ImagePreviewItem {
                                    key: path.clone(),
                                    source: this.api.authenticated_workspace_file_url(path).into(),
                                    title: format!("后台任务截图 {}", i + 1),
                                    open_target: None,
                                })
                                .collect();
                            let _ = this.owner.update(cx, |app, cx| {
                                if app.current_vm.session_id == this.sid
                                    && app.view_epoch == this.epoch
                                    && app.api.remote_id() == this.api.remote_id()
                                {
                                    app.open_image_viewer(
                                        items,
                                        0,
                                        ImageGallerySource::Subagent,
                                        cx,
                                    );
                                }
                            });
                        })),
                );
            }
            root = root.child(bar).child(
                div()
                    .id("task-tail")
                    .max_h(px(68.))
                    .overflow_y_scroll()
                    .px_2()
                    .font_family(cx.theme().mono_font_family.clone())
                    .child(if self.tail.is_empty() {
                        "暂无输出".to_string()
                    } else {
                        self.tail.clone()
                    }),
            );
        }
        root
    }
}

impl Cards {
    fn render_header(&self, i: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let row = visible_row(&self.rows, self.expanded, i);
        let Some(row) = row else {
            return div().into_any_element();
        };
        let status = row.label();
        let hits = if row.matches.is_empty() {
            String::new()
        } else {
            format!(" · 命中 {}", row.matches.len())
        };
        let id = row.task_id.clone();
        let stop_id = id.clone();
        let mut line = h_flex().h(px(28.)).w_full().gap_2().child(
            Button::new(("task-detail", i))
                .ghost()
                .xsmall()
                .label(format!(
                    "{} · {} · {status}{hits} {}",
                    row.tool,
                    id.get(..6).unwrap_or(""),
                    row.action.chars().take(26).collect::<String>()
                ))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open = if this.open == id {
                        String::new()
                    } else {
                        id.clone()
                    };
                    this.tail.clear();
                    this.shots.clear();
                    this.cursor = None;
                    this.stderr = false;
                    this.fetch(false, cx);
                    cx.notify()
                })),
        );
        if row.finished_at.is_none() {
            line = line.child(
                Button::new(("task-stop", i))
                    .ghost()
                    .xsmall()
                    .label("停止")
                    .disabled(row.status == "cancelling")
                    .on_click(cx.listener(move |this, _, _, cx| this.stop(stop_id.clone(), cx))),
            )
        }
        line.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn async_cards_preserve_terminal_and_independent_cursors() {
        let running: AsyncTaskView = serde_json::from_value(serde_json::json!({
            "sessionId":"s", "taskId":"first", "invocationId":"inv", "callId":"call",
            "tool":"shell", "status":"running", "revision":2, "stdoutBytes":20,
            "matches":[{"rule":0,"stream":"stdout","offset":8}]
        }))
        .unwrap();
        let mut next = running.clone();
        next.stdout_bytes = 10;
        next.stderr_bytes = 12;
        let mut merged = merge_view(&running, next);
        assert_eq!((merged.stdout_bytes, merged.stderr_bytes), (20, 12));
        merged.finished_at = Some(3);
        merged.revision = 3;
        merged.status = "cancelled".into();
        assert_eq!(merge_view(&merged, running.clone()), merged);
        let mut other = running.clone();
        other.session_id = "other".into();
        assert_eq!(merge_view(&merged, other.clone()), other);
        let rows = [merged, running];
        assert_eq!(visible_row(&rows, false, 0), Some(&rows[1]));
        assert!(visible_row(&rows, false, 1).is_none());
        assert_eq!(visible_row(&rows, true, 0), Some(&rows[0]));
    }
    #[test]
    fn async_cards_bind_gallery_to_open_task() {
        let prefix = "/__tuka_async__/s/task/";
        let path = format!("{prefix}4b2c2d5a-64a7-449d-8948-90988d553ff1.png");
        assert!(valid_shot(&path, prefix));
        assert!(!valid_shot(&path, "/__tuka_async__/s/other/"));
        assert!(!valid_shot(&format!("{path}/../file.png"), prefix));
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
    pub(crate) fn replay_async_row(&self, cx: &App) -> Option<gpui::Bounds<gpui::Pixels>> {
        self.task_cards.as_ref()?.read(cx).list.bounds_for_item(0)
    }
    pub(crate) fn replay_async_tail(&self, cx: &App) -> bool {
        self.task_cards
            .as_ref()
            .is_some_and(|v| v.read(cx).tail.contains("READY-native"))
    }
}
