use super::*;
use crate::targets::DirectoryPage;

pub(super) enum Purpose {
    New,
    Edit,
    Append(Project),
    Workspace,
}

impl Purpose {
    fn is_single(&self) -> bool {
        matches!(self, Purpose::Workspace)
    }
}

pub(super) struct Picker {
    purpose: Purpose,
    path: Entity<InputState>,
    filter: Entity<InputState>,
    selected: Vec<String>,
    page: DirectoryPage,
    show_hidden: bool,
    seq: u64,
    loading: bool,
    error: String,
    _subs: Vec<Subscription>,
}

impl TukaApp {
    pub(super) fn pick_remote(&mut self, purpose: Purpose, cx: &mut Context<Self>) {
        let handle = self.window_handle;
        let entity = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, w, cx| {
                let _ = entity.update(cx, |a, cx| {
                    let path =
                        cx.new(|cx| InputState::new(w, cx).placeholder("目标机器上的绝对路径"));
                    let filter =
                        cx.new(|cx| InputState::new(w, cx).placeholder("过滤当前目录下的子目录…"));
                    let observe_filter = cx.subscribe(&filter, |_, _, _: &InputEvent, cx| {
                        cx.notify();
                    });
                    let observe_path =
                        cx.subscribe_in(&path, w, |a, state, event: &InputEvent, w, cx| {
                            if matches!(event, InputEvent::PressEnter { .. }) {
                                let target = state.read(cx).value().trim().to_owned();
                                a.browse(target, String::new(), w, cx);
                            }
                        });
                    a.picker = Some(Picker {
                        purpose,
                        path,
                        filter,
                        selected: vec![],
                        page: Default::default(),
                        show_hidden: false,
                        seq: 0,
                        loading: false,
                        error: String::new(),
                        _subs: vec![observe_filter, observe_path],
                    });
                    a.browse(String::new(), String::new(), w, cx);
                });
            });
        });
    }

    fn close_picker(&mut self, cx: &mut Context<Self>) {
        self.picker = None;
        cx.notify();
    }

    fn browse(&mut self, path: String, cursor: String, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &mut self.picker else { return };
        if !self.api.caps().can("browseDirectories") {
            p.error = "当前实例不支持目录浏览，请直接填写目标绝对路径".into();
            return cx.notify();
        }
        let seq = rand::random();
        p.seq = seq;
        p.loading = true;
        p.error.clear();
        cx.notify();
        let api = self.api.clone();
        let append = !cursor.is_empty();
        let job = self
            .rt
            .spawn(async move { api.directories(&path, &cursor).await });
        cx.spawn_in(w, async move |this, cx| {
            let result = job.await;
            let _ = this.update_in(cx, |a, w, cx| {
                let Some(p) = &mut a.picker else { return };
                if p.seq != seq {
                    return;
                }
                p.loading = false;
                match result {
                    Ok(Ok(mut page)) => {
                        if append {
                            p.page.entries.append(&mut page.entries);
                            p.page.next_cursor = page.next_cursor
                        } else {
                            p.path
                                .update(cx, |s, cx| s.set_value(page.current.clone(), w, cx));
                            p.filter.update(cx, |s, cx| s.set_value("", w, cx));
                            p.page = page
                        }
                    }
                    _ => p.error = "目录不可用、无权限或已变化，请刷新或核对路径".into(),
                }
                cx.notify()
            });
        })
        .detach()
    }

    fn toggle_folder(&mut self, path: String, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.picker {
            if p.selected.contains(&path) {
                p.selected.retain(|s| *s != path)
            } else if !path.is_empty() && p.selected.len() < 32 {
                if p.purpose.is_single() {
                    p.selected.clear()
                }
                p.selected.push(path)
            }
            cx.notify()
        }
    }

    fn apply_folders(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = &mut self.picker else { return };
        let typed = p.path.read(cx).value().trim().to_owned();
        if self.api.caps().can("browseDirectories") && typed != p.page.current {
            return self.browse(typed, String::new(), w, cx);
        }
        if p.selected.is_empty() {
            if typed.is_empty() {
                return;
            }
            p.selected.push(typed)
        }
        let p = self.picker.take().unwrap();
        cx.notify();
        let mut roots = p.selected;
        let (id, name) = match p.purpose {
            Purpose::Edit => {
                for path in roots {
                    if !self.project_roots.contains(&path) {
                        self.project_roots.push(path)
                    }
                }
                return;
            }
            Purpose::Workspace => {
                return self.apply_settings_update(json!({"workspaceDir":roots[0]}), w, cx);
            }
            Purpose::Append(mut project) => {
                for r in roots {
                    if !project.roots.contains(&r) {
                        project.roots.push(r)
                    }
                }
                roots = project.roots;
                (project.id, project.name)
            }
            Purpose::New => {
                if let Some(p) = self.projects.iter().find(|p| p.roots == roots) {
                    self.selected_project = p.id.clone();
                    self.start_new_chat(cx);
                    return;
                }
                (
                    String::new(),
                    suggest_unique_project_name(&roots, &self.projects, ""),
                )
            }
        };
        if roots.len() > 32 {
            return self.set_banner("一个项目最多 32 个目录", true, cx);
        }
        let new = id.is_empty();
        self.project_saving = true;
        let api = self.api.clone();
        let job = self
            .rt
            .spawn(async move { api.save_project(&id, &name, &roots).await });
        cx.spawn_in(w, async move |this, cx| {
            let result = job.await;
            let _ = this.update_in(cx, |a, w, cx| {
                a.project_saving = false;
                match result {
                    Ok(Ok(project)) => {
                        if new {
                            a.selected_project = project.id.clone();
                            a.projects.push(project);
                            if !a.current_vm.running {
                                a.start_new_chat(cx)
                            } else {
                                a.return_to_chat(w, cx)
                            }
                        } else if a.project_edit_id == project.id {
                            a.project_roots = project.roots
                        }
                        a.load_projects(Intent::Reload, cx);
                        a.load_workspace(Intent::Reload, cx);
                        a.set_banner("远端项目已保存", false, cx)
                    }
                    Ok(Err(e)) => a.set_banner(e.to_string(), true, cx),
                    _ => a.set_banner("未确认保存结果，请刷新项目", true, cx),
                }
            });
        })
        .detach()
    }

    pub(super) fn render_picker(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        if !window.has_active_dialog(cx) && !self.picker_focus.contains_focused(window, cx) {
            self.picker_focus.focus(window, cx);
        }
        let p = self.picker.as_ref().unwrap();
        let page = &p.page;
        let theme = cx.theme();
        let is_dark = self.is_dark;
        let card_border = crate::ui::theme::subtle_card_border(is_dark);
        let is_single = p.purpose.is_single();
        let can_browse = self.api.caps().can("browseDirectories");
        let short_name = self.instance_short_name();

        let header = h_flex()
            .w_full()
            .px_4()
            .py_3()
            .items_center()
            .justify_between()
            .gap_2()
            .border_b_1()
            .border_color(theme.border.opacity(0.75))
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(
                        Icon::new(IconName::FolderOpen)
                            .small()
                            .text_color(theme.primary),
                    )
                    .child(
                        div()
                            .text_size(typography::SECTION_TITLE)
                            .font_semibold()
                            .text_color(theme.foreground)
                            .child(if is_single {
                                "选择远端工作区目录"
                            } else {
                                "选择远端项目目录"
                            }),
                    )
                    .child(
                        div()
                            .max_w(px(180.))
                            .truncate()
                            .px_2()
                            .py(px(1.))
                            .rounded_full()
                            .bg(theme.primary.opacity(0.1))
                            .text_xs()
                            .font_medium()
                            .text_color(theme.primary)
                            .child(short_name),
                    ),
            )
            .child(
                Button::new("picker-close")
                    .accessibility_id("tuka.dirpicker.close")
                    .accessibility_label("关闭目录选择器")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(IconName::X).small())
                    .tooltip("关闭 (Esc)")
                    .on_click(cx.listener(|a, _, _, cx| a.close_picker(cx))),
            );

        // Path bar + quick navigation buttons
        let home_path = page.home.clone();
        let parent_path = page.parent.clone();
        let current_path = page.current.clone();
        let parent_disabled = !can_browse || parent_path.is_empty() || parent_path == current_path;

        let path_bar = h_flex()
            .w_full()
            .items_center()
            .gap_1p5()
            .child(div().flex_1().min_w_0().child(Input::new(&p.path)))
            .child(
                Button::new("go-dir")
                    .accessibility_id("tuka.dirpicker.go")
                    .accessibility_label("前往输入路径")
                    .secondary()
                    .small()
                    .disabled(!can_browse)
                    .label("前往")
                    .on_click(cx.listener(|a, _, w, cx| {
                        if let Some(p) = &a.picker {
                            let path = p.path.read(cx).value().trim().to_string();
                            a.browse(path, String::new(), w, cx)
                        }
                    })),
            )
            .child(
                Button::new("dir-home")
                    .accessibility_id("tuka.dirpicker.home")
                    .accessibility_label("回到远端主目录")
                    .ghost()
                    .small()
                    .disabled(!can_browse || home_path.is_empty())
                    .label("主目录")
                    .on_click(cx.listener(move |a, _, w, cx| {
                        a.browse(home_path.clone(), String::new(), w, cx)
                    })),
            )
            .child(
                Button::new("dir-up")
                    .accessibility_id("tuka.dirpicker.up")
                    .accessibility_label("返回上级目录")
                    .ghost()
                    .small()
                    .disabled(parent_disabled)
                    .icon(Icon::new(IconName::ArrowUp).xsmall())
                    .tooltip("上级目录")
                    .on_click(cx.listener(move |a, _, w, cx| {
                        a.browse(parent_path.clone(), String::new(), w, cx)
                    })),
            )
            .child(
                Button::new("dir-refresh")
                    .accessibility_id("tuka.dirpicker.refresh")
                    .accessibility_label("刷新当前目录")
                    .ghost()
                    .small()
                    .disabled(!can_browse || p.loading)
                    .icon(Icon::new(IconName::RefreshCw).xsmall())
                    .tooltip("刷新")
                    .on_click(cx.listener(move |a, _, w, cx| {
                        a.browse(current_path.clone(), String::new(), w, cx)
                    })),
            );

        // Breadcrumbs + roots + hidden directories toggle
        let hidden_total = page
            .entries
            .iter()
            .filter(|e| e.name.starts_with('.'))
            .count();
        let mut crumbs = h_flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap_0p5()
            .flex_wrap();
        if page.roots.len() > 1 {
            for (i, root) in page.roots.iter().enumerate() {
                let target = root.clone();
                crumbs = crumbs.child(
                    Button::new(("dir-root", i))
                        .small()
                        .secondary()
                        .label(root.clone())
                        .on_click(cx.listener(move |a, _, w, cx| {
                            a.browse(target.clone(), String::new(), w, cx)
                        })),
                );
            }
        }
        let crumb_len = page.breadcrumbs.len();
        for (i, entry) in page.breadcrumbs.iter().enumerate() {
            let path = entry.path.clone();
            let is_last = i + 1 == crumb_len;
            if i > 0 {
                crumbs = crumbs.child(
                    Icon::new(IconName::ChevronRight)
                        .xsmall()
                        .text_color(theme.muted_foreground.opacity(0.6)),
                );
            }
            crumbs = crumbs.child(
                Button::new(("crumb", i))
                    .xsmall()
                    .ghost()
                    .label(entry.name.clone())
                    .when(is_last, |b| b.font_semibold())
                    .on_click(cx.listener(move |a, _, w, cx| {
                        a.browse(path.clone(), String::new(), w, cx)
                    })),
            );
        }

        let hidden_label = if p.show_hidden {
            "隐藏点目录".to_string()
        } else if hidden_total > 0 {
            format!("显示隐藏目录 ({hidden_total})")
        } else {
            "显示隐藏目录".to_string()
        };
        let crumb_row = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_2()
            .child(crumbs)
            .child(
                Button::new("dir-toggle-hidden")
                    .accessibility_id("tuka.dirpicker.toggle-hidden")
                    .accessibility_label("切换显示以点开头的隐藏目录")
                    .xsmall()
                    .when(p.show_hidden, |b| b.secondary())
                    .when(!p.show_hidden, |b| b.ghost())
                    .label(hidden_label)
                    .on_click(cx.listener(|a, _, _, cx| {
                        if let Some(picker) = &mut a.picker {
                            picker.show_hidden = !picker.show_hidden;
                            cx.notify();
                        }
                    })),
            );

        // Filtered directory rows
        let term = p.filter.read(cx).value().trim().to_lowercase();
        let include_hidden = p.show_hidden || term.starts_with('.');
        let filtered: Vec<(usize, &crate::targets::Entry)> = page
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                (include_hidden || !e.name.starts_with('.'))
                    && (term.is_empty() || e.name.to_lowercase().contains(&term))
            })
            .collect();

        let mut list_inner = v_flex().w_full();
        if p.loading {
            list_inner = list_inner.child(
                h_flex()
                    .w_full()
                    .h(px(220.))
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(Spinner::new().xsmall())
                    .child("正在加载远端目录…"),
            );
        } else if !p.error.is_empty() {
            list_inner = list_inner.child(
                h_flex()
                    .w_full()
                    .h(px(220.))
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .px_4()
                    .text_xs()
                    .text_color(theme.danger)
                    .child(Icon::new(IconName::CircleAlert).xsmall())
                    .child(p.error.clone()),
            );
        } else if filtered.is_empty() {
            let empty_msg = if !term.is_empty() {
                "没有匹配筛选条件的子目录"
            } else if !include_hidden && hidden_total > 0 {
                "当前目录暂无可见子目录（可点击右上角「显示隐藏目录」）"
            } else {
                "当前目录没有子目录"
            };
            list_inner = list_inner.child(
                v_flex()
                    .w_full()
                    .h(px(220.))
                    .items_center()
                    .justify_center()
                    .gap_1()
                    .px_4()
                    .child(
                        Icon::new(IconName::Folder)
                            .small()
                            .text_color(theme.muted_foreground.opacity(0.6)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(empty_msg),
                    ),
            );
        } else {
            let total = filtered.len();
            for (row_idx, (i, e)) in filtered.into_iter().enumerate() {
                let open_path = e.path.clone();
                let select_path = e.path.clone();
                let is_selected = p.selected.contains(&select_path);
                let is_dot = e.name.starts_with('.');

                let indicator = div()
                    .size(px(16.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(is_single, |d| d.rounded_full())
                    .when(!is_single, |d| d.rounded(px(4.)))
                    .border_1()
                    .border_color(if is_selected {
                        theme.primary
                    } else {
                        theme.border
                    })
                    .bg(if is_selected {
                        theme.primary
                    } else {
                        theme.background
                    })
                    .when(is_selected, |d| {
                        if is_single {
                            d.child(
                                div()
                                    .size(px(6.))
                                    .rounded_full()
                                    .bg(theme.primary_foreground),
                            )
                        } else {
                            d.child(
                                Icon::new(IconName::Check)
                                    .xsmall()
                                    .text_color(theme.primary_foreground),
                            )
                        }
                    });

                list_inner = list_inner.child(
                    h_flex()
                        .id(("dir-entry-row", i))
                        .role(Role::ListItem)
                        .aria_position_in_set(row_idx)
                        .aria_size_of_set(total)
                        .w_full()
                        .h(px(34.))
                        .px_2p5()
                        .items_center()
                        .gap_2()
                        .when(row_idx > 0, |r| {
                            r.border_t_1().border_color(theme.border.opacity(0.45))
                        })
                        .when(is_selected, |r| r.bg(theme.primary.opacity(0.08)))
                        .when(!is_selected, |r| {
                            r.hover(|s| s.bg(theme.secondary.opacity(0.55)))
                        })
                        .child(
                            div()
                                .id(("pick-dir", i))
                                .accessibility_id(format!("tuka.dirpicker.entry.{i}.select"))
                                .aria_label(format!("选择目录 {}", e.name))
                                .cursor_pointer()
                                .p_1()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |a, _, _, cx| {
                                        cx.stop_propagation();
                                        a.toggle_folder(select_path.clone(), cx);
                                    }),
                                )
                                .child(indicator),
                        )
                        .child(
                            h_flex()
                                .id(("open-dir", i))
                                .accessibility_id(format!("tuka.dirpicker.entry.{i}.open"))
                                .aria_label(format!("进入目录 {}", e.name))
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .cursor_pointer()
                                .on_click(cx.listener(move |a, _, w, cx| {
                                    a.browse(open_path.clone(), String::new(), w, cx)
                                }))
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            Icon::new(IconName::Folder).xsmall().text_color(
                                                if is_selected {
                                                    theme.primary
                                                } else if is_dot {
                                                    theme.muted_foreground.opacity(0.6)
                                                } else {
                                                    theme.muted_foreground
                                                },
                                            ),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_sm()
                                                .text_color(if is_dot {
                                                    theme.muted_foreground
                                                } else {
                                                    theme.foreground
                                                })
                                                .child(e.name.clone()),
                                        ),
                                )
                                .child(
                                    Icon::new(IconName::ChevronRight)
                                        .xsmall()
                                        .text_color(theme.muted_foreground.opacity(0.6)),
                                ),
                        ),
                );
            }
            if !page.next_cursor.is_empty() {
                let path = page.current.clone();
                let cursor = page.next_cursor.clone();
                list_inner = list_inner.child(
                    h_flex()
                        .w_full()
                        .justify_center()
                        .py_2()
                        .border_t_1()
                        .border_color(theme.border.opacity(0.5))
                        .child(
                            Button::new("more-directories")
                                .small()
                                .secondary()
                                .label("加载更多目录")
                                .on_click(cx.listener(move |a, _, w, cx| {
                                    a.browse(path.clone(), cursor.clone(), w, cx)
                                })),
                        ),
                );
            }
        }

        let rows_frame = div()
            .id("remote-entries")
            .role(Role::List)
            .aria_label("远端目录列表")
            .w_full()
            .h(px(252.))
            .rounded_lg()
            .border_1()
            .border_color(card_border)
            .bg(theme.background)
            .overflow_y_scrollbar()
            .child(list_inner);

        let mut body = v_flex()
            .w_full()
            .gap_2p5()
            .child(path_bar)
            .child(crumb_row)
            .when(page.fallback, |col| {
                col.child(
                    div()
                        .text_xs()
                        .text_color(theme.warning)
                        .child("远端主目录不可用，已自动切换到默认工作区"),
                )
            })
            .child(Input::new(&p.filter))
            .child(rows_frame);

        if !p.selected.is_empty() {
            let mut chips = h_flex().w_full().gap_1p5().flex_wrap();
            for (i, path) in p.selected.iter().enumerate() {
                let rm = path.clone();
                chips = chips.child(
                    h_flex()
                        .id(("selected-dir", i))
                        .items_center()
                        .gap_1()
                        .px_2()
                        .py_0p5()
                        .rounded_full()
                        .border_1()
                        .border_color(theme.primary.opacity(0.3))
                        .bg(theme.primary.opacity(0.08))
                        .cursor_pointer()
                        .on_click(cx.listener(move |a, _, _, cx| a.toggle_folder(rm.clone(), cx)))
                        .child(
                            div()
                                .max_w(px(360.))
                                .truncate()
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.foreground)
                                .child(path.clone()),
                        )
                        .child(
                            Icon::new(IconName::X)
                                .xsmall()
                                .text_color(theme.muted_foreground),
                        ),
                );
            }
            body = body.child(
                v_flex()
                    .w_full()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_medium()
                            .text_color(theme.muted_foreground)
                            .child(format!("已选择 {} 个目录（点击移除）", p.selected.len())),
                    )
                    .child(
                        div()
                            .id("dir-list")
                            .max_h(px(76.))
                            .overflow_y_scrollbar()
                            .child(chips),
                    ),
            );
        }

        let current_already_selected = !page.current.is_empty() && p.selected.contains(&page.current);
        let footer = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                Button::new("dir-cancel")
                    .accessibility_id("tuka.dirpicker.cancel")
                    .accessibility_label("取消选择目录")
                    .ghost()
                    .label("取消")
                    .on_click(cx.listener(|a, _, _, cx| a.close_picker(cx))),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .when(!is_single, |row| {
                        row.child(
                            Button::new("dir-add")
                                .accessibility_id("tuka.dirpicker.add-current")
                                .accessibility_label("将当前目录加入已选列表")
                                .secondary()
                                .disabled(p.loading || current_already_selected)
                                .label(if current_already_selected {
                                    "已加入当前目录"
                                } else {
                                    "加入当前目录"
                                })
                                .on_click(cx.listener(|a, _, _, cx| {
                                    if let Some(p) = &a.picker {
                                        let path = p.path.read(cx).value().trim().to_string();
                                        if !a.api.caps().can("browseDirectories")
                                            || path == p.page.current
                                        {
                                            a.toggle_folder(path, cx)
                                        }
                                    }
                                })),
                        )
                    })
                    .child(
                        Button::new("dir-accept")
                            .accessibility_id("tuka.dirpicker.confirm")
                            .accessibility_label("确认所选目录")
                            .primary()
                            .disabled(p.loading)
                            .label(if p.selected.is_empty() {
                                "使用当前目录".into()
                            } else if is_single {
                                "确认选择".into()
                            } else {
                                format!("确认选择 ({})", p.selected.len())
                            })
                            .on_click(cx.listener(|a, _, w, cx| a.apply_folders(w, cx))),
                    ),
            );

        instances::overlay_dialog(
            "picker-overlay",
            "tuka.dirpicker.dialog",
            "选择远端目录",
            &self.picker_focus,
            600.,
            header,
            body,
            footer,
            cx.listener(|this, _, _, cx| this.close_picker(cx)),
            cx,
        )
    }
}
