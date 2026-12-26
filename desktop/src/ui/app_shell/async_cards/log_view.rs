use super::*;
use crate::ui::selectable_text::with_row_order;
use gpui_base::Selectable;

fn filter_button(
    cards: &Entity<Cards>,
    id: &'static str,
    filter: Option<bool>,
    label: String,
    cx: &App,
) -> impl IntoElement {
    let selected = cards.read(cx).output.filter == filter;
    let entity = cards.clone();
    Button::new(id)
        .ghost()
        .xsmall()
        .selected(selected)
        .label(label)
        .on_click(move |_, _, cx| {
            entity.update(cx, |c, cx| {
                if c.output.filter != filter {
                    c.output.filter = filter;
                    c.fetch(false, cx);
                    cx.notify();
                }
            });
        })
}

pub(super) fn filters(
    cards: &Entity<Cards>,
    sizes: [u64; 2],
    active: bool,
    cx: &App,
) -> impl IntoElement {
    let mut bar = h_flex()
        .w_full()
        .flex_shrink_0()
        .flex_wrap()
        .items_center()
        .gap_1()
        .px_3()
        .py_1()
        .border_b_1()
        .border_color(cx.theme().border.opacity(0.65))
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(filter_button(cards, "log-filter-all", None, "全部".into(), cx));
    for (i, (id, name)) in [
        ("log-filter-stdout", "标准输出"),
        ("log-filter-stderr", "标准错误"),
    ]
    .into_iter()
    .enumerate()
    {
        let size = sizes[i].max(cards.read(cx).output.streams[i].borrow().total_bytes);
        bar = bar.child(filter_button(
            cards,
            id,
            Some(i == 1),
            format!("{name} · {}", format_stream_bytes(size)),
            cx,
        ));
    }
    bar.child(div().ml_auto().child(if active {
        "实时输出中"
    } else {
        "执行已结束"
    }))
}

pub(super) fn viewport(
    stream: &Stream,
    stderr: bool,
    active: bool,
    fill_height: bool,
    cx: &Context<TukaApp>,
) -> impl IntoElement {
    let model = stream.borrow();
    let state = model.list_state.clone();
    let selection = model.selection.clone();
    let weak = Rc::downgrade(stream);
    let owner = cx.weak_entity();
    let key = log_theme(cx);
    let width = state.viewport_bounds().size.width;
    let rows = weak.clone();
    let copy_rows = weak.clone();
    let copy: Rc<dyn Fn(std::ops::Range<usize>, &App) -> String> = Rc::new(move |range, _| {
        copy_rows
            .upgrade()
            .map(|s| s.borrow().selection_text(range))
            .unwrap_or_default()
    });
    let block_prefix = if stderr {
        "log-block-stderr"
    } else {
        "log-block-stdout"
    };
    let list = gpui::list(state.clone(), move |i, _, _| {
        let Some(s) = rows.upgrade() else {
            return div().into_any_element();
        };
        let m = s.borrow();
        let last = m.blocks.len().saturating_sub(1);
        let Some(b) = m.blocks.get(i) else {
            return div().into_any_element();
        };
        with_row_order(i, &m.selection, || {
            div()
                .w_full()
                .px_3()
                .when(i == 0, |el| el.pt_2())
                .when(i == last, |el| el.pb_2())
                .min_h(px(19.))
                .child({
                    let text = selectable_text((block_prefix, b.id), b.text.clone());
                    if b.highlights.is_empty() {
                        text
                    } else {
                        text.with_highlights(b.highlights.iter().cloned())
                    }
                })
                .into_any_element()
        })
    })
    .size_full();

    let scroll = state.clone();
    let footer = gpui::canvas(
        move |_, window, cx| {
            selection.finish(&state, window, cx, &copy);
            if width != state.viewport_bounds().size.width {
                state.clone().with_uniform_item_height(px(608.));
            }
            let Some(s) = weak.upgrade() else {
                return;
            };
            let following = active && state.is_following_tail();
            let mut m = s.borrow_mut();
            if m.auto_follow != following {
                m.auto_follow = following;
                if following {
                    m.has_unseen_output = false;
                }
                cx.notify(owner.entity_id());
            }
            if m.theme_key != key {
                let weak = weak.clone();
                let owner = owner.clone();
                cx.defer(move |cx| {
                    if let Some(s) = weak.upgrade() {
                        s.borrow_mut().recolor(key);
                        cx.notify(owner.entity_id());
                    }
                });
            }
        },
        |_, _, _, _| {},
    )
    .absolute();
    let mut area = div()
        .id(if stderr {
            "log-viewport-stderr"
        } else {
            "log-viewport-stdout"
        })
        .relative()
        .w_full()
        .min_h_0()
        .overflow_hidden()
        .font_family(cx.theme().mono_font_family.clone())
        .text_xs()
        .line_height(px(19.))
        .text_color(cx.theme().foreground)
        // Only non-shell summaries are nested inside a scrolling details page.
        .child(if fill_height {
            list.into_any_element()
        } else {
            gpui_base::ScrollBounce::new("log-scroll", &scroll, list)
                .enabled(false)
                .into_any_element()
        })
        .child(footer)
        .vertical_scrollbar(&scroll);
    if fill_height {
        area = area.flex_1();
    } else {
        area = area.h(px(model.lines.clamp(1, 20) as f32 * 19. + 16.));
    }
    if active && !model.auto_follow && !model.browsing {
        let weak = Rc::downgrade(stream);
        area = area.child(
            div()
                .absolute()
                .bottom_2()
                .right_3()
                .rounded_full()
                .bg(cx.theme().secondary)
                .child(
                    Button::new(if stderr {
                        "log-follow-stderr"
                    } else {
                        "log-follow-stdout"
                    })
                        .xsmall()
                        .ghost()
                        .label(if model.has_unseen_output {
                            "回到底部 · 有新输出"
                        } else {
                            "回到底部"
                        })
                        .on_click(cx.listener(move |_, _, _, cx| {
                            if let Some(s) = weak.upgrade() {
                                s.borrow_mut().follow();
                                cx.notify();
                            }
                        })),
                ),
        );
    }
    area.contain_text_selection(if stderr {
        "log-selection-stderr"
    } else {
        "log-selection-stdout"
    })
}

fn notice(m: &LogStreamModel, inline: bool) -> Option<String> {
    let before = format_stream_bytes(m.loaded_from);
    let size = format_stream_bytes(m.window_bytes as u64);
    if inline && m.loaded_from > 0 {
        return Some(format!("已省略前面 {before}（当前显示末尾 {size}）"));
    }
    if m.loaded_from > m.available_from {
        let view = if m.browsing { "历史片段" } else { "末尾" };
        return Some(format!("已省略前面 {before}（当前显示{view} {size}）"));
    }
    if m.logs_expired {
        return Some(format!(
            "磁盘日志已按容量策略清理，当前显示内存保留的末尾 {size}"
        ));
    }
    if m.browsing {
        return Some(format!("当前显示历史片段 {size}，后续内容可回到底部查看"));
    }
    if m.loaded_from > 0 {
        return Some(format!(
            "日志超出单流落盘上限或升级前已滚动，更早内容（前 {before}）未保留"
        ));
    }
    m.log_truncated
        .then(|| "磁盘日志不完整，仅显示可用部分".into())
}

fn action(
    cards: &Entity<Cards>,
    id: &'static str,
    label: &'static str,
    run: impl Fn(&mut Cards, &mut Context<Cards>) + 'static,
) -> impl IntoElement {
    let entity = cards.clone();
    Button::new(id)
        .ghost()
        .xsmall()
        .label(label)
        .on_click(move |_, _, cx| entity.update(cx, |c, cx| run(c, cx)))
}

pub(super) fn card(
    stream: &Stream,
    cards: Option<&Entity<Cards>>,
    stderr: bool,
    single_stream: bool,
    active: bool,
    copied: bool,
    cx: &Context<TukaApp>,
) -> impl IntoElement {
    let m = stream.borrow();
    let t = cx.theme();
    let title = if stderr {
        "标准错误"
    } else {
        "标准输出"
    };
    let color = if stderr && m.total_bytes > 0 {
        t.warning
    } else {
        t.muted_foreground
    };
    let large = cards.is_some() && m.total_bytes > CLIPBOARD_FULL_COPY_LIMIT && m.partial();
    let mut header = h_flex()
        .w_full()
        .flex_shrink_0()
        .flex_wrap()
        .items_center()
        .px_3()
        .py_1p5()
        .gap_1p5()
        .border_b_1()
        .border_color(t.border.opacity(0.6))
        .bg(t.secondary.opacity(0.45))
        .text_xs()
        .text_color(color)
        .child(
            Icon::new(if stderr {
                IconName::CircleAlert
            } else {
                IconName::Terminal
            })
            .xsmall(),
        )
        .child(title)
        .child(format_stream_bytes(m.total_bytes))
        .child(div().flex_1());
    if let Some(cards) = cards {
        if !single_stream && (!m.blocks.is_empty() || m.partial()) {
            header = header.child(filter_button(
                cards,
                if stderr {
                    "log-expand-stderr"
                } else {
                    "log-expand-stdout"
                },
                Some(stderr),
                "展开单流".into(),
                cx,
            ));
        }
        if m.exporting {
            header = header.child(Spinner::new().xsmall()).child("导出中…");
        } else if m.total_bytes > INITIAL_PAGE_BYTES as u64 || m.gap || m.log_truncated {
            header = header.child(action(
                cards,
                if stderr {
                    "log-export-stderr"
                } else {
                    "log-export-stdout"
                },
                "导出日志",
                move |c, cx| c.transfer(stderr, true, cx),
            ));
        }
        if m.copying {
            header = header.child(Spinner::new().xsmall()).child("复制中…");
        } else if m.loaded && m.total_bytes > 0 {
            let label = if large {
                "复制当前已加载"
            } else if m.partial() {
                "复制完整日志"
            } else {
                "复制"
            };
            header = header.child(action(
                cards,
                if stderr {
                    "log-copy-stderr"
                } else {
                    "log-copy-stdout"
                },
                label,
                move |c, cx| c.transfer(stderr, false, cx),
            ));
        }
    } else if !m.blocks.is_empty() {
        let weak = Rc::downgrade(stream);
        let slot = if stderr {
            CopySlot::Stderr
        } else {
            CopySlot::Stdout
        };
        header = header.child(
            Button::new(if stderr {
                "log-copy-inline-stderr"
            } else {
                "log-copy-inline-stdout"
            })
                .ghost()
                .xsmall()
                .label(if copied { "已复制" } else { "复制" })
                .on_click(cx.listener(move |app, _, _, cx| {
                    if let Some(s) = weak.upgrade() {
                        app.copy_shell_inspector_text(slot, s.borrow().plain(0..usize::MAX), cx);
                    }
                })),
        );
    }
    if let Some((msg, _)) = &m.feedback {
        header = header.child(msg.clone());
    }
    // Reserve room for both headers, then share the remaining height by
    // output length. Two long streams get equal space, even for huge logs.
    let mut card = v_flex()
        .id(if stderr { "stderr" } else { "stdout" })
        .w_full()
        .flex_basis(gpui::rems(5.))
        .flex_grow(m.lines.clamp(1, 20) as f32)
        .min_h_0()
        .rounded_lg()
        .overflow_hidden()
        .border_1()
        .border_color(subtle_card_border(t.mode.is_dark()))
        .bg(t.sidebar)
        .child(header);
    let mut info = h_flex()
        .w_full()
        .flex_shrink_0()
        .flex_wrap()
        .gap_1()
        .px_3()
        .py_1()
        .text_xs()
        .text_color(t.muted_foreground)
        .bg(t.secondary.opacity(0.25));
    let notice = notice(&m, cards.is_none());
    if notice.is_some() || m.gap || m.browsing || large {
        info = info.children(notice);
        if m.gap {
            info = info.child("部分区间未保留，仅显示可用内容");
        }
        if large {
            info = info.child("超过 8 MB 剪贴板建议上限，建议导出日志");
        }
        if let Some(cards) = cards {
            if m.loading_earlier || m.loading_all {
                info = info.child(Spinner::new().xsmall()).child("加载中…");
            } else if m.loaded_from > m.available_from {
                info = info.child(action(
                    cards,
                    if stderr {
                        "log-earlier-stderr"
                    } else {
                        "log-earlier-stdout"
                    },
                    "加载更早 256 KB",
                    move |c, cx| c.earlier(stderr, false, cx),
                ));
                if m.loaded_from - m.available_from <= LOAD_ALL_RENDER_LIMIT {
                    info = info.child(action(
                        cards,
                        if stderr {
                            "log-all-stderr"
                        } else {
                            "log-all-stdout"
                        },
                        "加载全部",
                        move |c, cx| c.earlier(stderr, true, cx),
                    ));
                }
            }
            if m.browsing && !m.loading_all && !m.loading_earlier && !m.copying && !m.exporting {
                info = info.child(action(
                    cards,
                    if stderr {
                        "log-tail-stderr"
                    } else {
                        "log-tail-stdout"
                    },
                    "回到底部",
                    move |c, cx| {
                        c.output.streams[stderr as usize] = Stream::default();
                        c.fetch(false, cx);
                        cx.notify();
                    },
                ));
            }
        }
        card = card.child(info);
    }
    if m.blocks.is_empty() {
        card.child(div().p_3().text_xs().text_color(t.muted_foreground).child(
            if !m.loaded && cards.is_some_and(|c| c.read(cx).output.error.is_some()) {
                "输出不可用"
            } else if !m.loaded {
                "正在读取…"
            } else if active {
                "等待输出…"
            } else {
                "暂无输出"
            },
        ))
    } else {
        card.child(viewport(stream, stderr, active, true, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retention_notices_are_separate_from_the_body() {
        let mut m = LogStreamModel::default();
        m.replace("clean\n", Default::default());
        assert!(notice(&m, false).is_none());
        m.loaded_from = 2048;
        assert!(notice(&m, false).unwrap().contains("已省略前面 2.0 KB"));
        m.available_from = m.loaded_from;
        m.log_truncated = true;
        assert!(!m.partial());
        assert!(notice(&m, false).unwrap().contains("未保留"));
        m.logs_expired = true;
        assert!(notice(&m, false).unwrap().contains("按容量策略清理"));
        assert!(notice(&m, true).unwrap().contains("已省略前面"));
        assert_eq!(m.plain(0..usize::MAX), "clean\n");
    }
}
