use crate::ui::spinner::Spinner;
use crate::api::types::{PendingQuestion, QuestionAnswer, QuestionItem};
use crate::ui::a11y::{a11y_heading, is_activation_key, named_id};
use gpui::{
    AnyElement, App, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Role,
    StatefulInteractiveElement as _, Styled, Subscription, div, px,
};
use gpui_base::{A11yDisabledExt as _, TestSupportExt as _};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{
    ActiveTheme, Disableable as _, Icon, Sizable as _, StyledExt, h_flex, v_flex,
};
use gpui_kit_assets::IconName;
use std::collections::HashMap;

/// Interactive client-side draft state for one active `PendingQuestion`.
pub struct QuestionDraft {
    pub focus_next: bool,
    pub active_index: usize,
    pub selections: HashMap<String, Vec<String>>,
    pub custom_inputs: HashMap<String, Entity<InputState>>,
    pub _subscriptions: Vec<Subscription>,
    pub submitting: bool,
    pub option_focus: Vec<gpui::FocusHandle>,
}

impl QuestionDraft {
    pub fn toggle_option(&mut self, question: &QuestionItem, label: &str) {
        let entry = self.selections.entry(question.id.clone()).or_default();
        if question.multi_select {
            if let Some(pos) = entry.iter().position(|v| v == label) {
                entry.remove(pos);
            } else {
                entry.push(label.to_string());
            }
        } else if entry.len() == 1 && entry[0] == label {
            entry.clear();
        } else {
            entry.clear();
            entry.push(label.to_string());
        }
    }

    pub fn custom_text(&self, question_id: &str, cx: &App) -> String {
        self.custom_inputs
            .get(question_id)
            .map(|input| input.read(cx).value().trim().to_string())
            .unwrap_or_default()
    }

    pub fn is_question_answered(&self, question_id: &str, cx: &App) -> bool {
        let has_selected = self
            .selections
            .get(question_id)
            .map(|v| !v.is_empty())
            .unwrap_or(false);
        has_selected || !self.custom_text(question_id, cx).is_empty()
    }

    pub fn answered_count(&self, pending: &PendingQuestion, cx: &App) -> usize {
        pending
            .questions
            .iter()
            .filter(|q| self.is_question_answered(&q.id, cx))
            .count()
    }

    pub fn can_submit(&self, pending: &PendingQuestion, cx: &App) -> bool {
        !self.submitting
            && !pending.questions.is_empty()
            && self.answered_count(pending, cx) == pending.questions.len()
    }

    pub fn build_answers(&self, pending: &PendingQuestion, cx: &App) -> Vec<QuestionAnswer> {
        pending
            .questions
            .iter()
            .filter_map(|q| {
                let selected = self.selections.get(&q.id).cloned().unwrap_or_default();
                let custom_text = self.custom_text(&q.id, cx);
                if selected.is_empty() && custom_text.is_empty() {
                    None
                } else {
                    Some(QuestionAnswer {
                        question_id: q.id.clone(),
                        selected,
                        custom_text,
                    })
                }
            })
            .collect()
    }
}

pub struct QuestionPanelCallbacks {
    pub on_select_tab: crate::ui::AppCallback<usize>,
    pub on_toggle_option: crate::ui::AppCallback2<String, String>,
    pub on_submit: crate::ui::AppAction,
    pub on_dismiss: crate::ui::AppAction,
}

pub fn render_question_panel(
    pending: &PendingQuestion,
    draft: &QuestionDraft,
    is_dark: bool,
    callbacks: &QuestionPanelCallbacks,
    focus: &gpui::FocusHandle,
    side_chat: bool,
    on_enter: impl Fn(bool, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let prefix = if side_chat {
        format!("tuka.side-chat.{}", pending.session_id)
    } else {
        "tuka.chat".to_owned()
    };
    let theme = cx.theme();
    let ring = theme.ring;
    let total = pending.questions.len();
    if total == 0 {
        return div().into_any_element();
    }
    let active_idx = draft.active_index.min(total - 1);
    let current = &pending.questions[active_idx];
    let answered_count = draft.answered_count(pending, cx);
    let can_submit = draft.can_submit(pending, cx);
    let unanswered_count = total.saturating_sub(answered_count);

    let options = current
        .options
        .iter()
        .map(|option| option.label.clone())
        .collect::<Vec<_>>();
    let input_focus = draft
        .custom_inputs
        .get(&current.id)
        .map(|input| gpui::Focusable::focus_handle(input, cx));
    let question_id = current.id.clone();
    let toggle = callbacks.on_toggle_option.clone();
    let submitting = draft.submitting;
    let handles = draft.option_focus[..options.len()].to_vec();
    let mut card = v_flex()
        .id(named_id(format!("hitl-panel:{}", pending.request_id)))
        .accessibility_id(format!("{prefix}.question-panel"))
        .role(Role::Region)
        .aria_label("Agent 向你提问")
        .track_focus(focus)
        .on_key_down(move |event: &gpui::KeyDownEvent, window, cx| {
            let key = &event.keystroke;
            let in_input = input_focus
                .as_ref()
                .is_some_and(|focus| focus.is_focused(window));
            if submitting || in_input {
                return;
            }
            if !key.modifiers.modified()
                && !handles.is_empty()
                && matches!(key.key.as_str(), "up" | "down" | "left" | "right")
            {
                cx.stop_propagation();
                let previous = matches!(key.key.as_str(), "up" | "left");
                let n = handles.len();
                let index = handles.iter().position(|h| h.is_focused(window));
                let next = if previous {
                    (index.unwrap_or(0) + n - 1) % n
                } else {
                    index.map_or(0, |i| (i + 1) % n)
                };
                handles[next].focus(window, cx);
            } else if event.is_held {
                return;
            } else if key.key == "enter" && !key.modifiers.shift && !key.modifiers.alt {
                cx.stop_propagation();
                on_enter(key.modifiers.control || key.modifiers.platform, cx);
            } else if !key.modifiers.modified()
                && let Ok(index @ 1..=9) = key.key.parse::<usize>()
                && let Some(label) = options.get(index - 1)
            {
                cx.stop_propagation();
                toggle(question_id.clone(), label.clone(), cx);
            }
        })
        .w_full()
        .rounded(px(16.))
        .bg(theme.popover)
        .border_1()
        .border_color(theme.primary.opacity(if is_dark { 0.36 } else { 0.28 }))
        .shadow_sm()
        .px_4()
        .py_3p5()
        .gap_3();

    // Header row
    let mut header =
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(24.))
                            .rounded_md()
                            .bg(theme.primary.opacity(0.12))
                            .child(
                                Icon::new(IconName::MessageSquare)
                                    .xsmall()
                                    .text_color(theme.primary),
                            ),
                    )
                    .child(
                        a11y_heading("hitl-panel-title", 2, "Agent 向你提问")
                            .text_sm()
                            .font_semibold()
                            .text_color(theme.foreground),
                    )
                    .child(div().text_xs().text_color(theme.muted_foreground).child(
                        if side_chat {
                            "侧边会话"
                        } else {
                            "回答后将继续当前任务"
                        },
                    )),
            );

    if total > 1 {
        header = header.child(
            div()
                .flex_shrink_0()
                .px_2()
                .py_0p5()
                .rounded_full()
                .bg(theme.secondary)
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(format!("已答 {answered_count} / {total}")),
        );
    }
    card = card.child(header);

    // Multi-question tab strip
    if total > 1 {
        let mut tabs = h_flex().w_full().flex_wrap().gap_1p5();
        for (idx, q) in pending.questions.iter().enumerate() {
            let is_active = idx == active_idx;
            let is_done = draft.is_question_answered(&q.id, cx);
            let tab_title = if !q.header.trim().is_empty() {
                format!("{}. {}", idx + 1, q.header.trim())
            } else {
                format!("问题 {}", idx + 1)
            };
            let on_tab_click = callbacks.on_select_tab.clone();
            let on_tab_key = callbacks.on_select_tab.clone();
            let mut tab_el = h_flex()
                .id(named_id(format!("hitl-tab:{}:{idx}", pending.request_id)))
                .test_support()
                .role(Role::Tab)
                .aria_selected(is_active)
                .aria_label(tab_title.clone())
                .focusable()
                .tab_stop(!draft.submitting)
                .items_center()
                .gap_1()
                .px_2p5()
                .py_1()
                .rounded_lg()
                .border_1()
                .border_color(if is_active {
                    theme.primary.opacity(0.55)
                } else {
                    theme.border
                })
                .bg(if is_active {
                    theme.primary.opacity(0.10)
                } else {
                    theme.secondary.opacity(0.55)
                })
                .text_xs()
                .font_weight(if is_active {
                    gpui::FontWeight::MEDIUM
                } else {
                    gpui::FontWeight::NORMAL
                })
                .text_color(if is_active {
                    theme.foreground
                } else {
                    theme.muted_foreground
                })
                .cursor_pointer()
                .focus_visible(move |s| s.border_color(ring))
                .hover(|s| s.bg(theme.secondary))
                .on_click(move |_, _, cx| {
                    if !submitting {
                        on_tab_click(idx, cx);
                    }
                })
                .capture_key_down(move |ev, window, cx| {
                    if !submitting && is_activation_key(ev) {
                        window.prevent_default();
                        if ev.is_held {
                            cx.stop_propagation();
                            return;
                        }
                        cx.stop_propagation();
                        on_tab_key(idx, cx);
                    }
                })
                .child(tab_title);
            if is_done {
                tab_el = tab_el.child(
                    Icon::new(IconName::CircleCheck)
                        .xsmall()
                        .text_color(theme.success),
                );
            }
            tabs = tabs.child(tab_el.a11y_disabled(submitting));
        }
        card = card.child(tabs);
    }

    // Active question prompt
    let mut question_header = h_flex().w_full().items_center().gap_1p5().flex_wrap();
    if !current.header.trim().is_empty() {
        question_header = question_header.child(
            div()
                .px_1p5()
                .py_px()
                .rounded_sm()
                .bg(theme.secondary)
                .text_xs()
                .font_medium()
                .text_color(theme.muted_foreground)
                .child(current.header.clone()),
        );
    }
    if current.multi_select {
        question_header = question_header.child(
            div()
                .px_1p5()
                .py_px()
                .rounded_sm()
                .bg(theme.info.opacity(0.14))
                .text_xs()
                .text_color(theme.info)
                .child("可多选"),
        );
    }

    let mut body = v_flex().w_full().gap_2();
    if !current.header.trim().is_empty() || current.multi_select {
        body = body.child(question_header);
    }
    body = body.child(
        div()
            .w_full()
            .text_sm()
            .font_medium()
            .text_color(theme.foreground)
            .child(current.question.clone()),
    );

    // Selectable options list
    if !current.options.is_empty() {
        let selected_list = draft
            .selections
            .get(&current.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mut options_col = v_flex().w_full().gap_1p5();
        for (opt_idx, opt) in current.options.iter().enumerate() {
            let is_selected = selected_list.iter().any(|v| v == &opt.label);
            let qid_click = current.id.clone();
            let label_click = opt.label.clone();
            let toggle_click = callbacks.on_toggle_option.clone();
            let qid_key = current.id.clone();
            let label_key = opt.label.clone();
            let toggle_key = callbacks.on_toggle_option.clone();

            let indicator = if current.multi_select {
                let mut box_el = div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(16.))
                    .flex_shrink_0()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(if is_selected {
                        theme.primary
                    } else {
                        theme.muted_foreground.opacity(0.45)
                    })
                    .bg(if is_selected {
                        theme.primary
                    } else {
                        theme.transparent
                    });
                if is_selected {
                    box_el = box_el.child(
                        Icon::new(IconName::Check)
                            .xsmall()
                            .text_color(theme.primary_foreground),
                    );
                }
                box_el.into_any_element()
            } else {
                let mut radio = div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(16.))
                    .flex_shrink_0()
                    .rounded_full()
                    .border_1()
                    .border_color(if is_selected {
                        theme.primary
                    } else {
                        theme.muted_foreground.opacity(0.45)
                    });
                if is_selected {
                    radio = radio.child(div().size(px(8.)).rounded_full().bg(theme.primary));
                }
                radio.into_any_element()
            };

            let mut label_col = v_flex().flex_1().min_w_0().gap_0p5().child(
                h_flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .font_family(theme.mono_font_family.clone())
                            .text_color(theme.muted_foreground)
                            .child(format!("{}.", opt_idx + 1)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .font_weight(if is_selected {
                                gpui::FontWeight::SEMIBOLD
                            } else {
                                gpui::FontWeight::MEDIUM
                            })
                            .text_color(theme.foreground)
                            .child(opt.label.clone()),
                    ),
            );
            if !opt.description.trim().is_empty() {
                label_col = label_col.child(
                    div()
                        .w_full()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(opt.description.clone()),
                );
            }

            options_col = options_col.child(
                h_flex()
                    .id(named_id(format!(
                        "hitl-opt:{}:{}:{opt_idx}",
                        pending.request_id, current.id
                    )))
                    .test_support()
                    .role(if current.multi_select {
                        Role::CheckBox
                    } else {
                        Role::RadioButton
                    })
                    .aria_label(opt.label.clone())
                    .aria_description(opt.description.clone())
                    .aria_toggled(if is_selected {
                        gpui::accesskit::Toggled::True
                    } else {
                        gpui::accesskit::Toggled::False
                    })
                    .track_focus(&draft.option_focus[opt_idx])
                    .tab_stop(!draft.submitting)
                    .w_full()
                    .items_start()
                    .gap_2p5()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(if is_selected {
                        theme.primary.opacity(0.65)
                    } else {
                        theme.border
                    })
                    .bg(if is_selected {
                        theme.primary.opacity(0.08)
                    } else {
                        theme.sidebar.opacity(0.55)
                    })
                    .cursor_pointer()
                    .focus_visible(move |s| s.border_color(ring))
                    .hover(|s| s.bg(theme.secondary.opacity(0.85)))
                    .on_click(move |_, _, cx| {
                        if !submitting {
                            toggle_click(qid_click.clone(), label_click.clone(), cx);
                        }
                    })
                    .capture_key_down(move |ev, window, cx| {
                        if !submitting && is_activation_key(ev) {
                            window.prevent_default();
                            if ev.is_held {
                                cx.stop_propagation();
                                return;
                            }
                            cx.stop_propagation();
                            toggle_key(qid_key.clone(), label_key.clone(), cx);
                        }
                    })
                    .child(div().pt_0p5().child(indicator))
                    .child(label_col)
                    .a11y_disabled(submitting),
            );
        }
        body = body.child(options_col);
    }

    // Custom reply / open-ended input box
    if let Some(input_entity) = draft.custom_inputs.get(&current.id) {
        let input_label = if current.options.is_empty() {
            "自由回复输入框"
        } else {
            "其他或补充说明输入框"
        };
        body = body.child(
            div().id("question-supplement").w_full().child(
                Input::new(input_entity)
                    .accessibility_id(format!("{prefix}.question.input.{}", current.id))
                    .aria_label(input_label)
                    .disabled(draft.submitting)
                    .small(),
            ),
        );
    }
    card = card.child(
        div()
            .id("question-scroll")
            .w_full()
            .min_h_0()
            .max_h(px(240.))
            .restrict_scroll_to_axis()
            .overflow_y_scrollbar()
            .child(body),
    );

    // Footer action bar
    let on_dismiss = callbacks.on_dismiss.clone();
    let on_submit = callbacks.on_submit.clone();
    let mut right_actions = h_flex().flex_wrap().items_center().gap_1p5();

    if total > 1 && unanswered_count > 0 && !draft.submitting {
        right_actions = right_actions.child(
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .pr_1()
                .child(format!("还有 {unanswered_count} 题未作答")),
        );
    }

    if total > 1 && active_idx > 0 {
        let on_prev = callbacks.on_select_tab.clone();
        right_actions = right_actions.child(
            Button::new("hitl-prev-btn")
                .ghost()
                .xsmall()
                .icon(Icon::new(IconName::ChevronLeft).xsmall())
                .label("上一题")
                .disabled(draft.submitting)
                .on_click(move |_, _, cx| on_prev(active_idx - 1, cx)),
        );
    }
    if total > 1 && active_idx + 1 < total {
        let on_next = callbacks.on_select_tab.clone();
        right_actions = right_actions.child(
            Button::new("hitl-next-btn")
                .secondary()
                .xsmall()
                .label("下一题")
                .icon(Icon::new(IconName::ChevronRight).xsmall())
                .disabled(draft.submitting)
                .on_click(move |_, _, cx| on_next(active_idx + 1, cx)),
        );
    }

    let submit_btn = if draft.submitting {
        h_flex()
            .items_center()
            .gap_1p5()
            .px_3()
            .py_1()
            .rounded_md()
            .bg(theme.primary.opacity(0.7))
            .text_xs()
            .text_color(theme.primary_foreground)
            .child(Spinner::new().xsmall().color(theme.primary_foreground))
            .child("提交中…")
            .into_any_element()
    } else {
        Button::new("hitl-submit-btn")
            .accessibility_id(format!("{prefix}.question.submit"))
            .accessibility_label("提交回复并继续任务")
            .primary()
            .xsmall()
            .label("提交回复")
            .icon(Icon::new(IconName::ArrowRight).xsmall())
            .disabled(!can_submit)
            .on_click(move |_, _, cx| on_submit(cx))
            .into_any_element()
    };
    right_actions = right_actions.child(submit_btn);

    card = card.child(
        h_flex()
            .w_full()
            .pt_1()
            .flex_wrap()
            .border_t_1()
            .border_color(theme.border.opacity(0.75))
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                Button::new("hitl-dismiss-btn")
                    .accessibility_id(format!("{prefix}.question.dismiss"))
                    .accessibility_label("跳过提问，让 Agent 自行决定")
                    .tooltip("暂不回答，让 Agent 自行决定")
                    .ghost()
                    .xsmall()
                    .label("跳过（自行决定）")
                    .disabled(draft.submitting)
                    .on_click(move |_, _, cx| on_dismiss(cx)),
            )
            .child(right_actions),
    );

    card.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::types::QuestionOption;

    #[test]
    fn toggle_option_single_and_multi_select() {
        let single_q = QuestionItem {
            id: "q1".into(),
            header: String::new(),
            question: "Pick one".into(),
            options: vec![
                QuestionOption {
                    label: "A".into(),
                    description: String::new(),
                },
                QuestionOption {
                    label: "B".into(),
                    description: String::new(),
                },
            ],
            multi_select: false,
            placeholder: String::new(),
        };
        let multi_q = QuestionItem {
            id: "q2".into(),
            multi_select: true,
            ..single_q.clone()
        };

        let mut draft = QuestionDraft {
            focus_next: false,
            active_index: 0,
            selections: HashMap::new(),
            custom_inputs: HashMap::new(),
            _subscriptions: Vec::new(),
            submitting: false,
            option_focus: vec![],
        };

        draft.toggle_option(&single_q, "A");
        assert_eq!(draft.selections.get("q1").unwrap(), &vec!["A".to_string()]);
        draft.toggle_option(&single_q, "B");
        assert_eq!(draft.selections.get("q1").unwrap(), &vec!["B".to_string()]);
        draft.toggle_option(&single_q, "B");
        assert!(draft.selections.get("q1").unwrap().is_empty());

        draft.toggle_option(&multi_q, "A");
        draft.toggle_option(&multi_q, "B");
        assert_eq!(
            draft.selections.get("q2").unwrap(),
            &vec!["A".to_string(), "B".to_string()]
        );
        draft.toggle_option(&multi_q, "A");
        assert_eq!(draft.selections.get("q2").unwrap(), &vec!["B".to_string()]);
    }

    #[test]
    fn deserializes_pending_question_in_session_and_run_events() {
        use crate::api::types::{RunEventsResponse, SessionDetailResponse};

        let raw_run = r#"{
            "events": [],
            "nextCursor": 3,
            "running": true,
            "pendingQuestion": {
                "requestId": "call-1",
                "sessionId": "sess-1",
                "questions": [{
                    "id": "q1",
                    "header": "Storage",
                    "question": "Pick one",
                    "multiSelect": true,
                    "options": [{"label": "SQLite", "description": "Local"}]
                }]
            }
        }"#;
        let run: RunEventsResponse = serde_json::from_str(raw_run).unwrap();
        let pq = run.pending_question.expect("pendingQuestion present");
        assert_eq!(pq.request_id, "call-1");
        assert_eq!(pq.questions.len(), 1);
        assert!(pq.questions[0].multi_select);
        assert_eq!(pq.questions[0].options[0].label, "SQLite");

        let raw_sess = r#"{
            "session": { "id": "sess-1", "title": "T", "updatedAt": "2026-01-01T00:00:00Z" },
            "events": [],
            "running": true,
            "pendingQuestion": {
                "requestId": "call-2",
                "sessionId": "sess-1",
                "questions": [{ "id": "q1", "question": "Confirm?" }]
            }
        }"#;
        let sess: SessionDetailResponse = serde_json::from_str(raw_sess).unwrap();
        assert_eq!(sess.pending_question.unwrap().request_id, "call-2");
    }
}
