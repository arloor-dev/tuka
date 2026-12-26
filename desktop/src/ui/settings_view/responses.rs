use super::*;
use gpui_component::{
    input::InputEvent,
    menu::{DropdownMenu, PopupMenuItem},
};
use serde_json::{Value, json};
use std::hash::{DefaultHasher, Hash, Hasher};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubagentRole {
    Coding,
    Browser,
    Computer,
}

#[derive(Default)]
pub struct ConnectionsEditor {
    pub drafts: Vec<ConnectionDraft>,
    pub active: String,
    pub search: Option<Vec<SearchSource>>,
    pub subagent_models: Option<SubagentModelsConfig>,
    pub confirm: Option<(String, bool)>,
}

#[derive(Clone)]
pub enum ConnectionAction {
    Edit(String),
    Add,
    Cancel(String),
    CancelConfirm,
    Default(String),
    Disable(String, bool),
    Fetch(String),
    Level(String, String),
    ToggleLimits(String),
    ToggleCatalogKey(String),
    ToggleHostedTool(String, String),
    Search(Vec<SearchSource>),
    ResetSearch,
    SubagentModel(SubagentRole, SubagentModelSpec),
}

pub struct ConnectionDraft {
    pub id: String,
    original: ResponsesConnection,
    name: Entity<InputState>,
    base: Entity<InputState>,
    catalog_url: Entity<InputState>,
    authorized_catalog: Option<String>,
    key: Entity<InputState>,
    model: Entity<InputState>,
    input: Entity<InputState>,
    output: Entity<InputState>,
    show_limits: bool,
    hosted_tools: Vec<String>,
    pub remove: bool,
    pub clear: bool,
    pub level: Option<(String, String)>,
    _subs: Vec<gpui::Subscription>,
}

fn text(input: &Entity<InputState>, cx: &App) -> String {
    input.read(cx).value().trim().to_owned()
}

fn cross_origin_catalog(base: &str, catalog: &str) -> bool {
    let (Ok(base), Ok(catalog)) = (reqwest::Url::parse(base), reqwest::Url::parse(catalog)) else {
        return false;
    };
    base.origin() != catalog.origin()
}

impl ConnectionDraft {
    pub fn new<T: 'static>(
        id: String,
        original: ResponsesConnection,
        window: &mut Window,
        cx: &mut Context<T>,
    ) -> Self {
        let mut subs = vec![];
        let mut field = |value: &str, placeholder: &'static str, masked: bool| {
            let entity = cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(masked)
                    .default_value(value.to_owned())
                    .placeholder(placeholder)
            });
            subs.push(cx.subscribe(&entity, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify()
                }
            }));
            entity
        };
        let limit = |n: u64| if n == 0 { String::new() } else { n.to_string() };
        Self {
            id,
            name: field(&original.name, "如：公司网关 / 本地反代", false),
            base: field(&original.base_url, "https://…/v1", false),
            authorized_catalog: original
                .catalog_send_key
                .then(|| original.catalog_url.clone()),
            catalog_url: field(
                &original.catalog_url,
                "填写完整目录地址，可带查询参数",
                false,
            ),
            key: field(
                "",
                if original.has_api_key {
                    "留空保持现有密钥"
                } else {
                    "Bearer API Key"
                },
                true,
            ),
            model: field(&original.model, "拉取选择或手动填写模型 ID", false),
            input: field(&limit(original.max_input_tokens), "自动", false),
            output: field(&limit(original.max_output_tokens), "自动", false),
            show_limits: original.max_input_tokens > 0 || original.max_output_tokens > 0,
            hosted_tools: original.hosted_tools.clone(),
            original,
            remove: false,
            clear: false,
            level: None,
            _subs: subs,
        }
    }

    pub fn display_name(&self, cx: &App) -> String {
        text(&self.name, cx)
    }

    pub fn current_model(&self, cx: &App) -> String {
        text(&self.model, cx)
    }

    pub fn current_effort(&self, cx: &App) -> String {
        self.effort(cx)
    }

    pub fn has_saved_key(&self) -> bool {
        self.original.has_api_key
    }

    pub fn has_new_key(&self, cx: &App) -> bool {
        !text(&self.key, cx).is_empty()
    }

    pub fn is_dirty(&self, cx: &App) -> bool {
        self.original.id.is_empty()
            || self.remove
            || self.clear
            || !matches!(self.patch(cx), Ok(None))
    }

    pub fn toggle_limits(&mut self, window: &mut Window, cx: &mut App) {
        self.show_limits = !self.show_limits;
        if !self.show_limits {
            for field in [&self.input, &self.output] {
                if !field.read(cx).value().is_empty() {
                    field.update(cx, |state, cx| state.set_value("", window, cx));
                }
            }
        }
    }

    pub fn cross_origin(&self, cx: &App) -> bool {
        cross_origin_catalog(&text(&self.base, cx), &text(&self.catalog_url, cx))
    }
    pub fn send_catalog_key(&self, cx: &App) -> bool {
        self.authorized_catalog
            .as_ref()
            .is_some_and(|url| *url == text(&self.catalog_url, cx))
            && self.cross_origin(cx)
    }
    pub fn toggle_catalog_key(&mut self, cx: &App) {
        self.authorized_catalog = (!self.send_catalog_key(cx)).then(|| text(&self.catalog_url, cx));
    }
    pub fn probe(&self, cx: &App) -> (String, String, Option<String>, Option<String>) {
        let key = text(&self.key, cx);
        let catalog = text(&self.catalog_url, cx);
        if self.original.id.is_empty() || !key.is_empty() || self.catalog_changed(cx) {
            (
                "third-party-responses".into(),
                key,
                Some(text(&self.base, cx)),
                Some(catalog),
            )
        } else {
            (self.id.clone(), key, None, None)
        }
    }

    pub fn catalog_changed(&self, cx: &App) -> bool {
        text(&self.catalog_url, cx) != self.original.catalog_url
            || self.send_catalog_key(cx) != self.original.catalog_send_key
    }

    pub fn fingerprint(&self, cx: &App) -> Option<u64> {
        let (source, key, base, catalog) = self.probe(cx);
        base.map(|url| {
            let mut hash = DefaultHasher::new();
            (source, key, url, catalog, self.send_catalog_key(cx)).hash(&mut hash);
            hash.finish()
        })
    }

    pub fn set_effort(&mut self, level: String, cx: &App) {
        self.level = Some((text(&self.model, cx), level))
    }

    pub fn has_hosted_tool(&self, tool: &str) -> bool {
        self.hosted_tools.iter().any(|item| item == tool)
    }

    pub fn toggle_hosted_tool(&mut self, tool: &str) {
        if let Some(pos) = self.hosted_tools.iter().position(|item| item == tool) {
            self.hosted_tools.remove(pos);
        } else {
            self.hosted_tools.push(tool.to_owned());
        }
    }

    fn effort(&self, cx: &App) -> String {
        let id = text(&self.model, cx);
        if let Some((m, l)) = &self.level
            && m == &id
        {
            return l.clone();
        };
        if id == self.original.model && !self.original.thinking_level.is_empty() {
            return self.original.thinking_level.clone();
        };
        "auto".into()
    }

    fn patch(&self, cx: &App) -> Result<Option<Value>, &'static str> {
        let old = &self.original;
        let create = old.id.is_empty();
        let mut v = json!({});
        let id = text(&self.model, cx);
        let level = self.effort(cx);
        if create || text(&self.name, cx) != old.name {
            v["name"] = json!(text(&self.name, cx))
        }
        if create {
            v["baseUrl"] = json!(text(&self.base, cx))
        }
        let catalog = text(&self.catalog_url, cx);
        if catalog != old.catalog_url {
            v["catalogUrl"] = json!(catalog);
        }
        if self.catalog_changed(cx) {
            v["catalogSendKey"] = json!(self.send_catalog_key(cx));
        }
        if create || id != old.model {
            v["model"] = json!(id)
        }
        if create || id != old.model || level != old.thinking_level {
            v["thinkingLevel"] = json!(level)
        }
        if self.clear {
            v["clearApiKey"] = json!(true)
        } else if !text(&self.key, cx).is_empty() {
            v["apiKey"] = json!(text(&self.key, cx))
        }
        for (key, input, n) in [
            ("maxInputTokens", &self.input, old.max_input_tokens),
            ("maxOutputTokens", &self.output, old.max_output_tokens),
        ] {
            let s = text(input, cx);
            let next = if s.is_empty() {
                0
            } else {
                s.parse::<u64>()
                    .ok()
                    .filter(|n| *n <= 100_000_000)
                    .ok_or("输入和输出上限须为 0–100000000 的整数")?
            };
            if next != n {
                v[key] = json!(next)
            }
        }
        if (create && !self.hosted_tools.is_empty()) || self.hosted_tools != old.hosted_tools {
            v["hostedTools"] = json!(self.hosted_tools);
        }
        if v == json!({}) {
            return Ok(None);
        };
        if !create {
            v["id"] = json!(old.id)
        };
        Ok(Some(v))
    }
}

impl ConnectionsEditor {
    pub fn draft(&self, id: &str) -> Option<&ConnectionDraft> {
        self.drafts.iter().find(|d| d.id == id)
    }

    pub fn dirty(&self, cx: &App) -> bool {
        self.search.is_some()
            || self.subagent_models.is_some()
            || self
                .drafts
                .iter()
                .any(|d| d.remove || !matches!(d.patch(cx), Ok(None)))
    }

    pub fn apply(&self, payload: &mut Value, cx: &App) -> Result<(), &'static str> {
        let (mut create, mut update, mut remove) = (vec![], vec![], vec![]);
        for d in &self.drafts {
            if d.remove {
                remove.push(&d.id)
            } else if let Some(patch) = d.patch(cx)? {
                if d.original.id.is_empty() {
                    if patch.get("apiKey").is_none()
                        || text(&d.name, cx).is_empty()
                        || text(&d.base, cx).is_empty()
                        || text(&d.model, cx).is_empty()
                    {
                        return Err("请填写三方 Responses API 连接名称、API 根地址、密钥和模型 ID");
                    };
                    create.push(patch)
                } else {
                    update.push(patch)
                }
            }
        }
        if !(create.is_empty() && update.is_empty() && remove.is_empty()) {
            payload["thirdPartyResponses"] =
                json!({"create":create,"update":update,"remove":remove})
        }
        if let Some(sources) = &self.search {
            payload["webSearch"] = json!({"sources":sources})
        };
        if let Some(sub) = &self.subagent_models {
            let role_json = |s: &SubagentModelSpec| {
                json!({
                    "provider": s.provider,
                    "model": s.model,
                    "thinkingLevel": s.thinking_level,
                })
            };
            payload["subagentModels"] = json!({
                "coding": role_json(&sub.coding),
                "browser": role_json(&sub.browser),
                "computer": role_json(&sub.computer),
            });
        }
        Ok(())
    }
}

fn render_pill(
    label: impl Into<SharedString>,
    bg: gpui::Hsla,
    text_color: gpui::Hsla,
    border_color: gpui::Hsla,
) -> AnyElement {
    div()
        .flex_shrink_0()
        .px_2()
        .py_0p5()
        .rounded_full()
        .bg(bg)
        .border_1()
        .border_color(border_color)
        .text_xs()
        .font_medium()
        .text_color(text_color)
        .child(label.into())
        .into_any_element()
}

fn render_dot_pill(
    label: impl Into<SharedString>,
    dot_color: gpui::Hsla,
    bg: gpui::Hsla,
    text_color: gpui::Hsla,
    border_color: gpui::Hsla,
    semibold: bool,
) -> AnyElement {
    let mut pill = h_flex()
        .flex_shrink_0()
        .items_center()
        .gap_1p5()
        .px_2()
        .py_0p5()
        .rounded_full()
        .bg(bg)
        .border_1()
        .border_color(border_color)
        .text_xs()
        .text_color(text_color);
    pill = if semibold {
        pill.font_semibold()
    } else {
        pill.font_medium()
    };
    pill.child(div().size(px(6.)).flex_shrink_0().rounded_full().bg(dot_color))
        .child(label.into())
        .into_any_element()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SearchHeaderTone {
    Active,
    Pending,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SearchRowRole {
    ActiveNow,
    ActiveAfterSave,
    Standby { was_saved_active: bool },
    Unconfigured,
    Disabled { was_saved_active: bool },
}

#[derive(Debug, PartialEq, Eq)]
struct SearchPanelSummary {
    header_tone: SearchHeaderTone,
    header_label: String,
    pending_change: bool,
    search_policy_dirty: bool,
    rows: Vec<SearchRowRole>,
    notice: Option<String>,
}

fn compute_search_panel_summary(
    view: &SearchView,
    draft_sources: Option<&[SearchSource]>,
    search_configured: &[(&str, bool, bool)],
) -> SearchPanelSummary {
    let sources = draft_sources.unwrap_or(&view.sources);
    let is_next_configured = |id: &str| -> bool {
        if let Some((_, will_be_configured, cred_dirty)) =
            search_configured.iter().find(|(key, _, _)| *key == id)
        {
            if *cred_dirty {
                return *will_be_configured;
            }
            return view
                .available
                .as_ref()
                .map_or(*will_be_configured, |ids| ids.iter().any(|x| x == id));
        }
        view.available
            .as_ref()
            .is_some_and(|ids| ids.iter().any(|x| x == id))
    };
    let is_saved_configured = |id: &str| -> bool {
        if let Some(ids) = view.available.as_ref() {
            return ids.iter().any(|x| x == id);
        }
        if !view.active.is_empty() && view.active == id {
            return true;
        }
        search_configured
            .iter()
            .find(|(key, _, _)| *key == id)
            .is_some_and(|(_, will_be, dirty)| !*dirty && *will_be)
    };

    let saved_active_id: Option<&str> = if !view.active.is_empty() {
        Some(view.active.as_str())
    } else if view.available.is_some() {
        None
    } else {
        view.sources
            .iter()
            .find(|s| s.enabled && is_saved_configured(&s.id))
            .map(|s| s.id.as_str())
    };
    let next_active_id: Option<&str> = sources
        .iter()
        .find(|s| s.enabled && is_next_configured(&s.id))
        .map(|s| s.id.as_str());

    let search_policy_dirty = draft_sources.is_some();
    let provider_avail_dirty = sources
        .iter()
        .any(|s| is_saved_configured(&s.id) != is_next_configured(&s.id));
    let effective_changed = saved_active_id != next_active_id;
    let pending_change = search_policy_dirty || provider_avail_dirty || effective_changed;
    let winner_pending = effective_changed || (search_policy_dirty && !view.unified);

    let old_label = saved_active_id.map(deepseek_web_search_provider_label);
    let new_label = next_active_id.map(deepseek_web_search_provider_label);

    let (header_tone, header_label) = if pending_change {
        match new_label {
            Some(label) if winner_pending => (
                SearchHeaderTone::Pending,
                format!("未保存 · 将生效：{label}"),
            ),
            Some(label) => (
                SearchHeaderTone::Pending,
                format!("未保存 · 仍使用：{label}"),
            ),
            None => (
                SearchHeaderTone::Pending,
                "未保存 · 将无可用来源".to_string(),
            ),
        }
    } else {
        match new_label {
            Some(label) => (SearchHeaderTone::Active, format!("当前生效：{label}")),
            None => (SearchHeaderTone::Unavailable, "无可用来源".to_string()),
        }
    };

    let rows = sources
        .iter()
        .map(|s| {
            let is_next_active = next_active_id == Some(s.id.as_str());
            let was_saved_active = pending_change
                && effective_changed
                && saved_active_id == Some(s.id.as_str())
                && !is_next_active;
            if is_next_active {
                if winner_pending {
                    SearchRowRole::ActiveAfterSave
                } else {
                    SearchRowRole::ActiveNow
                }
            } else if !s.enabled {
                SearchRowRole::Disabled { was_saved_active }
            } else if is_next_configured(&s.id) {
                SearchRowRole::Standby { was_saved_active }
            } else {
                SearchRowRole::Unconfigured
            }
        })
        .collect();

    let notice = if pending_change {
        Some(match (old_label, new_label) {
            (Some(old), Some(new)) if old != new => format!(
                "尚未保存：当前仍使用「{old}」，点击底部「保存并生效」后将切换为「{new}」。"
            ),
            (None, Some(new)) => {
                format!("尚未保存：当前无可用来源，点击底部「保存并生效」后将启用「{new}」。")
            }
            (Some(old), None) => format!(
                "尚未保存：当前仍使用「{old}」，点击底部「保存并生效」后将无可用搜索来源（普通对话不受影响）。"
            ),
            (Some(cur), Some(_)) => {
                if !view.unified && search_policy_dirty {
                    format!(
                        "尚未保存：将统一联网搜索策略并继续使用「{cur}」，请点击底部「保存并生效」。"
                    )
                } else if search_policy_dirty {
                    format!(
                        "尚未保存：排序或开关已修改（仍将使用「{cur}」），请点击底部「保存并生效」。"
                    )
                } else {
                    format!(
                        "模型凭据尚未保存：保存后仍将使用「{cur}」，请点击底部「保存并生效」。"
                    )
                }
            }
            (None, None) => {
                if search_policy_dirty {
                    "尚未保存：当前没有已启用且已配置的联网搜索来源（普通对话不受影响），请点击底部「保存并生效」。".to_string()
                } else {
                    "模型凭据尚未保存：保存后仍无可用联网搜索来源（普通对话不受影响），请点击底部「保存并生效」。".to_string()
                }
            }
        })
    } else if next_active_id.is_none() {
        Some("当前没有已启用且已配置的联网搜索来源，普通对话不受影响。".to_string())
    } else {
        None
    };

    SearchPanelSummary {
        header_tone,
        header_label,
        pending_change,
        search_policy_dirty,
        rows,
        notice,
    }
}

fn default_search_sources() -> Vec<SearchSource> {
    vec![
        SearchSource {
            id: "deepseek_native".into(),
            enabled: true,
        },
        SearchSource {
            id: "openai".into(),
            enabled: true,
        },
        SearchSource {
            id: "gemini".into(),
            enabled: true,
        },
        SearchSource {
            id: "grok".into(),
            enabled: true,
        },
    ]
}

// Catalog values belong to the selected model, never to the saved connection caps.
fn model_limits_label(limits: &TokenLimits) -> String {
    let mut parts = Vec::new();
    for (label, value) in [
        ("共享上下文", limits.context_window),
        ("最大输入", limits.input_token_limit),
        ("最大输出", limits.output_token_limit),
    ] {
        if let Ok(value @ 1..) = i64::try_from(value) {
            let tokens = crate::ui::chat_view::format_exact_tokens(value);
            parts.push(format!("{label} {tokens}"));
        }
    }
    if parts.is_empty() {
        return "模型未声明 token 上限".into();
    }
    format!("模型上限（tokens）  {}", parts.join("  ·  "))
}

pub(super) fn connections_panel<T: 'static>(
    settings: &PublicSettings,
    inputs: &SettingsInputs,
    default: &str,
    is_remote: bool,
    handle: impl Fn(&mut T, ConnectionAction, &mut Window, &mut Context<T>) + Copy + 'static,
    cx: &Context<T>,
) -> AnyElement {
    use ConnectionAction::*;
    let theme = cx.theme();
    let is_dark = theme.mode.is_dark();
    let quiet = crate::ui::theme::quiet_text(is_dark);
    let card_border = crate::ui::theme::subtle_card_border(is_dark);
    let soft_alpha = if is_dark { 0.16 } else { 0.10 };
    let editor = &inputs.connections;

    let configured_count = settings
        .third_party_responses
        .iter()
        .filter(|c| {
            let d = editor.draft(&c.id);
            !d.is_some_and(|d| d.remove || d.clear)
                && (c.has_api_key || d.is_some_and(|d| d.has_new_key(cx)))
        })
        .count();

    let badge_text = if configured_count > 0 {
        format!("已配置 {configured_count} 个")
    } else {
        "未配置".to_string()
    };
    let header_right = h_flex()
        .items_center()
        .gap_2()
        .child(render_config_badge(configured_count > 0, &badge_text, cx))
        .child(
            Button::new(named_id("responses.add"))
                .secondary()
                .xsmall()
                .icon(Icon::new(IconName::Plus).xsmall())
                .label("添加连接")
                .on_click(cx.listener(move |t, _, w, cx| handle(t, Add, w, cx))),
        )
        .into_any_element();

    let mut card = render_section_card_with_header(
        "models.responses",
        "三方 Responses API",
        "填写含版本路径的 API 根地址（127.0.0.1 指运行 tukad 的主机）。更换地址请新建连接，旧会话不会迁移。",
        Some(model_logo_badge("third-party-responses", cx)),
        Some(header_right),
        cx,
    );

    let items: Vec<(String, &ResponsesConnection)> = settings
        .third_party_responses
        .iter()
        .map(|c| (c.id.clone(), c))
        .chain(
            editor
                .drafts
                .iter()
                .filter(|d| d.original.id.is_empty())
                .map(|d| (d.id.clone(), &d.original)),
        )
        .collect();

    if items.is_empty() {
        card = card.child(
            div()
                .w_full()
                .p_3()
                .rounded(px(10.))
                .bg(theme.muted.opacity(if is_dark { 0.35 } else { 0.55 }))
                .border_1()
                .border_color(card_border)
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("尚未添加三方 Responses API。点击右上角「添加连接」接入自定义兼容 OpenAI Responses API 的模型服务。"),
        );
        return card.into_any_element();
    }

    for (id, c) in items {
        let draft = editor.draft(&id);
        let is_new = c.id.is_empty();
        let removed = draft.is_some_and(|d| d.remove);
        let disabled = draft.is_some_and(|d| d.clear);
        let expanded = editor.active == id && !removed && !disabled;
        let is_dirty = draft.is_some_and(|d| d.is_dirty(cx));
        let is_default = id == default && !removed && !disabled && !is_new;
        let has_hosted_web_search = draft
            .map(|d| d.has_hosted_tool("web_search"))
            .unwrap_or_else(|| c.hosted_tools.iter().any(|t| t == "web_search"));

        let display_name = draft
            .map(|d| text(&d.name, cx))
            .unwrap_or_else(|| c.name.clone());
        let display_name = if display_name.is_empty() {
            "未命名连接".to_string()
        } else {
            display_name
        };
        let model_val = draft
            .map(|d| text(&d.model, cx))
            .unwrap_or_else(|| c.model.clone());
        let base_val = if is_new {
            draft.map(|d| text(&d.base, cx)).unwrap_or_default()
        } else {
            c.base_url.clone()
        };
        let subtitle = match (model_val.is_empty(), base_val.is_empty()) {
            (false, false) => format!("{model_val} · {base_val}"),
            (false, true) => model_val.clone(),
            (true, false) => base_val.clone(),
            (true, true) => "请填写 API 根地址、密钥与模型 ID".to_string(),
        };

        let dot_color = if removed {
            theme.danger
        } else if disabled || (!is_new && !c.has_api_key && !draft.is_some_and(|d| d.has_new_key(cx)))
        {
            quiet.opacity(0.65)
        } else if is_new || is_dirty {
            theme.warning
        } else {
            theme.success
        };

        let row_bg = if expanded {
            theme.background.opacity(if is_dark { 0.75 } else { 0.98 })
        } else {
            theme.muted.opacity(if is_dark { 0.35 } else { 0.45 })
        };
        let row_border = if removed {
            theme.danger.opacity(0.45)
        } else if expanded {
            theme.ring.opacity(0.55)
        } else {
            card_border
        };

        let mut title_line = h_flex().items_center().gap_1p5().min_w_0().child(
            div()
                .text_sm()
                .font_medium()
                .text_color(if removed || disabled {
                    theme.muted_foreground
                } else {
                    theme.foreground
                })
                .truncate()
                .child(display_name),
        );
        if is_default {
            title_line = title_line.child(render_pill(
                "默认",
                theme.primary.opacity(soft_alpha),
                theme.primary,
                theme.primary.opacity(0.28),
            ));
        }
        if has_hosted_web_search && !removed && !disabled {
            title_line = title_line.child(render_pill(
                "服务端搜索",
                theme.muted,
                theme.muted_foreground,
                card_border,
            ));
        }
        if removed {
            title_line = title_line.child(render_pill(
                "待删除",
                theme.danger.opacity(soft_alpha),
                theme.danger,
                theme.danger.opacity(0.30),
            ));
        } else if disabled {
            title_line = title_line.child(render_pill(
                "待停用",
                theme.warning.opacity(soft_alpha),
                theme.warning,
                theme.warning.opacity(0.30),
            ));
        } else if is_new {
            title_line = title_line.child(render_pill(
                "新增",
                theme.primary.opacity(soft_alpha),
                theme.primary,
                theme.primary.opacity(0.28),
            ));
        } else if !c.has_api_key {
            title_line = title_line.child(render_pill(
                "已停用",
                theme.muted,
                theme.muted_foreground,
                card_border,
            ));
        }
        if !is_new && !removed && !disabled && is_dirty {
            title_line = title_line.child(render_pill(
                "未保存",
                theme.warning.opacity(soft_alpha),
                theme.warning,
                theme.warning.opacity(0.30),
            ));
        }

        let mut actions = h_flex().flex_shrink_0().items_center().gap_1p5();
        if c.has_api_key && !disabled && !removed && default != id {
            let id_for_default = id.clone();
            actions = actions.child(
                Button::new(named_id(format!("default:{id}")))
                    .secondary()
                    .xsmall()
                    .label("设为默认")
                    .on_click(cx.listener(move |t, _, w, cx| {
                        handle(t, Default(id_for_default.clone()), w, cx)
                    })),
            );
        }
        if !removed && !disabled {
            let id_for_edit = id.clone();
            actions = actions.child(
                Button::new(named_id(format!("edit:{id}")))
                    .secondary()
                    .xsmall()
                    .icon(
                        Icon::new(if expanded {
                            IconName::ChevronUp
                        } else {
                            IconName::Pencil
                        })
                        .xsmall(),
                    )
                    .label(if expanded { "收起" } else { "编辑" })
                    .on_click(cx.listener(move |t, _, w, cx| {
                        handle(t, Edit(id_for_edit.clone()), w, cx)
                    })),
            );
        }
        if is_new || removed || disabled || is_dirty {
            let id_for_cancel = id.clone();
            actions = actions.child(
                Button::new(named_id(format!("cancel:{id}")))
                    .secondary()
                    .xsmall()
                    .label(if is_new { "取消" } else { "撤销" })
                    .on_click(cx.listener(move |t, _, w, cx| {
                        handle(t, Cancel(id_for_cancel.clone()), w, cx)
                    })),
            );
        }

        let header = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2p5()
                    .child(div().size(px(7.)).flex_shrink_0().rounded_full().bg(dot_color))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(title_line)
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(quiet)
                                    .truncate()
                                    .child(subtitle),
                            ),
                    ),
            )
            .child(actions);

        let mut item_card = v_flex()
            .id(named_id(format!("responses-card:{id}")))
            .w_full()
            .rounded(px(10.))
            .border_1()
            .border_color(row_border)
            .bg(row_bg)
            .p_3()
            .gap_3()
            .child(header);

        if expanded
            && let Some(d) = draft
        {
            let field = |k: &str, label: &str, input: &Entity<InputState>, kind| {
                render_labeled_input(
                    &format!("responses.{id}.{k}"),
                    label,
                    label,
                    input,
                    kind,
                    cx,
                )
            };

            let mut body = v_flex()
                .w_full()
                .pt_3()
                .border_t_1()
                .border_color(theme.border.opacity(0.65))
                .gap_3();

            // Row 1: Name + API Key
            body = body.child(
                h_flex()
                    .w_full()
                    .gap_3()
                    .items_start()
                    .child(field("name", "连接名称", &d.name, None))
                    .child(field(
                        "key",
                        "API Key",
                        &d.key,
                        Some(InputContentType::Password),
                    )),
            );

            // Row 2: Base URL (editable for new, copyable read-only box for saved)
            if is_new {
                body = body.child(field(
                    "url",
                    "API 根地址（含版本路径，如 https://…/v1）",
                    &d.base,
                    Some(InputContentType::Url),
                ));
            } else {
                let copy_val = c.base_url.clone();
                let url_tooltip = c.base_url.clone();
                body = body.child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    a11y_label(
                                        named_id(format!("settings-field:responses.{id}.url:label")),
                                        "API 根地址",
                                    )
                                    .text_size(typography::SETTINGS_LABEL)
                                    .font_medium()
                                    .text_color(theme.muted_foreground),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(quiet)
                                        .child("创建后不可修改"),
                                ),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .pl_3()
                                .pr_1p5()
                                .py_1p5()
                                .rounded(px(8.))
                                .bg(theme.muted.opacity(if is_dark { 0.45 } else { 0.65 }))
                                .border_1()
                                .border_color(card_border)
                                .child(
                                    a11y_label(
                                        named_id(format!("responses.{id}.url.readonly")),
                                        c.base_url.clone(),
                                    )
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(url_tooltip.clone()).build(window, cx)
                                    })
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_xs()
                                    .text_color(theme.foreground.opacity(0.86)),
                                )
                                .child(copy_button(
                                    format!("copy-responses-url-{id}"),
                                    copy_val,
                                    "复制地址",
                                    None,
                                    cx,
                                )),
                        ),
                );
            }

            // Row 3: Custom catalog URL + Model ID
            body = body.child(field(
                "catalog-url",
                "模型目录 URL（可选，留空使用默认目录）",
                &d.catalog_url,
                Some(InputContentType::Url),
            ));
            let cross_origin = d.cross_origin(cx);
            let share = d.send_catalog_key(cx);
            if cross_origin {
                let target = id.clone();
                body = body.child(
                    h_flex()
                        .w_full()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .child("向此跨源目录发送连接的 API Key（仅限可信地址）"),
                        )
                        .child(
                            Switch::new(named_id(format!("catalog-key:{id}")))
                                .accessibility_label("向此跨源目录发送 API Key")
                                .checked(share)
                                .on_click(cx.listener(move |t, _, w, cx| {
                                    handle(t, ToggleCatalogKey(target.clone()), w, cx)
                                })),
                        ),
                );
            }
            if !text(&d.catalog_url, cx).is_empty() {
                let hint = if cross_origin && !share {
                    "匿名拉取，不发送 API Key。"
                } else if is_remote && d.catalog_changed(cx) && c.has_api_key {
                    "远程保存新鉴权目录时须换用不同的新密钥，或清空旧密钥。"
                } else if cross_origin {
                    "拉取时会向该地址发送密钥。更换目录后需重新授权。"
                } else {
                    "同源目录使用连接的 API Key。"
                };
                body = body.child(div().text_xs().text_color(quiet).child(hint));
            }
            body = body.child(field("model", "模型 ID", &d.model, None));

            // Row 4: Model catalog + Thinking level toolbar (matching built-in render_picker)
            let picker = inputs.pickers.get(&id);
            let busy = picker.is_some_and(|p| p.pending.is_some());
            let catalog = picker.and_then(|p| p.catalog(d.fingerprint(cx)));
            let model = text(&d.model, cx);
            let option = catalog.and_then(|cat| cat.model(&model));
            let level = d.effort(cx);

            let id_for_fetch = id.clone();
            let mut controls = h_flex()
                .w_full()
                .items_center()
                .flex_wrap()
                .gap_2()
                .text_xs()
                .child(
                    Button::new(named_id(format!("fetch:{id}")))
                        .secondary()
                        .small()
                        .disabled(busy)
                        .label(if busy {
                            "拉取中…"
                        } else if catalog.is_some() {
                            "刷新列表"
                        } else {
                            "拉取模型"
                        })
                        .on_click(cx.listener(move |t, _, w, cx| {
                            handle(t, Fetch(id_for_fetch.clone()), w, cx)
                        })),
                );

            if let Some(cat) = catalog {
                let cat = cat.clone();
                let input = d.model.clone();
                let current_model = model.clone();
                controls = controls.child(
                    Button::new(named_id(format!("choose:{id}")))
                        .secondary()
                        .small()
                        .dropdown_caret(true)
                        .label(format!("选择模型（{}）", cat.models.len()))
                        .dropdown_menu(move |mut menu, _, _| {
                            menu = menu.scrollable(true).max_h(px(300.));
                            if cat.models.is_empty() {
                                return menu.label("服务未返回可用模型");
                            }
                            for m in &cat.models {
                                let input = input.clone();
                                let value = m.id.clone();
                                let label = provider_picker::model_menu_label(m);
                                let checked = !current_model.is_empty() && current_model == m.id;
                                menu = menu.item(
                                    PopupMenuItem::new(label).checked(checked).on_click(
                                        move |_, window, cx| {
                                            input.update(cx, |s, cx| {
                                                s.set_value(value.clone(), window, cx)
                                            })
                                        },
                                    ),
                                );
                            }
                            menu
                        }),
                );
            }

            let mut levels: Vec<&str> = Vec::new();
            if let Some(m) = option {
                for l in &m.thinking_levels {
                    if !levels.contains(&l.as_str()) {
                        levels.push(l.as_str());
                    }
                }
            }
            if !levels.contains(&"auto") {
                levels.push("auto");
            }

            controls = controls.child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .ml_1()
                    .child(if option.is_some_and(|m| m.inferred) {
                        "思考等级（推断）"
                    } else {
                        "思考等级"
                    }),
            );
            if level != "auto" && !levels.iter().any(|l| *l == level.as_str()) {
                controls = controls.child(
                    div()
                        .text_xs()
                        .text_color(quiet)
                        .child(format!("当前 {} 未列出", thinking_level_label(&level))),
                );
            }
            for l in levels {
                let active = level == l;
                let id_for_level = id.clone();
                let level_value = l.to_owned();
                let btn = Button::new(named_id(format!("level:{id}:{l}")))
                    .small()
                    .label(thinking_level_label(l).to_owned())
                    .selected(active);
                controls = controls.child(
                    if active {
                        btn.primary()
                    } else {
                        btn.secondary()
                    }
                    .on_click(cx.listener(move |t, _, w, cx| {
                        handle(t, Level(id_for_level.clone(), level_value.clone()), w, cx)
                    })),
                );
            }

            let mut picker_col = v_flex().w_full().gap_1p5().child(controls);
            if let Some(error) = picker.and_then(|p| p.error.as_ref()) {
                picker_col = picker_col.child(
                    div()
                        .text_xs()
                        .text_color(theme.danger)
                        .child(error.clone()),
                );
            }
            if let Some(m) = option {
                if m.inferred {
                    picker_col = picker_col.child(
                        div()
                            .text_xs()
                            .text_color(quiet)
                            .child("思考等级为推断值，部分三方模型可能不支持。"),
                    );
                } else if !m.advertised_default_thinking.is_empty() {
                    picker_col = picker_col.child(
                        div().text_xs().text_color(quiet).child(format!(
                            "选择「模型默认」时将使用服务端默认：{}",
                            thinking_level_label(&m.advertised_default_thinking)
                        )),
                    );
                }
            }
            body = body.child(picker_col);

            // Row 5: Token limits summary + optional local overrides
            let limits = match option {
                Some(m) => model_limits_label(&m.token_limits),
                None if catalog.is_none() => "拉取模型后显示 token 上限".into(),
                None if model.is_empty() => "选择模型后显示 token 上限".into(),
                None => "模型不在目录中，无法获取 token 上限".into(),
            };
            let id_for_limits = id.clone();
            let mut limits_box = v_flex()
                .w_full()
                .gap_2p5()
                .px_3()
                .py_2()
                .rounded(px(8.))
                .bg(theme.muted.opacity(if is_dark { 0.40 } else { 0.55 }))
                .border_1()
                .border_color(card_border)
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            a11y_label(named_id(format!("responses.{id}.limits")), limits)
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(theme.muted_foreground),
                        )
                        .child(
                            Button::new(named_id(format!("limits:{id}")))
                                .secondary()
                                .xsmall()
                                .label(if d.show_limits {
                                    "恢复自动"
                                } else {
                                    "设置本地上限"
                                })
                                .on_click(cx.listener(move |t, _, w, cx| {
                                    handle(t, ToggleLimits(id_for_limits.clone()), w, cx)
                                })),
                        ),
                );
            if d.show_limits {
                limits_box = limits_box.child(
                    h_flex()
                        .w_full()
                        .gap_3()
                        .child(field("input", "本地输入上限（tokens）", &d.input, None))
                        .child(field("output", "本地输出上限（tokens）", &d.output, None)),
                );
            }
            body = body.child(limits_box);

            // Row 5.5: Server-side hosted tools (extensible per-connection list)
            let id_for_web_search = id.clone();
            let hosted_web_search = d.has_hosted_tool("web_search");
            let hosted_tools_box = h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_3()
                .px_3()
                .py_2()
                .rounded(px(8.))
                .bg(theme.muted.opacity(if is_dark { 0.40 } else { 0.55 }))
                .border_1()
                .border_color(card_border)
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            div()
                                .text_xs()
                                .font_medium()
                                .text_color(theme.foreground)
                                .child("服务端工具：web_search"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(quiet)
                                .child("模型目录声明的 web_search 优先；未声明时，开启使用服务端搜索，关闭使用下方统一搜索。"),
                        ),
                )
                .child(
                    Switch::new(named_id(format!("hosted-tool:{id}:web_search")))
                        .accessibility_label("启用服务端 web_search")
                        .checked(hosted_web_search)
                        .on_click(cx.listener(move |t, _, w, cx| {
                            handle(
                                t,
                                ToggleHostedTool(id_for_web_search.clone(), "web_search".into()),
                                w,
                                cx,
                            )
                        })),
                );
            body = body.child(hosted_tools_box);

            // Row 6: Danger actions footer (saved connections only)
            if !is_new {
                let confirming = editor
                    .confirm
                    .as_ref()
                    .filter(|(key, _)| key == &id)
                    .map(|(_, remove)| *remove);
                let mut danger_actions = h_flex().flex_shrink_0().items_center().gap_2();
                if let Some(remove) = confirming {
                    let id_for_confirm = id.clone();
                    let confirm_label = if remove {
                        "确认删除"
                    } else {
                        "确认停用"
                    };
                    danger_actions = danger_actions
                        .child(
                            Button::new(named_id(format!("cancel-confirm:{id}")))
                                .secondary()
                                .xsmall()
                                .label("取消")
                                .on_click(cx.listener(move |t, _, w, cx| {
                                    handle(t, CancelConfirm, w, cx)
                                })),
                        )
                        .child(
                            Button::new(named_id(format!("disable:{id}:{remove}")))
                                .danger()
                                .xsmall()
                                .label(confirm_label)
                                .on_click(cx.listener(move |t, _, w, cx| {
                                    handle(t, Disable(id_for_confirm.clone(), remove), w, cx)
                                })),
                        );
                } else {
                    if c.has_api_key {
                        let id_for_disable = id.clone();
                        danger_actions = danger_actions.child(
                            Button::new(named_id(format!("disable:{id}:false")))
                                .secondary()
                                .xsmall()
                                .label("停用")
                                .on_click(cx.listener(move |t, _, w, cx| {
                                    handle(t, Disable(id_for_disable.clone(), false), w, cx)
                                })),
                        );
                    }
                    let id_for_delete = id.clone();
                    danger_actions = danger_actions.child(
                        Button::new(named_id(format!("disable:{id}:true")))
                            .secondary()
                            .xsmall()
                            .icon(Icon::new(IconName::Trash).xsmall())
                            .label("删除")
                            .on_click(cx.listener(move |t, _, w, cx| {
                                handle(t, Disable(id_for_delete.clone(), true), w, cx)
                            })),
                    );
                }
                body = body.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .pt_2p5()
                        .border_t_1()
                        .border_color(theme.border.opacity(0.60))
                        .child(
                            div()
                                .text_xs()
                                .text_color(if confirming.is_some() {
                                    theme.danger
                                } else {
                                    quiet
                                })
                                .child(if confirming.is_some() {
                                    "确认后需点击底部「保存并生效」，旧会话将无法续聊。"
                                } else {
                                    "停用或删除后，使用该连接的旧会话无法继续对话。"
                                }),
                        )
                        .child(danger_actions),
                );
            }

            item_card = item_card.child(body);
        }

        card = card.child(item_card);
    }

    card.into_any_element()
}

pub(super) fn search_panel<T: 'static>(
    settings: &PublicSettings,
    inputs: &SettingsInputs,
    search_configured: &[(&str, bool, bool)],
    handle: impl Fn(&mut T, ConnectionAction, &mut Window, &mut Context<T>) + Copy + 'static,
    cx: &Context<T>,
) -> AnyElement {
    let theme = cx.theme();
    let is_dark = theme.mode.is_dark();
    let card_border = crate::ui::theme::subtle_card_border(is_dark);
    let quiet = crate::ui::theme::quiet_text(is_dark);

    let view = &settings.web_search;
    let sources = inputs.connections.search.as_ref().unwrap_or(&view.sources);
    let summary = compute_search_panel_summary(
        view,
        inputs.connections.search.as_deref(),
        search_configured,
    );

    let leading_icon = h_flex()
        .size(px(28.))
        .flex_shrink_0()
        .justify_center()
        .items_center()
        .rounded(px(8.))
        .bg(theme.muted)
        .border_1()
        .border_color(card_border)
        .child(
            Icon::new(IconName::Search)
                .size(px(15.))
                .text_color(theme.foreground),
        )
        .into_any_element();

    let header_badge = match summary.header_tone {
        SearchHeaderTone::Active => render_config_badge(true, &summary.header_label, cx),
        SearchHeaderTone::Unavailable => render_config_badge(false, &summary.header_label, cx),
        SearchHeaderTone::Pending => render_dot_pill(
            summary.header_label.clone(),
            theme.warning,
            theme.warning.opacity(if is_dark { 0.16 } else { 0.10 }),
            theme.warning,
            theme.warning.opacity(0.35),
            false,
        ),
    };

    let mut card = render_section_card_with_header(
        "models.search",
        "联网搜索",
        "DeepSeek、OpenCode Go 和未启用服务端搜索的三方 Responses API 共用。按优先级自动选用首个已启用且已配置的来源（未配置时自动顺延），可能消耗对应模型额度；单次查询失败不切换来源。",
        Some(leading_icon),
        Some(header_badge),
        cx,
    );

    let default_order = default_search_sources();
    if !view.legacy.is_empty() {
        let mut actions = h_flex().w_full().flex_wrap().gap_2();
        for (key, name) in [("deepseek", "DeepSeek"), ("opencode-go", "OpenCode Go")] {
            if let Some(policy) = view.legacy.get(key) {
                let label = policy
                    .sources
                    .iter()
                    .filter(|s| s.enabled)
                    .map(|s| deepseek_web_search_provider_label(&s.id))
                    .collect::<Vec<_>>()
                    .join(" → ");
                let next_sources = policy.sources.clone();
                actions = actions.child(
                    Button::new(named_id(format!("adopt:{key}")))
                        .secondary()
                        .xsmall()
                        .label(format!("采用 {name}：{label}"))
                        .on_click(cx.listener(move |t, _, w, cx| {
                            handle(t, ConnectionAction::Search(next_sources.clone()), w, cx)
                        })),
                );
            }
        }
        let fallback_default = default_order.clone();
        actions = actions.child(
            Button::new(named_id("adopt-default"))
                .secondary()
                .xsmall()
                .label("采用默认顺序（自动顺延）")
                .on_click(cx.listener(move |t, _, w, cx| {
                    handle(
                        t,
                        ConnectionAction::Search(fallback_default.clone()),
                        w,
                        cx,
                    )
                })),
        );
        card = card.child(
            v_flex()
                .w_full()
                .gap_2()
                .p_3()
                .rounded(px(9.))
                .bg(theme.muted.opacity(if is_dark { 0.45 } else { 0.65 }))
                .border_1()
                .border_color(card_border)
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("旧版 DeepSeek 与 OpenCode Go 搜索策略不同，统一保存前各自沿用原设置，三方 Responses API 使用下方顺序。"),
                )
                .child(actions),
        );
    } else if !view.unified {
        let differs_from_default = sources != &default_order;
        let reset_sources = default_order.clone();
        card = card.child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_3()
                .flex_wrap()
                .px_3()
                .py_2()
                .rounded(px(9.))
                .bg(theme.muted.opacity(if is_dark { 0.40 } else { 0.55 }))
                .border_1()
                .border_color(card_border)
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("当前沿用旧版搜索偏好，保存统一策略后将不再使用旧搜索设置与环境变量。"),
                )
                .when(differs_from_default, |row| {
                    row.child(
                        Button::new(named_id("adopt-default"))
                            .secondary()
                            .xsmall()
                            .label("恢复默认顺序（自动顺延）")
                            .on_click(cx.listener(move |t, _, w, cx| {
                                handle(
                                    t,
                                    ConnectionAction::Search(reset_sources.clone()),
                                    w,
                                    cx,
                                )
                            })),
                    )
                }),
        );
    }

    let total = sources.len();
    let mut list = v_flex()
        .id("unified-web-search-priority-list")
        .accessibility_id("tuka.settings.models.web-search-priority")
        .role(Role::List)
        .aria_label("联网搜索来源优先级")
        .w_full()
        .gap_1p5();

    for (i, (s, role)) in sources.iter().zip(summary.rows.iter().copied()).enumerate() {
        let label = deepseek_web_search_provider_label(&s.id);
        let mut toggled = sources.clone();
        toggled[i].enabled = !s.enabled;

        let mut move_up = sources.clone();
        if i > 0 {
            move_up.swap(i, i - 1);
        }
        let mut move_down = sources.clone();
        if i + 1 < total {
            move_down.swap(i, i + 1);
        }

        let logo_key = if s.id == "deepseek_native" {
            "deepseek"
        } else {
            s.id.as_str()
        };

        let is_winner = matches!(
            role,
            SearchRowRole::ActiveNow | SearchRowRole::ActiveAfterSave
        );
        let row_bg = match role {
            SearchRowRole::ActiveNow => theme.success.opacity(if is_dark { 0.11 } else { 0.06 }),
            SearchRowRole::ActiveAfterSave => {
                theme.warning.opacity(if is_dark { 0.13 } else { 0.075 })
            }
            SearchRowRole::Standby { .. } => theme.muted.opacity(if is_dark { 0.35 } else { 0.45 }),
            SearchRowRole::Unconfigured => theme.muted.opacity(if is_dark { 0.28 } else { 0.35 }),
            SearchRowRole::Disabled { .. } => theme.muted.opacity(if is_dark { 0.24 } else { 0.30 }),
        };
        let row_border = match role {
            SearchRowRole::ActiveNow => theme.success.opacity(if is_dark { 0.55 } else { 0.45 }),
            SearchRowRole::ActiveAfterSave => {
                theme.warning.opacity(if is_dark { 0.62 } else { 0.52 })
            }
            _ => card_border,
        };
        let (rank_bg, rank_border, rank_fg) = match role {
            SearchRowRole::ActiveNow => (
                theme.success.opacity(if is_dark { 0.24 } else { 0.16 }),
                Some(theme.success.opacity(0.48)),
                theme.success,
            ),
            SearchRowRole::ActiveAfterSave => (theme.warning, None, theme.warning_foreground),
            SearchRowRole::Standby { .. } => (theme.muted, None, theme.muted_foreground),
            SearchRowRole::Unconfigured | SearchRowRole::Disabled { .. } => {
                (theme.muted, None, quiet)
            }
        };
        let name_color = match role {
            SearchRowRole::ActiveNow
            | SearchRowRole::ActiveAfterSave
            | SearchRowRole::Standby { .. } => theme.foreground,
            SearchRowRole::Unconfigured | SearchRowRole::Disabled { .. } => theme.muted_foreground,
        };
        let status_pill = match role {
            SearchRowRole::ActiveNow => render_dot_pill(
                "当前生效",
                theme.success,
                theme.success.opacity(if is_dark { 0.22 } else { 0.14 }),
                theme.success,
                theme.success.opacity(0.42),
                true,
            ),
            SearchRowRole::ActiveAfterSave => render_dot_pill(
                "保存后生效",
                theme.warning,
                theme.warning.opacity(if is_dark { 0.22 } else { 0.14 }),
                theme.warning,
                theme.warning.opacity(0.45),
                true,
            ),
            SearchRowRole::Standby { was_saved_active } => render_pill(
                if was_saved_active {
                    "备用 · 保存前仍生效"
                } else {
                    "已配置 · 备用"
                },
                theme.secondary,
                theme.muted_foreground,
                card_border,
            ),
            SearchRowRole::Unconfigured => {
                render_pill("未配置 · 自动顺延", theme.muted, quiet, card_border)
            }
            SearchRowRole::Disabled { was_saved_active } => render_pill(
                if was_saved_active {
                    "已禁用 · 保存前仍生效"
                } else {
                    "已禁用"
                },
                theme.muted,
                theme.muted_foreground,
                card_border,
            ),
        };

        let mut rank_badge = div()
            .size(px(19.))
            .flex_shrink_0()
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(rank_bg)
            .text_xs()
            .font_semibold()
            .text_color(rank_fg);
        if let Some(border_color) = rank_border {
            rank_badge = rank_badge.border_1().border_color(border_color);
        }
        let rank_badge = rank_badge.child(format!("{}", i + 1));

        let mut row = h_flex()
            .id(named_id(format!("search-source:{}", s.id)))
            .accessibility_id(format!("tuka.settings.models.web-search.{}", s.id))
            .role(Role::ListItem)
            .w_full()
            .items_center()
            .justify_between()
            .gap_3()
            .px_3()
            .py_2()
            .rounded(px(9.))
            .bg(row_bg)
            .border_1()
            .border_color(row_border)
            .child(
                h_flex()
                    .items_center()
                    .gap_2p5()
                    .min_w_0()
                    .child(
                        Switch::new(named_id(format!("toggle:{}", s.id)))
                            .accessibility_label(format!("启用 {label}"))
                            .checked(s.enabled)
                            .on_click(cx.listener(move |t, _, w, cx| {
                                handle(t, ConnectionAction::Search(toggled.clone()), w, cx)
                            })),
                    )
                    .child(rank_badge)
                    .child(model_logo_icon(logo_key, cx).size(px(15.)).flex_shrink_0())
                    .child(
                        div()
                            .text_sm()
                            .when(is_winner, |d| d.font_semibold())
                            .text_color(name_color)
                            .truncate()
                            .child(label),
                    )
                    .child(status_pill),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .child(
                        Button::new(named_id(format!("上移:{}", s.id)))
                            .accessibility_id(format!(
                                "tuka.settings.models.web-search.{}.up",
                                s.id
                            ))
                            .accessibility_label(format!("提高 {label} 搜索优先级"))
                            .tooltip("上移")
                            .secondary()
                            .xsmall()
                            .icon(Icon::new(IconName::ArrowUp).xsmall())
                            .disabled(i == 0)
                            .on_click(cx.listener(move |t, _, w, cx| {
                                handle(t, ConnectionAction::Search(move_up.clone()), w, cx)
                            })),
                    )
                    .child(
                        Button::new(named_id(format!("下移:{}", s.id)))
                            .accessibility_id(format!(
                                "tuka.settings.models.web-search.{}.down",
                                s.id
                            ))
                            .accessibility_label(format!("降低 {label} 搜索优先级"))
                            .tooltip("下移")
                            .secondary()
                            .xsmall()
                            .icon(Icon::new(IconName::ArrowDown).xsmall())
                            .disabled(i + 1 >= total)
                            .on_click(cx.listener(move |t, _, w, cx| {
                                handle(t, ConnectionAction::Search(move_down.clone()), w, cx)
                            })),
                    ),
            );
        if matches!(role, SearchRowRole::Disabled { .. }) {
            row = row.opacity(0.60);
        }
        list = list.child(row);
    }

    card = card.child(list);

    if let Some(notice) = summary.notice {
        card = card.child(
            h_flex()
                .id("unified-web-search-notice")
                .role(Role::Status)
                .w_full()
                .items_center()
                .justify_between()
                .gap_3()
                .flex_wrap()
                .px_3()
                .py_2()
                .rounded(px(9.))
                .bg(theme.warning.opacity(if is_dark { 0.15 } else { 0.09 }))
                .border_1()
                .border_color(theme.warning.opacity(if is_dark { 0.42 } else { 0.34 }))
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .flex_1()
                        .min_w_0()
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .xsmall()
                                .flex_shrink_0()
                                .text_color(theme.warning),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_medium()
                                .text_color(theme.warning)
                                .child(notice),
                        ),
                )
                .when(summary.search_policy_dirty, |banner| {
                    banner.child(
                        Button::new(named_id("reset-search-draft"))
                            .accessibility_id("tuka.settings.models.web-search.reset")
                            .secondary()
                            .xsmall()
                            .label("撤销修改")
                            .on_click(cx.listener(move |t, _, w, cx| {
                                handle(t, ConnectionAction::ResetSearch, w, cx)
                            })),
                    )
                }),
        );
    }

    card.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_model_shows_only_its_advertised_token_limits() {
        let catalog: ProviderCatalog = serde_json::from_value(json!({
            "defaultModel": "shared",
            "models": [
                {"id":"shared","defaultThinking":"auto","inferred":false,
                 "tokenLimits":{"contextWindow":1048576,"outputTokenLimit":393216}},
                {"id":"explicit","defaultThinking":"auto","inferred":false,
                 "tokenLimits":{"contextWindow":128000,"inputTokenLimit":96000,"outputTokenLimit":32000}},
                {"id":"partial","defaultThinking":"auto","inferred":false,
                 "tokenLimits":{"inputTokenLimit":8192}},
                {"id":"unknown","defaultThinking":"auto","inferred":false}
            ]
        }))
        .unwrap();
        let label = |id| model_limits_label(&catalog.model(id).unwrap().token_limits);
        assert_eq!(
            label("shared"),
            "模型上限（tokens）  共享上下文 1,048,576  ·  最大输出 393,216"
        );
        assert_eq!(
            label("explicit"),
            "模型上限（tokens）  共享上下文 128,000  ·  最大输入 96,000  ·  最大输出 32,000"
        );
        assert_eq!(label("partial"), "模型上限（tokens）  最大输入 8,192");
        assert_eq!(label("unknown"), "模型未声明 token 上限");
    }

    #[test]
    fn responses_connection_deserializes_hosted_tools_with_default_empty() {
        let plain: ResponsesConnection = serde_json::from_value(json!({
            "id": "responses-0123456789abcdef0123456789abcdef",
            "name": "Gateway",
            "baseUrl": "https://gateway.invalid/v1",
            "model": "kimi-code"
        }))
        .unwrap();
        assert!(plain.hosted_tools.is_empty());

        let with_search: ResponsesConnection = serde_json::from_value(json!({
            "id": "responses-0123456789abcdef0123456789abcdef",
            "name": "Kimi Code",
            "baseUrl": "https://api.kimi.ai/coding/v1",
            "model": "kimi-k3.1-pro",
            "hostedTools": ["web_search"]
        }))
        .unwrap();
        assert_eq!(with_search.hosted_tools, vec!["web_search"]);
    }

    #[test]
    fn catalog_origin_includes_scheme_and_effective_port() {
        let base = "https://gateway.example.com/v1";
        assert!(!cross_origin_catalog(base, "https://GATEWAY.example.com:443/models?q=1"));
        assert!(cross_origin_catalog(base, "https://gateway.example.com:8443/models"));
        assert!(cross_origin_catalog(base, "https://cdn.example.com/models"));
        assert!(cross_origin_catalog("https://localhost", "http://localhost/models"));
    }

    #[test]
    fn responses_connection_catalog_url_serde_compat() {
        let legacy: ResponsesConnection = serde_json::from_value(json!({
            "id": "responses-0123456789abcdef0123456789abcdef",
            "name": "Agent Plan",
            "baseUrl": "https://ark.cn-beijing.volces.com/api/plan/v3",
            "model": "kimi-k3.2-flash"
        }))
        .unwrap();
        assert!(legacy.catalog_url.is_empty());
        assert!(!legacy.catalog_send_key);

        let custom: ResponsesConnection = serde_json::from_value(json!({
            "id": "responses-0123456789abcdef0123456789abcdef",
            "name": "Agent Plan",
            "baseUrl": "https://ark.cn-beijing.volces.com/api/plan/v3",
            "catalogUrl": "https://catalog.example.com/plan.json?scope=text",
            "catalogSendKey": true,
            "model": "kimi-k3.2-flash"
        }))
        .unwrap();
        assert_eq!(
            custom.catalog_url,
            "https://catalog.example.com/plan.json?scope=text"
        );
        let encoded = serde_json::to_value(&custom).unwrap();
        assert_eq!(encoded["catalogSendKey"], true);
        assert_eq!(
            encoded.get("catalogUrl").and_then(|v| v.as_str()),
            Some("https://catalog.example.com/plan.json?scope=text")
        );
    }

    #[test]
    fn default_search_order_matches_deepseek_openai_gemini_grok() {
        let sources = default_search_sources();
        let order: Vec<&str> = sources.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(order, ["deepseek_native", "openai", "gemini", "grok"]);
        assert!(sources.iter().all(|s| s.enabled));
    }

    fn sample_search_view() -> SearchView {
        SearchView {
            sources: vec![
                SearchSource {
                    id: "deepseek_native".into(),
                    enabled: true,
                },
                SearchSource {
                    id: "openai".into(),
                    enabled: true,
                },
                SearchSource {
                    id: "grok".into(),
                    enabled: true,
                },
                SearchSource {
                    id: "gemini".into(),
                    enabled: true,
                },
            ],
            active: "deepseek_native".into(),
            unified: true,
            available: Some(vec![
                "deepseek_native".into(),
                "openai".into(),
                "grok".into(),
            ]),
            legacy: Default::default(),
        }
    }

    #[test]
    fn search_panel_summary_highlights_only_saved_winner_when_clean() {
        let view = sample_search_view();
        let configured = [
            ("deepseek_native", true, false),
            ("openai", true, false),
            ("gemini", false, false),
            ("grok", true, false),
        ];
        let summary = compute_search_panel_summary(&view, None, &configured);
        assert_eq!(summary.header_tone, SearchHeaderTone::Active);
        assert_eq!(summary.header_label, "当前生效：DeepSeek 独立搜索");
        assert!(!summary.pending_change);
        assert!(!summary.search_policy_dirty);
        assert_eq!(summary.notice, None);
        assert_eq!(
            summary.rows,
            vec![
                SearchRowRole::ActiveNow,
                SearchRowRole::Standby {
                    was_saved_active: false
                },
                SearchRowRole::Standby {
                    was_saved_active: false
                },
                SearchRowRole::Unconfigured,
            ]
        );
    }

    #[test]
    fn search_panel_summary_marks_next_winner_and_unsaved_transition_on_disable() {
        let view = sample_search_view();
        let mut draft = view.sources.clone();
        draft[0].enabled = false;
        let configured = [
            ("deepseek_native", true, false),
            ("openai", true, false),
            ("gemini", false, false),
            ("grok", true, false),
        ];
        let summary = compute_search_panel_summary(&view, Some(&draft), &configured);
        assert_eq!(summary.header_tone, SearchHeaderTone::Pending);
        assert_eq!(summary.header_label, "未保存 · 将生效：OpenAI");
        assert!(summary.pending_change);
        assert!(summary.search_policy_dirty);
        assert_eq!(
            summary.rows,
            vec![
                SearchRowRole::Disabled {
                    was_saved_active: true
                },
                SearchRowRole::ActiveAfterSave,
                SearchRowRole::Standby {
                    was_saved_active: false
                },
                SearchRowRole::Unconfigured,
            ]
        );
        let notice = summary.notice.expect("unsaved transition notice");
        assert!(notice.contains("DeepSeek 独立搜索"));
        assert!(notice.contains("OpenAI"));
        assert!(notice.contains("保存并生效"));
    }

    #[test]
    fn search_panel_summary_keeps_active_now_when_only_standby_order_changes() {
        let view = sample_search_view();
        let mut draft = view.sources.clone();
        draft.swap(1, 2);
        let configured = [
            ("deepseek_native", true, false),
            ("openai", true, false),
            ("gemini", false, false),
            ("grok", true, false),
        ];
        let summary = compute_search_panel_summary(&view, Some(&draft), &configured);
        assert_eq!(summary.header_tone, SearchHeaderTone::Pending);
        assert_eq!(summary.header_label, "未保存 · 仍使用：DeepSeek 独立搜索");
        assert!(summary.pending_change);
        assert!(summary.search_policy_dirty);
        assert_eq!(summary.rows[0], SearchRowRole::ActiveNow);
        assert!(summary.notice.as_deref().is_some_and(|n| n.contains("尚未保存")));
    }

    #[test]
    fn search_panel_summary_ignores_unrelated_provider_field_edits() {
        let view = sample_search_view();
        // OpenAI model name edited (cred_dirty = true), but availability didn't change.
        let configured = [
            ("deepseek_native", true, false),
            ("openai", true, true),
            ("gemini", false, false),
            ("grok", true, false),
        ];
        let summary = compute_search_panel_summary(&view, None, &configured);
        assert_eq!(summary.header_tone, SearchHeaderTone::Active);
        assert!(!summary.pending_change);
        assert_eq!(summary.notice, None);
    }

    #[test]
    fn search_panel_summary_tracks_pending_winner_from_new_provider_credentials() {
        let mut view = sample_search_view();
        view.active = "openai".into();
        view.available = Some(vec!["openai".into(), "grok".into()]);
        // DeepSeek API key entered in its card above, not yet saved.
        let configured = [
            ("deepseek_native", true, true),
            ("openai", true, false),
            ("gemini", false, false),
            ("grok", true, false),
        ];
        let summary = compute_search_panel_summary(&view, None, &configured);
        assert_eq!(summary.header_tone, SearchHeaderTone::Pending);
        assert_eq!(summary.header_label, "未保存 · 将生效：DeepSeek 独立搜索");
        assert!(summary.pending_change);
        assert!(!summary.search_policy_dirty);
        assert_eq!(
            summary.rows,
            vec![
                SearchRowRole::ActiveAfterSave,
                SearchRowRole::Standby {
                    was_saved_active: true
                },
                SearchRowRole::Standby {
                    was_saved_active: false
                },
                SearchRowRole::Unconfigured,
            ]
        );
    }

    #[test]
    fn search_panel_summary_warns_when_draft_disables_all_available_sources() {
        let view = sample_search_view();
        let draft: Vec<SearchSource> = view
            .sources
            .iter()
            .map(|s| SearchSource {
                id: s.id.clone(),
                enabled: false,
            })
            .collect();
        let configured = [
            ("deepseek_native", true, false),
            ("openai", true, false),
            ("gemini", false, false),
            ("grok", true, false),
        ];
        let summary = compute_search_panel_summary(&view, Some(&draft), &configured);
        assert_eq!(summary.header_tone, SearchHeaderTone::Pending);
        assert_eq!(summary.header_label, "未保存 · 将无可用来源");
        assert!(summary.pending_change);
        assert!(summary.search_policy_dirty);
        assert_eq!(
            summary.rows[0],
            SearchRowRole::Disabled {
                was_saved_active: true
            }
        );
        let notice = summary.notice.expect("disable-all notice");
        assert!(notice.contains("DeepSeek 独立搜索"));
        assert!(notice.contains("无可用搜索来源"));
    }
}
