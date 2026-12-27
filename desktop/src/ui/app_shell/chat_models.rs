use super::*;
use crate::ui::settings_view::thinking_level_label;

// Keep the large-directory filter local to the dialog; typing should not
// rebuild the workspace or clone the provider's catalog.
struct ModelSearch {
    query: Entity<InputState>,
    _change: Subscription,
    catalog: Arc<ProviderCatalog>,
    provider: String,
    choose: Rc<dyn Fn(ChatModel, &mut App)>,
}

impl Render for ModelSearch {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.query.read(cx).value().trim().to_lowercase();
        let hover = cx.theme().secondary;
        let mut rows = v_flex()
            .id("model-results")
            .max_h(px(320.))
            .overflow_y_scroll()
            .gap_1();
        let mut count = 0;
        for (i, m) in self.catalog.models.iter().enumerate() {
            if !query.is_empty()
                && !m.id.to_lowercase().contains(&query)
                && !m.name.to_lowercase().contains(&query)
            {
                continue;
            }
            count += 1;
            if count > 60 {
                rows = rows.child("请缩小筛选范围查看更多模型");
                break;
            }
            let choose = self.choose.clone();
            let choice = ChatModel {
                id: m.id.clone(),
                catalog_provider: self.provider.clone(),
                thinking_level: "auto".into(),
                thinking_levels: m.thinking_levels.clone(),
            };
            let label = if m.name.is_empty() || m.name == m.id {
                m.id.clone()
            } else {
                format!("{} · {}", m.id, m.name)
            };
            rows = rows.child(
                div()
                    .id(("result", i))
                    .px_2()
                    .py_1()
                    .cursor_pointer()
                    .truncate()
                    .hover(move |el| el.bg(hover))
                    .child(label)
                    .on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        choose(choice.clone(), cx);
                    }),
            );
        }
        if count == 0 {
            rows = rows.child("没有匹配的模型")
        }
        v_flex()
            .gap_2()
            .text_sm()
            .child(Input::new(&self.query))
            .child(rows)
    }
}

#[derive(Default)]
pub(super) struct ChatModels {
    pub names: HashMap<String, String>,
    pub defaults: HashMap<String, ChatModel>,
    pub subagents: SubagentModelsStatusMap,
    pub selection: Option<ChatModel>,
    pub dirty: bool,
    pub rejected: HashMap<String, RunSSERequest>,
    pub switch_back: HashMap<String, ChatModel>,
    // Never mix chat catalogs (saved credentials) with unsaved settings drafts.
    pub catalogs: HashMap<String, Arc<ProviderCatalog>>,
    pub workers: HashMap<String, gpui::Task<()>>,
    pub failed: std::collections::HashSet<String>,
}

impl ChatModels {
    pub fn label(&self, provider: &str) -> String {
        self.names.get(provider).cloned().unwrap_or_else(|| {
            if provider.starts_with("responses-") {
                "三方 Responses API（不可用）".into()
            } else {
                model_display_name(provider)
            }
        })
    }
    pub fn invalidate(&mut self, provider: &str) {
        self.catalogs.remove(provider);
        self.workers.remove(provider);
        self.failed.remove(provider);
    }

    pub fn restore(&mut self, selection: Option<ChatModel>) {
        self.selection = selection;
        self.dirty = false;
    }

    pub fn select(&mut self, choice: ChatModel) {
        self.selection = Some(choice);
        self.dirty = true;
    }

    // A paused queue can be reordered. Explicitly snapshot "follow settings"
    // so it cannot accidentally inherit a different queued message's choice.
    pub fn queued_selection(&self, provider: &str) -> Option<ChatModel> {
        self.queued_selection_for(provider, self.selection.as_ref())
    }

    pub fn queued_selection_for(
        &self,
        provider: &str,
        selection: Option<&ChatModel>,
    ) -> Option<ChatModel> {
        self.defaults
            .contains_key(provider)
            .then(|| selection.cloned().unwrap_or_default())
    }

    pub(super) fn supports_images(&self, provider: &str) -> Option<bool> {
        self.supports_images_for(provider, self.selection.as_ref())
    }

    pub(super) fn supports_images_for(
        &self,
        provider: &str,
        selection: Option<&ChatModel>,
    ) -> Option<bool> {
        let default = self.defaults.get(provider)?;
        let current = self.effective_for(default, selection);
        let images = self
            .catalogs
            .get(&default.catalog_provider)
            .and_then(|cat| cat.model(&current.id))
            .and_then(|m| m.supports_images);
        images.or_else(|| {
            (provider.starts_with("responses-") && current.id != default.id).then_some(false)
        })
    }

    fn effective_for<'a>(
        &'a self,
        default: &'a ChatModel,
        selection: Option<&'a ChatModel>,
    ) -> &'a ChatModel {
        selection
            .filter(|m| !m.id.is_empty())
            .unwrap_or(default)
    }

    pub(super) fn coding_badge(&self) -> Option<String> {
        let st = &self.subagents.coding;
        if st.configured.provider.is_empty() {
            return None;
        }
        if st.fallback {
            return Some("自动回退".to_owned());
        }
        let model = if !st.effective_model.is_empty() {
            st.effective_model.as_str()
        } else {
            st.effective_provider.as_str()
        };
        let short = if model.chars().count() > 20 {
            format!("{}…", model.chars().take(19).collect::<String>())
        } else {
            model.to_owned()
        };
        if st.effective_thinking_level.is_empty() || st.effective_thinking_level == "auto" {
            Some(short)
        } else {
            Some(format!(
                "{short} · {}",
                thinking_level_label(&st.effective_thinking_level)
            ))
        }
    }

    pub(super) fn subagent_menu_rows(&self) -> Vec<String> {
        let fmt_row = |label: &str, st: &SubagentModelStatus| {
            if st.configured.provider.is_empty() {
                format!("{label} · 跟随对话")
            } else if st.fallback {
                format!("{label} · 连接不可用（已回退）")
            } else {
                let model = if !st.effective_model.is_empty() {
                    st.effective_model.as_str()
                } else {
                    st.effective_provider.as_str()
                };
                let short = if model.chars().count() > 22 {
                    format!("{}…", model.chars().take(21).collect::<String>())
                } else {
                    model.to_owned()
                };
                if st.effective_thinking_level.is_empty() || st.effective_thinking_level == "auto" {
                    format!("{label} · {short}")
                } else {
                    format!(
                        "{label} · {short} ({})",
                        thinking_level_label(&st.effective_thinking_level)
                    )
                }
            }
        };
        vec![
            fmt_row("编码", &self.subagents.coding),
            fmt_row("浏览器", &self.subagents.browser),
            fmt_row("桌面操控", &self.subagents.computer),
        ]
    }
}

impl TukaApp {
    // One worker per configured identity. Dropping the task on a settings or
    // account change also prevents late responses from updating the new menu.
    pub(super) fn sync_chat_catalogs(&mut self, cx: &mut Context<Self>) {
        let models = &mut self.chat_models;
        let sources: std::collections::HashSet<_> = models
            .defaults
            .values()
            .map(|m| m.catalog_provider.clone())
            .filter(|s| !s.is_empty())
            .collect();
        models.workers.retain(|s, _| sources.contains(s));
        models.failed.retain(|s| sources.contains(s));
        models.catalogs.retain(|s, _| sources.contains(s));
        for id in sources {
            let source = id.as_str();
            if let Some(catalog) = models.catalogs.get(source)
                && !self.keys_to_clear.contains(source)
                && (!MODEL_SOURCES.contains(&source)
                    || !self
                        .settings_inputs
                        .provider_connection_dirty(source, &self.settings, cx))
            {
                let picker = self
                    .settings_inputs
                    .pickers
                    .entry(source.to_owned())
                    .or_default();
                picker.catalog.get_or_insert_with(|| catalog.clone());
            }
            if models.workers.contains_key(source) {
                continue;
            }
            let api = self.api.clone();
            let rt = self.rt.clone();
            let key = id.clone();
            let fetch = move |prefer_cache| {
                let source = key.clone();
                let api = api.clone();
                rt.spawn(async move { api.discover_models(&source, "", None, prefer_cache).await })
            };
            let mut request = fetch(true);
            let key = id.clone();
            let worker = cx.spawn(async move |this, cx| {
                let source = key.as_str();
                loop {
                    let catalog = request.await.ok().and_then(Result::ok);
                    let delay = catalog
                        .as_ref()
                        .map_or(60, |c| c.refresh_after_seconds.unwrap_or(6 * 3600));
                    if this
                        .update(cx, |this, cx| {
                            let models = &mut this.chat_models;
                            if let Some(catalog) = catalog {
                                models.failed.remove(source);
                                let catalog = Arc::new(catalog);
                                if !this.keys_to_clear.contains(source)
                                    && (!MODEL_SOURCES.contains(&source)
                                        || !this.settings_inputs.provider_connection_dirty(
                                            source,
                                            &this.settings,
                                            cx,
                                        ))
                                {
                                    let picker = this
                                        .settings_inputs
                                        .pickers
                                        .entry(source.to_owned())
                                        .or_default();
                                    if picker.pending.is_none() {
                                        picker.catalog = Some(catalog.clone());
                                        picker.error = None;
                                    }
                                }
                                models.catalogs.insert(source.to_owned(), catalog);
                            } else if models.catalogs.contains_key(source)
                                || !models.failed.insert(source.to_owned())
                            {
                                return;
                            }
                            this.notify_if_visible(cx);
                        })
                        .is_err()
                    {
                        break;
                    }
                    if delay > 0 {
                        cx.background_executor()
                            .timer(Duration::from_secs(delay))
                            .await;
                    }
                    request = fetch(false);
                }
            });
            models.workers.insert(source.to_owned(), worker);
        }
    }

    pub(super) fn render_chat_models(
        &self,
        provider: &str,
        locked: bool,
        cx: &Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        self.render_chat_models_for(provider, locked, None, cx)
    }

    pub(super) fn render_side_chat_models(
        &self,
        key: &str,
        provider: &str,
        cx: &Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        self.render_chat_models_for(provider, true, Some(key), cx)
    }

    fn render_chat_models_for(
        &self,
        provider: &str,
        locked: bool,
        side_key: Option<&str>,
        cx: &Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let models = &self.chat_models;
        let Some(default) = models.defaults.get(provider) else {
            return if locked {
                vec![
                    h_flex()
                        .gap_1()
                        .text_xs()
                        .child(model_logo_icon(provider, cx).size(px(13.)))
                        .child(models.label(provider))
                        .into_any_element(),
                ]
            } else {
                vec![]
            };
        };
        let side_state = side_key.and_then(|k| self.right_wb.side_chat_tabs.get(k));
        let selection = match side_key {
            Some(_) => side_state.and_then(|st| st.chat_model.as_ref()),
            None => models.selection.as_ref(),
        };
        let current = models.effective_for(default, selection);
        let source = default.catalog_provider.clone();
        let fixed = source == "deepseek";
        let failed = models.failed.contains(&source);
        let catalog = models.catalogs.get(&source).cloned();
        let option = catalog.as_ref().and_then(|c| c.model(&current.id));
        let hint = option
            .map(|m| m.advertised_default_thinking.clone())
            .unwrap_or_default();
        let inferred = option.map_or(!fixed && !source.starts_with("responses-"), |m| m.inferred);
        let levels = match option {
            Some(m) => m.thinking_levels.clone(),
            None if source.starts_with("responses-")
                && (catalog.is_some() || current.id != default.id) =>
            {
                vec![]
            }
            None => current.thinking_levels.clone(),
        };
        let disabled = match side_key {
            Some(_) => {
                self.models_loading
                    || self.models_error.is_some()
                    || side_state.is_none_or(|st| st.rolling_back() || st.is_loading())
            }
            None => {
                self.session_loading
                    || self.models_loading
                    || self.models_error.is_some()
                    || (!locked && self.current_vm.running)
            }
        };
        let app = cx.weak_entity();
        let sid = self.current_vm.session_id.clone();
        let side_key_owned = side_key.map(str::to_owned);
        let selected_provider = provider.to_owned();
        let snapshot = catalog.clone();
        let choose = move |choice: ChatModel, cx: &mut App| {
            let _ = app.update(cx, |this, cx| {
                let catalog_matches = !selected_provider.starts_with("responses-")
                    || snapshot.as_ref().is_none_or(|old| {
                        this.chat_models
                            .catalogs
                            .get(&selected_provider)
                            .is_some_and(|current| Arc::ptr_eq(old, current))
                    });
                if !catalog_matches {
                    return;
                }
                if let Some(key) = side_key_owned.as_deref() {
                    if let Some(st) = this.right_wb.side_chat_tabs.get_mut(key)
                        && !st.rolling_back()
                        && !st.is_loading()
                    {
                        st.chat_model = Some(choice);
                        st.chat_model_dirty = true;
                        cx.notify();
                    }
                } else if this.current_vm.session_id == sid
                    && this.selected_model == selected_provider
                    && !this.session_loading
                {
                    this.chat_models.select(choice);
                    cx.notify();
                }
            });
        };
        let choose_model = choose.clone();
        let promote = self.api.caps().can("editSettings") && !self.settings_saving;
        let can_open_settings = self.api.remote.is_none() || self.api.caps().can("editSettings");
        let subagent_rows = models.subagent_menu_rows();
        let target_for_settings = cx.weak_entity();
        let target = cx.weak_entity();
        let selected = provider.to_owned();
        let choice = current.clone();
        let label = self.api.label();
        let id = current.id.clone();
        let follows_default = selection.is_none_or(|m| m.id.is_empty());
        let default_label = format!(
            "跟随设置 · {} · {}",
            default.id,
            thinking_level_label(&default.thinking_level)
        );
        let provider_name = models.label(provider);
        let short_id = if id.chars().count() > 24 {
            format!("{}…", id.chars().take(23).collect::<String>())
        } else {
            id.clone()
        };
        let short_id = if locked && provider.starts_with("responses-") {
            format!(
                "{short_id} · {}",
                provider_name.split(" · ").next().unwrap_or_default()
            )
        } else {
            short_id
        };
        let model_btn_id: SharedString = match side_key {
            Some(key) => format!("sc-model-id:{key}").into(),
            None => "chat-model-id".into(),
        };
        let effort_btn_id: SharedString = match side_key {
            Some(key) => format!("sc-thinking-level:{key}").into(),
            None => "chat-thinking-level".into(),
        };
        let model_a11y_id = match side_key {
            Some(key) => format!("tuka.side-chat.{key}.model-id"),
            None => "tuka.chat.model-id".to_string(),
        };
        let effort_a11y_id = match side_key {
            Some(key) => format!("tuka.side-chat.{key}.thinking-level"),
            None => "tuka.chat.thinking-level".to_string(),
        };
        let model = Button::new(model_btn_id)
            .accessibility_id(model_a11y_id)
            .accessibility_label(format!("{provider_name} 对话模型：{id}"))
            .secondary()
            .small()
            .rounded_full()
            .when(locked, |b| b.icon(model_logo_icon(provider, cx)))
            .label(short_id)
            .dropdown_caret(true)
            .disabled(disabled)
            .dropdown_menu(move |mut menu, _, _| {
                menu = menu
                    .check_side(Side::Right)
                    .scrollable(true)
                    .max_h(px(320.))
                    .label(format!("{provider_name} · 当前对话"));
                if promote {
                    let target = target.clone();
                    let selected = selected.clone();
                    let choice = choice.clone();
                    menu = menu.item(
                        PopupMenuItem::new(format!("将当前模型和思考强度设为「{label}」默认值"))
                            .on_click(move |_, _, cx| {
                                let _ = target.update(cx, |a, cx| {
                                    if a.settings_saving {
                                        return;
                                    }
                                    a.settings_saving = true;
                                    let api = a.api.clone();
                                    let selected = selected.clone();
                                    let choice = choice.clone();
                                    let job = a.rt.spawn(async move {
                                        api.update_model_choice(&selected, &choice).await
                                    });
                                    cx.spawn(async move |this, cx| {
                                        let result = job.await;
                                        let _ = this.update(cx, |a, cx| {
                                            a.settings_saving = false;
                                            match result {
                                                Ok(Ok(())) => {
                                                    a.instances.refresh = true;
                                                    a.set_banner(
                                                        "已更新目标实例的默认模型与思考强度",
                                                        false,
                                                        cx,
                                                    )
                                                }
                                                Ok(Err(e)) => a.set_banner(e.to_string(), true, cx),
                                                _ => a.set_banner(
                                                    "更新结果待确认，请刷新设置",
                                                    true,
                                                    cx,
                                                ),
                                            }
                                            cx.notify()
                                        });
                                    })
                                    .detach();
                                });
                            }),
                    );
                }
                let reset = choose_model.clone();
                menu = menu.item(
                    PopupMenuItem::new(default_label.clone())
                        .checked(follows_default)
                        .on_click(move |_, _, cx| reset(ChatModel::default(), cx)),
                );
                if !fixed && catalog.is_none() {
                    menu = menu.label(if failed {
                        "模型列表暂不可用，将自动重试"
                    } else {
                        "正在加载模型列表…"
                    });
                }
                if let Some(catalog) = &catalog {
                    menu = menu.separator();
                    if source.starts_with("responses-") && catalog.models.len() > 20 {
                        let provider = source.clone();
                        let options = catalog.clone();
                        let on_select = choose_model.clone();
                        menu = menu.item(
                            PopupMenuItem::new(format!(
                                "搜索全部 {} 个模型…",
                                options.models.len()
                            ))
                            .on_click(move |_, window, cx| {
                                let query = cx.new(|cx| {
                                    InputState::new(window, cx).placeholder("按 ID 或名称筛选")
                                });
                                let view = cx.new(|cx| ModelSearch {
                                    _change: cx.subscribe(
                                        &query,
                                        |_, _, event: &InputEvent, cx| {
                                            if matches!(event, InputEvent::Change) {
                                                cx.notify()
                                            }
                                        },
                                    ),
                                    query: query.clone(),
                                    catalog: options.clone(),
                                    provider: provider.clone(),
                                    choose: Rc::new(on_select.clone()),
                                });
                                window.open_dialog(cx, move |dialog, _, _| {
                                    dialog.title("选择模型").w(px(520.)).child(view.clone())
                                });
                                query.focus_handle(cx).focus(window, cx);
                            }),
                        );
                    }
                    let limit = if source.starts_with("responses-") {
                        20
                    } else {
                        usize::MAX
                    };
                    for m in catalog.models.iter().take(limit) {
                        let choose = choose_model.clone();
                        let choice = ChatModel {
                            id: m.id.clone(),
                            thinking_level: m.default_thinking.clone(),
                            thinking_levels: m.thinking_levels.clone(),
                            catalog_provider: source.clone(),
                        };
                        menu = menu.item(
                            PopupMenuItem::new({
                                m.context_label().map_or_else(
                                    || m.id.clone(),
                                    |label| format!("{} · {label}", m.id),
                                )
                            })
                            .checked(!follows_default && m.id == id)
                            .on_click(move |_, _, cx| choose(choice.clone(), cx)),
                        );
                    }
                }
                if !subagent_rows.is_empty() {
                    menu = menu.separator().label("子代理模型（点击去设置）");
                    for row in &subagent_rows {
                        if can_open_settings {
                            let target_open = target_for_settings.clone();
                            menu = menu.item(PopupMenuItem::new(row.clone()).on_click(
                                move |_, _, cx| {
                                    let _ = target_open.update(cx, |a, cx| {
                                        a.open_settings_tab(SettingsTab::Models, cx);
                                    });
                                },
                            ));
                        } else {
                            menu = menu.item(PopupMenuItem::new(row.clone()).disabled(true));
                        }
                    }
                }
                menu
            });
        let mut current = current.clone();
        if provider.starts_with("responses-") && !levels.contains(&current.thinking_level) {
            current.thinking_level = "auto".into();
        }
        let effort = Button::new(effort_btn_id)
            .accessibility_id(effort_a11y_id)
            .accessibility_label(format!(
                "思考强度：{}",
                thinking_level_label(&current.thinking_level)
            ))
            .secondary()
            .small()
            .rounded_full()
            .label(format!(
                "思考 · {}",
                thinking_level_label(&current.thinking_level)
            ))
            .dropdown_caret(true)
            .disabled(disabled)
            .dropdown_menu(move |mut menu, _, _| {
                menu = menu.check_side(Side::Right).label(if inferred {
                    "思考强度（推断，部分模型可能不支持）"
                } else {
                    "思考强度"
                });
                for level in levels
                    .iter()
                    .map(String::as_str)
                    .chain((!fixed).then_some("auto"))
                {
                    let choose = choose.clone();
                    let mut choice = current.clone();
                    choice.thinking_level = level.to_string();
                    let label = if level == "auto" {
                        if hint.is_empty() {
                            "自动".to_owned()
                        } else {
                            format!("自动 · 服务端默认 {hint}")
                        }
                    } else {
                        format!("{} · {level}", thinking_level_label(level))
                    };
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .checked(current.thinking_level == level)
                            .on_click(move |_, _, cx| choose(choice.clone(), cx)),
                    );
                }
                menu
            });
        vec![model.into_any_element(), effort.into_any_element()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_model_uses_each_connections_own_image_capability() {
        let mut models = ChatModels::default();
        for (id, images) in [("responses-a", true), ("responses-b", false)] {
            models.defaults.insert(
                id.into(),
                ChatModel {
                    id: "same".into(),
                    catalog_provider: id.into(),
                    ..Default::default()
                },
            );
            let catalog=serde_json::from_value(json!({"defaultModel":"same","models":[{"id":"same","supportsImages":images,"defaultThinking":"auto","inferred":false}]})).unwrap();
            models.catalogs.insert(id.into(), Arc::new(catalog));
        }
        assert_eq!(models.supports_images("responses-a"), Some(true));
        assert_eq!(models.supports_images("responses-b"), Some(false));
        models.select(ChatModel {
            id: "unknown".into(),
            ..Default::default()
        });
        assert_eq!(models.supports_images("responses-a"), Some(false));
        models.invalidate("responses-a");
        assert_eq!(models.supports_images("responses-b"), Some(false));
    }

    #[test]
    fn image_support_follows_the_selected_go_model() {
        let mut models = ChatModels::default();
        models.defaults.insert(
            "opencode-go".into(),
            ChatModel {
                id: "flash".into(),
                catalog_provider: "opencode-go".into(),
                ..Default::default()
            },
        );
        let catalog = serde_json::from_value(json!({
            "defaultModel":"flash", "models":[
                {"id":"flash","supportsImages":true,"defaultThinking":"high","inferred":false},
                {"id":"text","supportsImages":false,"defaultThinking":"auto","inferred":false}
            ]
        }))
        .unwrap();
        models
            .catalogs
            .insert("opencode-go".into(), Arc::new(catalog));
        assert_eq!(models.supports_images("opencode-go"), Some(true));
        models.select(ChatModel {
            id: "text".into(),
            ..Default::default()
        });
        assert_eq!(models.supports_images("opencode-go"), Some(false));
    }

    #[test]
    fn restore_and_reset_are_distinct_from_inheriting_the_session() {
        let defaults: ModelsResponse = serde_json::from_value(json!({
            "models": [{"name":"openai","chatModel":{
                "id":"configured", "catalogProvider":"openaiOAuth",
                "thinkingLevel":"high", "thinkingLevels":null
            }}]
        }))
        .unwrap();
        let default = defaults.models[0].chat_model.as_ref().unwrap();
        let detail: SessionDetailResponse = serde_json::from_value(json!({
            "session":{"id":"a","title":"chat","updatedAt":"now","model":"openai"},
            "chatModel":{"id":"custom","thinkingLevel":"low","thinkingLevels":["low","high"]}
        }))
        .unwrap();
        let mut models = ChatModels::default();
        models.defaults.insert("openai".into(), default.clone());
        assert_eq!(
            models.queued_selection("openai"),
            Some(ChatModel::default())
        );
        assert!(models.queued_selection("unknown").is_none());
        models.restore(detail.chat_model);
        assert_eq!(models.effective_for(default, models.selection.as_ref()).id, "custom");
        assert!(!models.dirty);
        let mut choice = models.effective_for(default, models.selection.as_ref()).clone();
        choice.thinking_level = "high".into();
        models.select(choice);
        assert!(models.dirty);
        assert_eq!(
            json!(models.selection),
            json!({"id":"custom","thinkingLevel":"high"})
        );
        models.select(ChatModel::default());
        assert_eq!(models.effective_for(default, models.selection.as_ref()), default);
        assert_eq!(json!(models.selection), json!({"id":"","thinkingLevel":""}));
        models.restore(None);
        assert!(models.selection.is_none());
        assert_eq!(models.effective_for(default, models.selection.as_ref()), default);
    }

    #[test]
    fn invalidating_one_provider_keeps_other_catalogs_and_aliases() {
        let mut models = ChatModels::default();
        let catalog = Arc::new(serde_json::from_value::<ProviderCatalog>(json!({
            "defaultModel": "latest",
            "models": [{"id":"gpt-fixture","aliases":["latest"],"defaultThinking":"high","inferred":false}]
        })).unwrap());
        models.catalogs.insert("deepseek".into(), catalog.clone());
        models.catalogs.insert("openai".into(), catalog);
        models.failed.insert("deepseek".into());
        models.failed.insert("grok".into());
        models.invalidate("deepseek");
        assert!(!models.catalogs.contains_key("deepseek"));
        assert!(!models.failed.contains("deepseek"));
        assert!(models.failed.contains("grok"));
        assert_eq!(
            models.catalogs["openai"].model("latest").unwrap().id,
            "gpt-fixture"
        );
    }

    #[test]
    fn per_session_chat_model_selection_is_isolated_from_global_selection() {
        let mut models = ChatModels::default();
        models.defaults.insert(
            "opencode-go".into(),
            ChatModel {
                id: "flash".into(),
                catalog_provider: "opencode-go".into(),
                thinking_level: "low".into(),
                ..Default::default()
            },
        );
        let catalog = serde_json::from_value(json!({
            "defaultModel": "flash",
            "models": [
                {"id": "flash", "supportsImages": true, "defaultThinking": "low", "inferred": false},
                {"id": "reasoner", "supportsImages": false, "defaultThinking": "high", "inferred": false}
            ]
        }))
        .unwrap();
        models
            .catalogs
            .insert("opencode-go".into(), Arc::new(catalog));
        // Main session stays on default (flash, supports images).
        assert_eq!(models.supports_images("opencode-go"), Some(true));
        // Side chat selects reasoner (high, no images) without mutating main selection.
        let side_choice = ChatModel {
            id: "reasoner".into(),
            catalog_provider: "opencode-go".into(),
            thinking_level: "high".into(),
            ..Default::default()
        };
        assert_eq!(
            models.supports_images_for("opencode-go", Some(&side_choice)),
            Some(false)
        );
        assert_eq!(
            models.queued_selection_for("opencode-go", Some(&side_choice)),
            Some(side_choice)
        );
        assert_eq!(models.supports_images("opencode-go"), Some(true));
        assert_eq!(
            models.queued_selection("opencode-go"),
            Some(ChatModel::default())
        );
    }
}
