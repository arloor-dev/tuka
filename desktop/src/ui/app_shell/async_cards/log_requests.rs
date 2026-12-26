use super::*;

impl Cards {
    pub(super) fn accepts(&self, id: &str, request_gen: u64) -> bool {
        self.api.generation() == self.generation
            && self.open == id
            && !id.is_empty()
            && self.output.request_gen == request_gen
    }

    fn feedback(&self, stderr: bool, message: String, cx: &mut Context<Self>) {
        let stream = &self.output.streams[stderr as usize];
        let now = Instant::now();
        stream.borrow_mut().feedback = Some((message, now));
        let weak = Rc::downgrade(stream);
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1600))
                .await;
            let _ = this.update(cx, |_, cx| {
                if let Some(stream) = weak.upgrade() {
                    let mut m = stream.borrow_mut();
                    if m.feedback.as_ref().is_some_and(|(_, t)| *t == now) {
                        m.feedback = None;
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn log_error(&mut self, error: anyhow::Error, cx: &mut Context<Self>) {
        if expired(&error) {
            self.output.clear();
            self.output.error = Some("输出已过期".into());
        } else {
            self.output.error = Some(format!("日志操作失败：{error}"));
        }
        cx.notify();
    }

    pub(super) fn earlier(&mut self, stderr: bool, all: bool, cx: &mut Context<Self>) {
        let id = self.open.clone();
        let generation = self.output.request_gen;
        if !self.accepts(&id, generation) {
            return;
        }
        let i = stderr as usize;
        let before = {
            let mut m = self.output.streams[i].borrow_mut();
            if m.loading_earlier
                || m.loading_all
                || m.loaded_from <= m.available_from
                || (all && m.loaded_from - m.available_from > LOAD_ALL_RENDER_LIMIT)
            {
                return;
            }
            m.loading_all = all;
            m.loading_earlier = !all;
            m.loaded_from
        };
        self.output.error = None;
        let sid = self.sid.clone();
        let api = self.api.clone();
        let task = id.clone();
        let job = self.rt.spawn(async move {
            api.async_output(
                &sid,
                &task,
                true,
                stderr,
                AsyncOutputQuery {
                    before: Some(before),
                    limit: Some(PREPEND_PAGE_BYTES),
                    align_line: true,
                    cursor: None,
                },
            )
            .await
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let page = job.await.map_err(anyhow::Error::from).and_then(|v| v);
            let _ = this.update(cx, |c, cx| {
                if !c.accepts(&id, generation) {
                    return;
                }
                let mut m = c.output.streams[i].borrow_mut();
                m.loading_earlier = false;
                m.loading_all = false;
                cx.notify();
                let page = match page {
                    Ok(p) => p,
                    Err(e) => {
                        drop(m);
                        c.log_error(e, cx);
                        return;
                    }
                };
                if page["task"]["taskId"] != id || page["task"]["sessionId"] != c.sid {
                    return;
                }
                if before != m.loaded_from {
                    drop(m);
                    c.earlier(stderr, all, cx);
                    return;
                }
                let active = c
                    .output
                    .task_view(&c.rows, &id)
                    .is_some_and(|r| r.finished_at.is_none());
                if !m.prepend(&page, active) {
                    drop(m);
                    c.log_error(anyhow::anyhow!("无法读取更早的日志"), cx);
                    return;
                }
                if all && m.loaded_from > m.available_from {
                    drop(m);
                    c.earlier(stderr, true, cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn transfer(&mut self, stderr: bool, export: bool, cx: &mut Context<Self>) {
        let id = self.open.clone();
        let generation = self.output.request_gen;
        if !self.accepts(&id, generation) {
            return;
        }
        let i = stderr as usize;
        let mut m = self.output.streams[i].borrow_mut();
        if export {
            if m.exporting {
                return;
            }
            m.exporting = true;
        } else {
            if m.copying {
                return;
            }
            if !m.partial() || m.total_bytes > CLIPBOARD_FULL_COPY_LIMIT {
                let partial = m.partial() || m.log_truncated || m.logs_expired || m.loaded_from > 0;
                cx.write_to_clipboard(ClipboardItem::new_string(m.plain(0..usize::MAX)));
                drop(m);
                self.feedback(
                    stderr,
                    if partial {
                        "已复制可用部分"
                    } else {
                        "已复制"
                    }
                    .into(),
                    cx,
                );
                return;
            }
            m.copying = true;
        }
        drop(m);
        self.output.error = None;
        let api = self.api.clone();
        let sid = self.sid.clone();
        let task = id.clone();
        let job = self.rt.spawn(async move {
            if export {
                let dest = tokio::task::spawn_blocking(move || {
                    rfd::FileDialog::new()
                        .set_title("导出日志")
                        .set_file_name(if stderr { "stderr.log" } else { "stdout.log" })
                        .save_file()
                })
                .await?;
                let Some(path) = dest else {
                    return Ok(None);
                };
                api.export_async_output(&sid, &task, stderr, &path)
                    .await
                    .map(Some)
            } else {
                api.async_output_raw(&sid, &task, stderr, true, Some(CLIPBOARD_FULL_COPY_LIMIT))
                    .await
                    .map(Some)
            }
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = job.await.map_err(anyhow::Error::from).and_then(|v| v);
            let _ = this.update(cx, |c, cx| {
                if !c.accepts(&id, generation) {
                    return;
                }
                if export {
                    c.output.streams[i].borrow_mut().exporting = false;
                } else {
                    c.output.streams[i].borrow_mut().copying = false;
                }
                cx.notify();
                let raw = match result {
                    Ok(Some(raw)) => raw,
                    Ok(None) => return,
                    Err(e) => {
                        c.log_error(e, cx);
                        return;
                    }
                };
                let partial = raw.log_truncated
                    || raw.logs_expired
                    || raw.from_bytes > 0
                    || (!export && raw.total_bytes > CLIPBOARD_FULL_COPY_LIMIT);
                let suffix = if partial { "可用部分" } else { "" };
                let msg = if export {
                    format!("已导出{suffix}")
                } else {
                    let size = format_stream_bytes(raw.text.len() as u64);
                    cx.write_to_clipboard(ClipboardItem::new_string(raw.text));
                    format!("已复制{suffix}（{size}）")
                };
                c.feedback(stderr, msg, cx);
            });
        })
        .detach();
    }
}
