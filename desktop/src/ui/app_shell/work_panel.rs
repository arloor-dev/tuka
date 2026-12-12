use super::*;
use crate::markdown::incremental::IncrementalMarkdownDoc;
use crate::ui::markdown_view::render_markdown_doc;

#[derive(Default)]
pub(super) struct WorkPanel {
    open: bool,
    selected: Option<(String, IncrementalMarkdownDoc)>,
}

impl TukaApp {
    pub(super) fn work_panel(&mut self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        // Reverse chronological order. Keep document revisions, but never
        // render intermediate snapshots of the same checklist.
        if !self.work.open
            && !self.current_vm.turns.iter().any(|t| {
                t.tool_calls
                    .iter()
                    .any(|c| matches!(c.name.as_str(), "write_artifact" | "update_todos"))
            })
        {
            return None;
        }
        let mut seen = HashSet::new();
        let mut cards = v_flex()
            .id("work-cards")
            .max_h(px(300.))
            .overflow_y_scroll()
            .gap_2();
        let mut title = None;
        let mut reviewed = false;
        for turn in self.current_vm.turns.iter().rev() {
            if turn.is_user()
                && matches!(
                    turn.user_text.split_whitespace().next(),
                    Some("/plan" | "/keep" | "/approve")
                )
            {
                reviewed = true;
            }
            for tc in turn.tool_calls.iter().rev() {
                if !matches!(tc.name.as_str(), "write_artifact" | "update_todos") {
                    continue;
                }
                let (Some(args), Some(result)) = (&tc.args, &tc.result) else {
                    continue;
                };
                let Some(id) = result["work_id"].as_str() else {
                    continue;
                };
                let rev = result["revision"].as_u64().unwrap_or_default();
                let kind = args["type"].as_str().unwrap_or("todos");
                let latest = seen.insert((id, kind));
                let key = format!("{id}:{kind}:{rev}");
                let mut card = v_flex().gap_1().w_full().min_w_0();
                if tc.name == "update_todos" {
                    if !latest {
                        continue;
                    }
                    let Some(items) = args["todos"].as_array() else {
                        continue;
                    };
                    let done = items.iter().filter(|i| i["status"] == "completed").count();
                    let active = items
                        .iter()
                        .find(|i| i["status"] == "in_progress")
                        .and_then(|i| i["content"].as_str())
                        .unwrap_or("");
                    let label = format!("任务清单 {done}/{}  {}", items.len(), active);
                    title.get_or_insert_with(|| label.clone());
                    if !self.work.open {
                        break;
                    }
                    card = card.child(label);
                    for item in items {
                        let mark = match item["status"].as_str() {
                            Some("completed") => "✓",
                            Some("in_progress") => "◉",
                            Some("blocked") => "阻塞",
                            Some("cancelled") => "取消",
                            _ => "○",
                        };
                        let reason = item["reason"].as_str().unwrap_or("");
                        card = card.child(format!(
                            "{mark}  {}  {reason}",
                            item["content"].as_str().unwrap_or("")
                        ));
                    }
                } else {
                    let name = if kind == "walkthrough" {
                        "完工说明"
                    } else {
                        "实施方案"
                    };
                    let label = format!("{name} · {} v{rev}", args["title"].as_str().unwrap_or(""));
                    title.get_or_insert_with(|| label.clone());
                    if !self.work.open {
                        break;
                    }
                    let inv = tc.invocation_id.clone();
                    let call = tc.call_id.clone();
                    let select = key.clone();
                    card = card.child(
                        Button::new(named_id(key.clone()))
                            .small()
                            .label(label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.work.selected = if this
                                    .work
                                    .selected
                                    .as_ref()
                                    .is_some_and(|(k, _)| k == &select)
                                {
                                    None
                                } else {
                                    this.current_vm
                                        .turns
                                        .iter()
                                        .flat_map(|t| &t.tool_calls)
                                        .find(|t| t.invocation_id == inv && t.call_id == call)
                                        .and_then(|t| t.args.as_ref()?["content"].as_str())
                                        .map(|text| {
                                            (
                                                select.clone(),
                                                IncrementalMarkdownDoc::from_complete(text),
                                            )
                                        })
                                };
                                cx.notify();
                            })),
                    );
                    if let Some((_, doc)) = self.work.selected.as_ref().filter(|(k, _)| k == &key) {
                        card = card.child(render_markdown_doc(
                            &key,
                            doc,
                            &self.settings.workspace_dir,
                            &self.api,
                            None,
                            cx,
                        ));
                        if let Some(cmd) = result["approval"]
                            .as_str()
                            .filter(|s| s.starts_with("/approve ") && latest && !reviewed)
                        {
                            let mut row = h_flex().gap_2();
                            let keep = cmd.replacen("/approve ", "/keep ", 1);
                            for (text, command) in [("批准并执行", cmd), ("仅保留", keep.as_str())]
                            {
                                let command = command.to_string();
                                row = row.child(
                                    Button::new(named_id(format!("{key}:{text}")))
                                        .small()
                                        .label(text)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            if this.current_vm.running
                                                || !this.composer_input.read(cx).value().is_empty()
                                                || !this.pending_attachments.is_empty()
                                                || this.uploading_attachments > 0
                                            {
                                                this.set_banner(
                                                    "请等待当前任务完成并清空草稿后再审阅",
                                                    false,
                                                    cx,
                                                );
                                                return;
                                            }
                                            this.composer_input.update(cx, |s, cx| {
                                                s.set_value(command.clone(), window, cx)
                                            });
                                            this.send_current_message(window, cx);
                                        })),
                                );
                            }
                            card = card.child(row).child("或直接回复修改意见");
                        }
                    }
                }
                cards = cards.child(card);
            }
            if !self.work.open && title.is_some() {
                break;
            }
        }
        let title = title?;
        let mut panel = v_flex().w_full().gap_1().text_sm();
        panel = panel.child(
            div()
                .id("work-toggle")
                .cursor_pointer()
                .truncate()
                .text_color(cx.theme().primary)
                .child(format!("工作产物  ·  {title}  ▾"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.work.open = !this.work.open;
                    if !this.work.open {
                        this.work.selected = None;
                    }
                    cx.notify();
                })),
        );
        if self.work.open {
            panel = panel.child(cards);
        }
        Some(panel.into_any_element())
    }
}
