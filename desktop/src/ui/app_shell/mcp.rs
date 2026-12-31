use super::*;
use crate::ui::settings_view::mcp::{preview_with_existing, server_details, server_status_meta};

#[derive(Default)]
pub(super) struct Panel {
    epoch: u64,
    request: Option<tokio::task::AbortHandle>,
    busy_label: String,
    ready: bool,
    list: McpList,
    page: McpPage,
    offset: usize,
    selected: String,
    schema: Option<(String, String)>,
    deleting: bool,
    error: String,
    conflict_in_editor: bool,
    pub(super) editor: Option<Editor>,
}

pub(super) struct Editor {
    id: String,
    rev: String,
    initial_raw: String,
    fields: Option<(Entity<InputState>, Entity<InputState>)>,
    input: Entity<TextareaState>,
    checked: Option<(String, String)>,
    _subscriptions: Vec<gpui::Subscription>,
}

impl Editor {
    fn raw(&self, cx: &App) -> Result<String, &'static str> {
        let raw = self.input.read(cx).value();
        let Some((id, target)) = &self.fields else {
            return Ok(raw.to_string());
        };
        let id = id.read(cx).value();
        let target = target.read(cx).value();
        let id_trimmed = id.trim();
        let target_trimmed = target.trim();
        if id_trimmed.is_empty() {
            return Err("请填写服务 ID");
        }
        if target_trimmed.is_empty() {
            return Err("请填写启动命令或服务 URL");
        }
        let target_lower = target_trimmed.to_ascii_lowercase();
        let field = if target_lower.starts_with("https://") || target_lower.starts_with("http://") {
            "url"
        } else {
            "command"
        };
        // Preserve the original JSON, including duplicate keys for validation.
        let options = raw.trim();
        let extra = if options.is_empty() {
            String::new()
        } else if let Some(inner) = options.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
            if inner.trim().is_empty() {
                String::new()
            } else {
                format!(",{inner}")
            }
        } else {
            return Err(r#"高级选项需填写完整的 JSON 对象，例如 {"args":["--stdio"]}"#);
        };
        Ok(format!(
            r#"{{"mcpServers":{{{}:{{"{field}":{}{extra}}}}}}}"#,
            json!(id_trimmed),
            json!(target_trimmed)
        ))
    }

    fn is_dirty(&self, cx: &App) -> bool {
        if let Some((id, target)) = &self.fields {
            !id.read(cx).value().trim().is_empty()
                || !target.read(cx).value().trim().is_empty()
                || !self.input.read(cx).value().trim().is_empty()
        } else {
            self.input.read(cx).value().as_str() != self.initial_raw.as_str()
        }
    }

    fn single_add_id(&self, cx: &App) -> Option<String> {
        self.fields.as_ref().and_then(|(id, _)| {
            let v = id.read(cx).value().trim().to_string();
            (!v.is_empty()).then_some(v)
        })
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        if let Some(task) = self.request.take() {
            task.abort()
        }
    }
}

impl Panel {
    pub(super) fn clear(&mut self) {
        let epoch = self.epoch.wrapping_add(1);
        *self = Self::default();
        self.epoch = epoch;
    }

    pub(super) fn has_unsaved_edit(&self, cx: &App) -> bool {
        self.editor.as_ref().is_some_and(|ed| ed.is_dirty(cx))
    }
}

impl TukaApp {
    fn mcp_edit(
        &mut self,
        server: Option<&McpServer>,
        single: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let raw = server
            .map(|s| serde_json::to_string_pretty(&s.config).unwrap_or_default())
            .unwrap_or_default();
        let fields = single.then(|| {
            (
                cx.new(|cx| InputState::new(window, cx).placeholder("例如 github、docs（仅限字母/数字/._-）")),
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder("可执行程序路径（不含参数）或 HTTPS / 本机回环 URL")
                }),
            )
        });
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(8)
                .placeholder(if single {
                    r#"可选 JSON 对象，例如 {"args":["--stdio"],"env":{"API_KEY":"${env:API_KEY}"}}"#
                } else {
                    r#"粘贴包含 "mcpServers" 的 JSON 配置"#
                })
                .default_value(raw.clone())
        });

        let mut subscriptions = Vec::new();
        if let Some((id_input, target_input)) = &fields {
            subscriptions.push(cx.subscribe(id_input, |this, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    this.mcp_panel.error.clear();
                    this.mcp_panel.conflict_in_editor = false;
                    cx.notify();
                }
            }));
            subscriptions.push(cx.subscribe(target_input, |this, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    this.mcp_panel.error.clear();
                    this.mcp_panel.conflict_in_editor = false;
                    cx.notify();
                }
            }));
        }
        subscriptions.push(cx.subscribe(&input, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.mcp_panel.error.clear();
                this.mcp_panel.conflict_in_editor = false;
                cx.notify();
            }
        }));

        self.mcp_panel.editor = Some(Editor {
            id: server.map(|s| s.id.clone()).unwrap_or_default(),
            rev: server.map(|s| s.revision.clone()).unwrap_or_default(),
            initial_raw: raw,
            fields,
            input,
            checked: None,
            _subscriptions: subscriptions,
        });
        self.mcp_panel.error.clear();
        self.mcp_panel.conflict_in_editor = false;
        cx.notify();
    }

    fn mcp_save(&mut self, cx: &mut Context<Self>) {
        let existing_ids: Vec<String> = self
            .mcp_panel
            .list
            .servers
            .iter()
            .map(|s| s.id.clone())
            .collect();
        let Some(editor) = &mut self.mcp_panel.editor else {
            return;
        };
        let raw = match editor.raw(cx) {
            Ok(v) => v,
            Err(msg) => {
                editor.checked = None;
                self.mcp_panel.error = msg.into();
                cx.notify();
                return;
            }
        };
        if editor.checked.as_ref().is_some_and(|(v, _)| v == &raw) {
            let id = editor.id.clone();
            let rev = editor.rev.clone();
            let next_selected = if !id.is_empty() {
                id.clone()
            } else {
                editor.single_add_id(cx).unwrap_or_default()
            };
            self.mcp_request(
                if id.is_empty() { "import" } else { "edit" },
                &id,
                &rev,
                raw,
                next_selected,
                0,
                cx,
            );
            return;
        }
        self.mcp_panel.error.clear();
        self.mcp_panel.conflict_in_editor = false;
        match preview_with_existing(&raw, !editor.id.is_empty(), &existing_ids) {
            Ok(label) => editor.checked = Some((raw, label)),
            Err(e) => {
                editor.checked = None;
                self.mcp_panel.error = e;
            }
        }
        cx.notify();
    }

    fn mcp_cancel_request(&mut self, cx: &mut Context<Self>) {
        let p = &mut self.mcp_panel;
        if let Some(task) = p.request.take() {
            task.abort();
            p.epoch = p.epoch.wrapping_add(1);
            p.busy_label.clear();
            self.set_banner("已取消当前 MCP 请求", false, cx);
        }
    }

    pub(super) fn mcp_request(
        &mut self,
        action: &'static str,
        id: &str,
        revision: &str,
        body: String,
        next_selected: String,
        offset: usize,
        cx: &mut Context<Self>,
    ) {
        if !self.api.is_managed_local() || self.mcp_panel.request.is_some() {
            return;
        }
        let p = &mut self.mcp_panel;
        p.error.clear();
        p.conflict_in_editor = false;
        p.deleting = false;
        p.schema = None;
        p.busy_label = match action {
            "list" => "正在加载 MCP 服务列表…".into(),
            "tools" => format!("正在加载「{id}」工具列表…"),
            "import" => "正在保存 MCP 配置…".into(),
            "edit" => format!("正在更新「{id}」配置…"),
            "test" => format!("正在测试连接「{id}」…"),
            "enable" => format!("正在启用并探测「{id}」…"),
            "disable" => format!("正在禁用「{id}」…"),
            "refresh" => format!("正在刷新「{id}」工具列表…"),
            "delete" => format!("正在删除「{id}」…"),
            "disabled-tools" => format!("正在更新「{id}」工具权限…"),
            _ => "正在处理 MCP 请求…".into(),
        };
        p.epoch = p.epoch.wrapping_add(1);
        let epoch = p.epoch;
        let ep = self.api.endpoint();
        let base = ep.base_url.clone();
        let api = ApiClient::new(ep);
        let id = id.to_owned();
        let rev = revision.to_owned();
        let tools_id = next_selected.clone();
        let task = self.rt.spawn(async move {
            let result = api
                .mcp_request(&id, &rev, action, body, &tools_id, offset)
                .await?;
            Ok::<_, anyhow::Error>((id, tools_id, result))
        });
        p.request = Some(task.abort_handle());
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |this, cx| {
                let p = &mut this.mcp_panel;
                if p.epoch != epoch {
                    return;
                }
                p.request = None;
                p.busy_label.clear();
                if this.active_page != ActivePage::Settings
                    || this.settings_tab != SettingsTab::Mcp
                    || !this.api.is_managed_local()
                    || this.api.endpoint().base_url != base
                {
                    p.clear();
                    return;
                }
                match res {
                    Ok(Ok((id, tools_id, (list, page, effective_offset)))) => {
                        let resolved_selected = if !tools_id.is_empty()
                            && list.servers.iter().any(|s| s.id == tools_id)
                        {
                            tools_id
                        } else {
                            String::new()
                        };
                        let toast = match action {
                            "import" => Some((
                                "MCP 配置已保存（默认禁用），请核对后测试或启用".to_string(),
                                false,
                            )),
                            "edit" => Some((
                                format!("已更新「{id}」配置并重置为禁用，请核对后重新启用"),
                                false,
                            )),
                            "test" => list.servers.iter().find(|s| s.id == id).map(|s| {
                                if s.last_error.is_empty() {
                                    (
                                        format!("测试成功：「{id}」连接正常，发现 {} 个工具", page.total),
                                        false,
                                    )
                                } else {
                                    (format!("测试失败：「{id}」{}", s.last_error), true)
                                }
                            }),
                            "enable" => list.servers.iter().find(|s| s.id == id).map(|s| {
                                if s.last_error.is_empty() {
                                    (
                                        format!("已启用「{id}」（{} 个可用工具）", s.tool_count),
                                        false,
                                    )
                                } else {
                                    (format!("已启用「{id}」，但连接探测失败"), true)
                                }
                            }),
                            "disable" => Some((format!("已禁用「{id}」"), false)),
                            "refresh" => list.servers.iter().find(|s| s.id == id).map(|s| {
                                if s.last_error.is_empty() {
                                    (
                                        format!("已刷新「{id}」工具列表（共 {} 个）", page.total),
                                        false,
                                    )
                                } else {
                                    (format!("刷新失败：「{id}」{}", s.last_error), true)
                                }
                            }),
                            "delete" => Some((format!("已删除 MCP 服务「{id}」"), false)),
                            "disabled-tools" => Some((format!("已更新「{id}」工具权限"), false)),
                            _ => None,
                        };
                        p.ready = true;
                        p.list = list;
                        p.page = page;
                        p.selected = resolved_selected;
                        p.offset = effective_offset;
                        if matches!(action, "import" | "edit" | "list") {
                            p.editor = None;
                        }
                        if let Some((msg, is_err)) = toast {
                            this.set_banner(msg, is_err, cx);
                        }
                    }
                    Ok(Err(e)) => {
                        let msg = e.to_string();
                        p.conflict_in_editor = p.editor.is_some()
                            && (msg.contains("变更")
                                || msg.contains("冲突")
                                || msg.contains("409")
                                || msg.contains("conflict"));
                        p.error = msg;
                    }
                    Err(_) => p.error = "请求已取消".into(),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn render_mcp(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let is_dark = theme.mode.is_dark();
        let card_border = crate::ui::theme::subtle_card_border(is_dark);
        let p = &self.mcp_panel;
        let busy = p.request.is_some();
        let mut panel = v_flex()
            .id("mcp-settings-panel")
            .accessibility_id("tuka.settings.mcp.panel")
            .gap_3()
            .w_full()
            .min_w_0()
            .text_sm();

        if !self.api.is_managed_local() {
            return panel
                .child(
                    v_flex()
                        .w_full()
                        .gap_2()
                        .p_5()
                        .rounded_xl()
                        .border_1()
                        .border_color(card_border)
                        .bg(theme.popover)
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Icon::new(IconName::Wrench)
                                        .small()
                                        .text_color(theme.muted_foreground),
                                )
                                .child(
                                    div()
                                        .text_sm()
                                        .font_semibold()
                                        .text_color(theme.foreground)
                                        .child("仅本机托管实例支持管理 MCP 服务"),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .line_height(gpui::relative(1.5))
                                .text_color(theme.muted_foreground)
                                .child("MCP 服务的添加、信任、启停与凭据配置均限制在托管该守护进程的本机桌面端操作。已在本机启用的服务可直接在当前会话中使用。"),
                        ),
                )
                .into_any_element();
        }

        if !p.error.is_empty() {
            let data_dir = self.api.endpoint().data_dir;
            let file_hint = (p.error.contains("mcp.json") && !data_dir.trim().is_empty()).then(|| {
                let path = std::path::PathBuf::from(data_dir)
                    .join("mcp.json")
                    .to_string_lossy()
                    .into_owned();
                format!("配置文件路径：{path}（请先备份并修复格式/权限后重启或点击重新加载）")
            });
            panel = panel.child(
                v_flex()
                    .id("mcp-settings-error")
                    .accessibility_id("tuka.settings.mcp.error")
                    .role(Role::Alert)
                    .gap_1()
                    .px_3()
                    .py_2p5()
                    .rounded_lg()
                    .bg(theme.danger.opacity(if is_dark { 0.14 } else { 0.08 }))
                    .border_1()
                    .border_color(theme.danger.opacity(0.32))
                    .child(
                        h_flex()
                            .items_start()
                            .gap_2()
                            .text_xs()
                            .text_color(theme.danger)
                            .child(Icon::new(IconName::CircleAlert).xsmall().mt(px(2.)))
                            .child(
                                selectable_value("mcp-error", Role::Label, p.error.clone())
                                    .flex_1()
                                    .min_w_0(),
                            ),
                    )
                    .when_some(file_hint, |el, hint| {
                        el.child(
                            selectable_value("mcp-file-hint", Role::Label, hint)
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.muted_foreground),
                        )
                    }),
            );
        }

        if busy {
            let label = if p.busy_label.is_empty() {
                "正在处理 MCP 请求…".to_string()
            } else {
                p.busy_label.clone()
            };
            panel = panel.child(
                h_flex()
                    .id("mcp-settings-busy")
                    .accessibility_id("tuka.settings.mcp.busy")
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .bg(theme.primary.opacity(if is_dark { 0.12 } else { 0.06 }))
                    .border_1()
                    .border_color(theme.primary.opacity(0.25))
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .flex_1()
                            .min_w_0()
                            .child(Spinner::new().small().color(theme.primary))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(theme.foreground)
                                    .child(label),
                            ),
                    )
                    .child(
                        Button::new("mcp-cancel-request")
                            .accessibility_id("tuka.settings.mcp.cancel-request")
                            .small()
                            .label("取消")
                            .on_click(cx.listener(|this, _, _, cx| this.mcp_cancel_request(cx))),
                    ),
            );
        }

        if let Some(editor) = &p.editor {
            let current_raw = editor.raw(cx);
            let checked = current_raw
                .as_ref()
                .ok()
                .and_then(|raw| editor.checked.as_ref().filter(|(v, _)| v == raw));
            let editor_title = if !editor.id.is_empty() {
                format!("编辑 MCP 服务 · {}", editor.id)
            } else if editor.fields.is_some() {
                "添加 MCP 服务".to_string()
            } else {
                "导入 MCP JSON".to_string()
            };
            let hint = if editor.id.is_empty() {
                "保存后默认处于禁用状态。同名服务请在列表中点击「管理 → 编辑」修改，或更换服务 ID。"
                    .to_owned()
            } else {
                "保留 keepArgs: true 可沿用已有参数，替换参数请删除 keepArgs 或改为 false 后填写 args；替换凭据请先从 keepEnv / keepHeaders 移除对应键，再在 env / headers 中赋值。"
                    .to_owned()
            };
            let save = Button::new("mcp-save")
                .accessibility_id("tuka.settings.mcp.save")
                .primary()
                .small()
                .label(if checked.is_some() {
                    "保存并禁用"
                } else {
                    "预览配置"
                })
                .disabled(busy)
                .on_click(cx.listener(|this, _, _, cx| this.mcp_save(cx)));
            let cancel = Button::new("mcp-cancel")
                .accessibility_id("tuka.settings.mcp.cancel")
                .small()
                .label("取消")
                .disabled(busy)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.mcp_panel.editor = None;
                    this.mcp_panel.error.clear();
                    this.mcp_panel.conflict_in_editor = false;
                    cx.notify()
                }));
            let copy_json = Button::new("mcp-copy-draft")
                .small()
                .ghost()
                .icon(Icon::new(IconName::Copy).xsmall())
                .label("复制当前 JSON")
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(ed) = &this.mcp_panel.editor {
                        let text = ed
                            .raw(cx)
                            .unwrap_or_else(|_| ed.input.read(cx).value().to_string());
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                        this.set_banner("已复制当前编辑内容到剪贴板", false, cx);
                    }
                }));
            let mut action_row = h_flex().items_center().gap_2().flex_wrap().child(save).child(cancel).child(copy_json);
            if p.conflict_in_editor {
                let reload_id = editor.id.clone();
                action_row = action_row.child(
                    Button::new("mcp-conflict-reload")
                        .small()
                        .secondary()
                        .label("放弃并加载最新列表")
                        .disabled(busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.mcp_request("list", "", "", String::new(), reload_id.clone(), 0, cx);
                        })),
                );
            }

            let mut editor_card = v_flex()
                .gap_3()
                .p_4()
                .rounded_xl()
                .border_1()
                .border_color(card_border)
                .bg(theme.popover)
                .child(
                    div()
                        .text_sm()
                        .font_semibold()
                        .text_color(theme.foreground)
                        .child(editor_title),
                )
                .child(div().text_xs().text_color(theme.muted_foreground).child(hint))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("静态凭据仅保存在本机受限文件中，推荐使用 ${env:NAME}（桌面进程可能无法读取登录 Shell 变量）；请勿在 URL、命令或参数中填写密钥。"),
                )
                .when_some(editor.fields.as_ref(), |el, (id, target)| {
                    el.child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_medium()
                                    .text_color(theme.foreground)
                                    .child("服务 ID"),
                            )
                            .child(Input::new(id).aria_label("服务 ID")),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_medium()
                                    .text_color(theme.foreground)
                                    .child("启动命令或服务 URL"),
                            )
                            .child(Input::new(target).aria_label("启动命令或服务 URL"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("stdio 服务请只填可执行程序本身（如 /path/to/bin 或 node），命令行参数请写在下方 JSON 的 args 数组中。"),
                            ),
                    )
                })
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_medium()
                                .text_color(theme.foreground)
                                .child(if editor.fields.is_some() {
                                    "高级选项 JSON（可选）"
                                } else {
                                    "MCP JSON 配置"
                                }),
                        )
                        .child(
                            Textarea::new(&editor.input)
                                .aria_label("MCP JSON 配置")
                                .h(px(220.)),
                        ),
                );

            if let Some((_, label)) = checked {
                editor_card = editor_card.child(
                    v_flex()
                        .gap_1()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .bg(theme.success.opacity(if is_dark { 0.12 } else { 0.08 }))
                        .border_1()
                        .border_color(theme.success.opacity(0.30))
                        .child(
                            div()
                                .text_xs()
                                .font_medium()
                                .text_color(theme.success)
                                .child("配置校验通过，再次点击「保存并禁用」即可写入："),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.foreground)
                                .child(label.clone()),
                        ),
                );
            }

            editor_card = editor_card.child(action_row);
            return panel.child(editor_card).into_any_element();
        }

        let current_selected = p.selected.clone();
        let current_offset = p.offset;
        panel = panel.child(
            h_flex()
                .items_center()
                .gap_2()
                .flex_wrap()
                .child(
                    Button::new("mcp-add")
                        .accessibility_id("tuka.settings.mcp.add")
                        .small()
                        .label("添加服务")
                        .primary()
                        .disabled(busy || !p.ready)
                        .on_click(cx.listener(|this, _, w, cx| this.mcp_edit(None, true, w, cx))),
                )
                .child(
                    Button::new("mcp-import")
                        .accessibility_id("tuka.settings.mcp.import")
                        .small()
                        .label("导入 JSON")
                        .disabled(busy || !p.ready)
                        .on_click(cx.listener(|this, _, w, cx| this.mcp_edit(None, false, w, cx))),
                )
                .child(
                    Button::new("mcp-reload")
                        .accessibility_id("tuka.settings.mcp.reload")
                        .small()
                        .label("重新加载")
                        .disabled(busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.mcp_request(
                                "list",
                                "",
                                "",
                                String::new(),
                                current_selected.clone(),
                                current_offset,
                                cx,
                            )
                        })),
                ),
        );

        if p.list.servers.is_empty() && p.ready {
            panel = panel.child(
                v_flex()
                    .gap_1p5()
                    .p_5()
                    .rounded_xl()
                    .border_1()
                    .border_color(card_border)
                    .bg(theme.popover)
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .text_color(theme.foreground)
                            .child("尚未配置 MCP 服务"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("添加 stdio 或 Streamable HTTP 服务并在核对后「信任并启用」，普通会话即可自动发现并调用外部工具。"),
                    ),
            );
        }

        for s in &p.list.servers {
            let expanded = p.selected == s.id;
            let button = |action: &'static str,
                          label: &str,
                          body: String,
                          next_selected: String,
                          offset: usize| {
                let id = s.id.clone();
                let rev = s.revision.clone();
                Button::new(named_id(format!("mcp:{action}:{id}:{offset}:{label}")))
                    .small()
                    .label(label.to_owned())
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.mcp_request(
                            action,
                            &id,
                            &rev,
                            body.clone(),
                            next_selected.clone(),
                            offset,
                            cx,
                        )
                    }))
            };

            let (state_text, state_fg, state_bg, state_border) = server_status_meta(&s.state, cx);
            let status_badge = h_flex()
                .flex_shrink_0()
                .items_center()
                .gap_1p5()
                .px_2()
                .py_0p5()
                .rounded_full()
                .bg(state_bg)
                .border_1()
                .border_color(state_border)
                .text_xs()
                .font_medium()
                .text_color(state_fg)
                .child(div().size(px(6.)).rounded_full().bg(state_fg))
                .child(state_text);

            let title = if s.title == s.id || s.title.is_empty() {
                s.id.clone()
            } else {
                format!("{} · {}", s.id, s.title)
            };
            let tool_summary = if s.last_discovered_at.is_empty() && s.tool_count == 0 {
                "尚未探测".to_string()
            } else if !s.config.disabled_tools.is_empty() {
                format!(
                    "{} 个可用（已禁用 {}）",
                    s.tool_count,
                    s.config.disabled_tools.len()
                )
            } else {
                format!("{} 个工具", s.tool_count)
            };

            let mut row = h_flex()
                .items_center()
                .gap_2()
                .w_full()
                .min_w_0()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_semibold()
                        .text_color(theme.foreground)
                        .child(title),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(format!("{} · {}", s.config.transport, tool_summary)),
                )
                .child(status_badge);

            if s.enabled {
                // Keep current expanded selection instead of forcing a collapsed row open.
                let keep_selected = p.selected.clone();
                let keep_offset = p.offset;
                row = row.child(button(
                    "disable",
                    "禁用",
                    String::new(),
                    keep_selected,
                    keep_offset,
                ));
            }
            row = row.child(if expanded {
                Button::new("mcp-collapse")
                    .small()
                    .label("收起")
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let panel = &mut this.mcp_panel;
                        panel.selected.clear();
                        panel.schema = None;
                        panel.page = McpPage::default();
                        panel.offset = 0;
                        panel.deleting = false;
                        cx.notify();
                    }))
            } else {
                button("tools", "管理", String::new(), s.id.clone(), 0)
            });

            let mut card = v_flex()
                .id(named_id(format!("mcp-server-card:{}", s.id)))
                .accessibility_id(format!("tuka.settings.mcp.server.{}", s.id))
                .gap_3()
                .p_4()
                .rounded_xl()
                .border_1()
                .border_color(card_border)
                .bg(theme.popover)
                .child(row);

            if expanded {
                card = card.child(server_details(s, cx));
                let copy = s.clone();
                let mut actions = h_flex()
                    .items_center()
                    .gap_2()
                    .flex_wrap()
                    .child(button(
                        "test",
                        "仅测试一次",
                        json!({"confirm":true}).to_string(),
                        s.id.clone(),
                        0,
                    ))
                    .child(if s.enabled {
                        button("refresh", "刷新工具", String::new(), s.id.clone(), 0)
                    } else {
                        button(
                            "enable",
                            if s.trusted {
                                "重新启用"
                            } else {
                                "信任并启用"
                            },
                            json!({"confirm":true}).to_string(),
                            s.id.clone(),
                            0,
                        )
                        .primary()
                    })
                    .child(
                        Button::new("mcp-edit")
                            .small()
                            .label("编辑")
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.mcp_edit(Some(&copy), false, window, cx)
                            })),
                    )
                    .child(
                        Button::new("mcp-remove")
                            .small()
                            .label(if p.deleting { "取消删除" } else { "删除" })
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.mcp_panel.deleting = !this.mcp_panel.deleting;
                                cx.notify()
                            })),
                    );
                if p.deleting {
                    actions = actions.child(
                        button("delete", "确认删除", String::new(), String::new(), 0).danger(),
                    );
                }
                card = card.child(actions);

                let missing_schema_hint = p.page.tools.iter().any(|t| t.input_schema.is_none());
                let mut tools_section = v_flex()
                    .gap_2()
                    .pt_2()
                    .border_t_1()
                    .border_color(card_border);
                if p.page.tools.is_empty() {
                    let empty_hint = if s.last_discovered_at.is_empty() {
                        "尚未探测工具列表，可点击「仅测试一次」或「信任并启用」获取可用工具。"
                    } else {
                        "该服务当前未暴露任何工具。"
                    };
                    tools_section = tools_section.child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(empty_hint),
                    );
                } else {
                    tools_section = tools_section.child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .flex_wrap()
                            .child(
                                div()
                                    .text_xs()
                                    .font_medium()
                                    .text_color(theme.foreground)
                                    .child(format!("工具列表（共 {} 个）", p.page.total)),
                            )
                            .when(missing_schema_hint, |el| {
                                el.child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child("部分工具来自本地缓存，点击「刷新工具」或「仅测试一次」后可查看参数定义"),
                                )
                            }),
                    );
                }

                for t in &p.page.tools {
                    let mut disabled = s.config.disabled_tools.clone();
                    if t.disabled {
                        disabled.retain(|n| n != &t.name)
                    } else {
                        disabled.push(t.name.clone())
                    }
                    let name = t.name.clone();
                    let has_schema = t.input_schema.is_some();
                    let schema_open = p.schema.as_ref().is_some_and(|(n, _)| n == &t.name);
                    let toggle = button(
                        "disabled-tools",
                        if t.disabled { "允许" } else { "禁用" },
                        json!({"disabledTools":disabled}).to_string(),
                        s.id.clone(),
                        p.offset,
                    );
                    let desc = t.description.trim();
                    let tool_row = h_flex()
                        .items_center()
                        .gap_2()
                        .w_full()
                        .min_w_0()
                        .py_1()
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_xs()
                                        .font_family(theme.mono_font_family.clone())
                                        .font_medium()
                                        .text_color(if t.disabled {
                                            theme.muted_foreground
                                        } else {
                                            theme.foreground
                                        })
                                        .child(t.name.clone()),
                                )
                                .when(t.disabled, |el| {
                                    el.child(
                                        div()
                                            .flex_shrink_0()
                                            .px_1p5()
                                            .py_px()
                                            .rounded_sm()
                                            .bg(theme.muted)
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child("已禁用"),
                                    )
                                })
                                .when(!desc.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(format!("· {desc}")),
                                    )
                                }),
                        )
                        .child(
                            Button::new(named_id(format!("schema:{name}")))
                                .small()
                                .ghost()
                                .label(if schema_open { "收起参数" } else { "参数" })
                                .disabled(!has_schema)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let schema = this
                                        .mcp_panel
                                        .page
                                        .tools
                                        .iter()
                                        .find(|t| t.name == name)
                                        .and_then(|t| t.input_schema.as_ref());
                                    let slot = &mut this.mcp_panel.schema;
                                    *slot = if slot.as_ref().is_some_and(|(n, _)| n == &name) {
                                        None
                                    } else {
                                        Some((
                                            name.clone(),
                                            serde_json::to_string_pretty(&schema)
                                                .unwrap_or_default()
                                                .chars()
                                                .take(8192)
                                                .collect(),
                                        ))
                                    };
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .id(named_id(format!("toggle:{}", t.name)))
                                .child(toggle),
                        );
                    tools_section = tools_section.child(tool_row);
                    if let Some((n, text)) = &p.schema
                        && n == &t.name
                    {
                        let copy_text = text.clone();
                        tools_section = tools_section.child(
                            v_flex()
                                .gap_1p5()
                                .p_2p5()
                                .rounded_md()
                                .bg(theme.sidebar)
                                .border_1()
                                .border_color(card_border)
                                .child(
                                    h_flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_medium()
                                                .text_color(theme.muted_foreground)
                                                .child("输入参数 Schema"),
                                        )
                                        .child(
                                            Button::new(named_id(format!("copy-schema:{n}")))
                                                .xsmall()
                                                .ghost()
                                                .icon(Icon::new(IconName::Copy).xsmall())
                                                .label("复制")
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.write_to_clipboard(
                                                        ClipboardItem::new_string(
                                                            copy_text.clone(),
                                                        ),
                                                    );
                                                    this.set_banner("已复制工具参数 Schema", false, cx);
                                                })),
                                        ),
                                )
                                .child(
                                    div()
                                        .id(named_id(format!("schema-scroll:{n}")))
                                        .max_h(px(260.))
                                        .overflow_y_scrollbar()
                                        .font_family(theme.mono_font_family.clone())
                                        .text_xs()
                                        .text_color(theme.foreground)
                                        .child(text.clone()),
                                ),
                        );
                    }
                }

                let has_prev = p.offset > 0;
                let has_next = p.offset + p.page.tools.len() < p.page.total;
                if has_prev || has_next {
                    let start = p.offset + 1;
                    let end = p.offset + p.page.tools.len();
                    let mut pager_buttons = h_flex().items_center().gap_2();
                    if has_prev {
                        pager_buttons = pager_buttons.child(button(
                            "tools",
                            "上一页",
                            String::new(),
                            s.id.clone(),
                            p.offset.saturating_sub(25),
                        ));
                    }
                    if has_next {
                        pager_buttons = pager_buttons.child(button(
                            "tools",
                            "下一页",
                            String::new(),
                            s.id.clone(),
                            p.offset + 25,
                        ));
                    }
                    tools_section = tools_section.child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .pt_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(format!("第 {start}–{end} / 共 {} 个工具", p.page.total)),
                            )
                            .child(pager_buttons),
                    );
                }

                card = card.child(tools_section);
            }
            panel = panel.child(card);
        }
        panel.into_any_element()
    }
}
