use super::*;
use gpui_component::menu::{DropdownMenu, PopupMenuItem};
use serde_json::{Map, Value, json};
use std::{
    collections::HashSet,
    hash::{DefaultHasher, Hash, Hasher},
    sync::Arc,
};

#[derive(Default)]
pub struct ProviderPicker {
    pub catalog: Option<Arc<ProviderCatalog>>,
    // Keep preview catalogs tied to the connection draft that produced them.
    pub preview: Option<(u64, Arc<ProviderCatalog>)>,
    pub pending: Option<u64>,
    pub error: Option<String>,

    // Bind the choice to the model input, including a blank (default) model.
    draft: Option<(String, String)>,
}

impl ProviderPicker {
    pub(super) fn catalog(&self, connection: Option<u64>) -> Option<&Arc<ProviderCatalog>> {
        match connection {
            None => self.catalog.as_ref(),
            Some(id) => self
                .preview
                .as_ref()
                .filter(|(key, _)| *key == id)
                .map(|(_, catalog)| catalog),
        }
    }

    fn option(&self, model: &str, connection: Option<u64>) -> Option<&ProviderModel> {
        let catalog = self.catalog(connection)?;
        catalog.model(if model.is_empty() {
            &catalog.default_model
        } else {
            model
        })
    }

    fn level_patch(&self, model: &str, saved_model: &str, connection: Option<u64>) -> Option<&str> {
        if let Some((id, level)) = &self.draft
            && id == model
        {
            return Some(level);
        }
        if model != saved_model {
            return self
                .option(model, connection)
                .map(|m| m.default_thinking.as_str());
        }
        None
    }
}

impl ProviderView {
    pub(super) fn model(&self, source: &str) -> &str {
        if source == "openaiOAuth" {
            &self.oauth_model
        } else if source == "openai" && self.legacy_oauth_model() {
            ""
        } else {
            &self.model
        }
    }

    fn legacy_oauth_model(&self) -> bool {
        self.auth_mode == "chatgpt_oauth"
            && !self.has_api_key
            && self.base_url.is_empty()
            && !self.oauth_model.is_empty()
            && self.oauth_model == self.model
    }

    pub(super) fn default_model(&self, source: &str) -> &str {
        let (provided, fallback) = match source {
            "deepseek" => (&self.default_model, "deepseek-flash"),
            "openai" => (&self.default_model, "gpt-5.6-terra"),
            "openaiOAuth" => (&self.oauth_default_model, "gpt-6.2-sol"),
            "opencode-go" => (&self.default_model, "deepseek-v4.1-flash"),
            "grok" => (&self.default_model, "grok-4.6"),
            _ => (&self.default_model, "gemini-4-hydrogen"),
        };
        if provided.is_empty() {
            fallback
        } else {
            provided
        }
    }

    fn level(&self, source: &str) -> &str {
        if source == "openaiOAuth" {
            &self.oauth_thinking_level
        } else if source == "openai" && self.legacy_oauth_model() {
            ""
        } else {
            &self.thinking_level
        }
    }

    fn levels(&self, source: &str) -> &[String] {
        if source == "openaiOAuth" {
            &self.oauth_thinking_levels
        } else {
            &self.thinking_levels
        }
    }
}

impl SettingsInputs {
    pub(in crate::ui) fn model_fields<'a>(
        &'a self,
        provider: &str,
        settings: &'a PublicSettings,
    ) -> (&'a ProviderView, Option<&'a Entity<InputState>>) {
        match provider {
            "deepseek" => (&settings.deepseek, None),
            "openai" => (&settings.openai, Some(&self.openai_model)),
            "openaiOAuth" => (&settings.openai, Some(&self.openai_oauth_model)),
            "opencode-go" => (&settings.opencode_go, Some(&self.opencode_model)),
            "grok" => (&settings.grok, Some(&self.grok_model)),
            "googleAiStudio" => (
                &settings.google_ai_studio,
                Some(&self.google_ai_studio_model),
            ),
            "gemini" => (&settings.gemini, Some(&self.gemini_model)),
            _ => unreachable!(),
        }
    }

    pub fn provider_key_input(&self, source: &str) -> Option<&Entity<InputState>> {
        match source {
            "deepseek" => Some(&self.deepseek_key),
            "openai" => Some(&self.openai_key),
            "opencode-go" => Some(&self.opencode_key),
            "grok" => Some(&self.grok_key),
            "gemini" => Some(&self.gemini_key),
            "googleAiStudio" => Some(&self.google_ai_studio_key),
            _ => None,
        }
    }

    pub fn provider_key(&self, source: &str, cx: &App) -> SharedString {
        self.provider_key_input(source)
            .map_or_else(SharedString::default, |input| input.read(cx).value())
    }

    pub(super) fn connection_fields<'a>(
        &'a self,
        source: &str,
        saved: &'a ProviderView,
    ) -> Vec<(&'static str, &'a Entity<InputState>, &'a str)> {
        match source {
            "deepseek" => vec![("baseUrl", &self.deepseek_base, &saved.base_url)],
            "openai" => vec![("baseUrl", &self.openai_base, &saved.base_url)],
            "grok" => vec![("baseUrl", &self.grok_base, &saved.base_url)],
            "gemini" => vec![
                ("baseUrl", &self.gemini_base, &saved.base_url),
                ("project", &self.gemini_project, &saved.project),
                ("location", &self.gemini_location, &saved.location),
                (
                    "credentialsFile",
                    &self.gemini_credentials_file,
                    &saved.credentials_file,
                ),
            ],
            _ => Vec::new(),
        }
    }

    pub fn provider_connection_dirty(
        &self,
        source: &str,
        settings: &PublicSettings,
        cx: &App,
    ) -> bool {
        let (saved, _) = self.model_fields(source, settings);
        !self.provider_key(source, cx).trim().is_empty()
            || self
                .connection_fields(source, saved)
                .iter()
                .any(|(_, input, value)| input.read(cx).value().trim() != *value)
    }

    pub fn provider_connection_id(
        &self,
        source: &str,
        settings: &PublicSettings,
        cx: &App,
    ) -> Option<u64> {
        if !self.provider_connection_dirty(source, settings, cx) {
            return None;
        }
        let (saved, _) = self.model_fields(source, settings);
        let mut hash = DefaultHasher::new();
        self.provider_key(source, cx).trim().hash(&mut hash);
        for (_, input, _) in self.connection_fields(source, saved) {
            input.read(cx).value().trim().hash(&mut hash);
        }
        Some(hash.finish())
    }

    pub fn provider_patch(
        &self,
        source: &str,
        settings: &PublicSettings,
        keys_to_clear: &HashSet<String>,
        cx: &App,
    ) -> Map<String, Value> {
        let (saved, input) = self.model_fields(source, settings);
        let mut patch = Map::new();
        let key = self.provider_key(source, cx);
        if !key.trim().is_empty() {
            patch.insert("apiKey".into(), json!(key.trim()));
        } else if keys_to_clear.contains(source) && saved.has_api_key {
            patch.insert("clearApiKey".into(), json!(true));
        }
        for (field, input, value) in self.connection_fields(source, saved) {
            let next = input.read(cx).value();
            if next.trim() != value {
                patch.insert(field.into(), json!(next.trim()));
            }
        }
        let oauth = source == "openaiOAuth";
        let mut model_changed = false;
        if let Some(input) = input {
            let next = input.read(cx).value();
            if next.trim() != saved.model(source) {
                model_changed = true;
                patch.insert(
                    if oauth { "oauthModel" } else { "model" }.into(),
                    json!(next.trim()),
                );
            }
        }
        if let Some(level) = self.thinking_level(source, settings, cx)
            && (model_changed || level != saved.level(source))
        {
            patch.insert(
                if oauth {
                    "oauthThinkingLevel"
                } else {
                    "thinkingLevel"
                }
                .into(),
                json!(level),
            );
        }
        patch
    }

    pub(super) fn provider_level_dirty(
        &self,
        source: &str,
        settings: &PublicSettings,
        cx: &App,
    ) -> bool {
        let (saved, _) = self.model_fields(source, settings);
        self.thinking_level(source, settings, cx)
            .is_some_and(|level| level != saved.level(source))
    }

    pub(super) fn provider_fields_dirty(
        &self,
        source: &str,
        settings: &PublicSettings,
        keys_to_clear: &HashSet<String>,
        cx: &App,
    ) -> bool {
        let (saved, input) = self.model_fields(source, settings);
        self.provider_connection_dirty(source, settings, cx)
            || (saved.has_api_key && keys_to_clear.contains(source))
            || input.is_some_and(|input| input.read(cx).value().trim() != saved.model(source))
    }

    pub fn provider_dirty(
        &self,
        source: &str,
        settings: &PublicSettings,
        keys_to_clear: &HashSet<String>,
        cx: &App,
    ) -> bool {
        self.provider_fields_dirty(source, settings, keys_to_clear, cx)
            || self.provider_level_dirty(source, settings, cx)
    }

    pub fn will_be_configured(
        &self,
        source: &str,
        settings: &PublicSettings,
        keys_to_clear: &HashSet<String>,
        running: bool,
        cx: &App,
    ) -> bool {
        let (saved, _) = self.model_fields(source, settings);
        if source == "openaiOAuth" {
            return settings.open_ai_oauth.as_ref().is_some_and(|status| {
                status.connected && status.plan_usage_granted && !status.needs_reauth
            });
        }
        // A running API profile may receive its credentials from the environment.
        let runtime_credentials = running
            && !saved.has_api_key
            && !self.provider_connection_dirty(source, settings, cx);
        runtime_credentials
            || !self.provider_key(source, cx).trim().is_empty()
            || (saved.has_api_key && !keys_to_clear.contains(source))
            || (source == "gemini"
                && [
                    &self.gemini_project,
                    &self.gemini_credentials_file,
                    &self.gemini_base,
                ]
                .into_iter()
                .any(|input| !input.read(cx).value().trim().is_empty()))
    }

    pub(super) fn effective_provider_model(
        &self,
        source: &str,
        settings: &PublicSettings,
        cx: &App,
    ) -> String {
        let (saved, input) = self.model_fields(source, settings);
        let value = input.map(|input| input.read(cx).value());
        let model = value.as_deref().unwrap_or(saved.model(source)).trim();
        if model.is_empty() {
            saved.default_model(source).to_owned()
        } else {
            model.to_owned()
        }
    }

    pub(super) fn effective_provider_thinking(
        &self,
        source: &str,
        settings: &PublicSettings,
        cx: &App,
    ) -> String {
        let (saved, input) = self.model_fields(source, settings);
        let value = input.map(|input| input.read(cx).value());
        let model = value.as_deref().unwrap_or(saved.model(source)).trim();
        let connection = self.provider_connection_id(source, settings, cx);
        let picker = self.pickers.get(source);
        selected_level(picker, source, model, saved, connection).to_owned()
    }

    pub(super) fn model_summary(
        &self,
        source: &str,
        settings: &PublicSettings,
        runtime: Option<&ChatModel>,
        cx: &App,
    ) -> String {
        let (saved, input) = self.model_fields(source, settings);
        let value = input.map(|input| input.read(cx).value());
        let model = value.as_deref().unwrap_or(saved.model(source)).trim();
        let connection = self.provider_connection_id(source, settings, cx);
        let picker = self.pickers.get(source);
        let (id, level) = match runtime.filter(|model| model.catalog_provider == source) {
            Some(runtime) => (runtime.id.as_str(), runtime.thinking_level.as_str()),
            None => {
                let id = if model.is_empty() {
                    saved.default_model(source)
                } else {
                    model
                };
                (id, selected_level(picker, source, model, saved, connection))
            }
        };
        let mut summary = format!("{id} · {}", thinking_level_label(level));
        if let Some(context) = picker
            .and_then(|picker| picker.option(id, connection))
            .and_then(ProviderModel::context_label)
        {
            summary.push_str(&format!(" · {context}"));
        }
        summary
    }

    pub fn select_level(
        &mut self,
        provider: &'static str,
        level: String,
        settings: &PublicSettings,
        cx: &App,
    ) {
        let (saved, input) = self.model_fields(provider, settings);
        let id = input.map_or_else(
            || saved.model(provider).to_owned(),
            |i| i.read(cx).value().trim().to_owned(),
        );
        self.pickers.entry(provider.to_owned()).or_default().draft =
            (!level.is_empty()).then_some((id, level));
    }

    pub fn thinking_level(
        &self,
        provider: &str,
        settings: &PublicSettings,
        cx: &App,
    ) -> Option<&str> {
        let picker = self.pickers.get(provider)?;
        let (saved, input) = self.model_fields(provider, settings);
        let value = input.map(|i| i.read(cx).value());
        let model = value.as_deref().unwrap_or(saved.model(provider)).trim();
        picker.level_patch(
            model,
            saved.model(provider),
            self.provider_connection_id(provider, settings, cx),
        )
    }
}

fn selected_level<'a>(
    picker: Option<&'a ProviderPicker>,
    source: &str,
    model: &str,
    saved: &'a ProviderView,
    connection: Option<u64>,
) -> &'a str {
    let level = picker
        .and_then(|picker| picker.level_patch(model, saved.model(source), connection))
        .or_else(|| (model == saved.model(source)).then(|| saved.level(source)));
    level.filter(|level| !level.is_empty()).unwrap_or("high")
}

fn is_same_model_label(name: &str, id: &str) -> bool {
    fn normalize(text: &str) -> impl Iterator<Item = char> + '_ {
        text.chars()
            .filter(|ch| !ch.is_whitespace() && !matches!(ch, '-' | '_'))
            .flat_map(char::to_lowercase)
    }
    normalize(name).eq(normalize(id))
}

pub(super) fn model_menu_label(model: &ProviderModel) -> String {
    let name = model.name.trim();
    let mut label = if name.is_empty() || is_same_model_label(name, &model.id) {
        model.id.clone()
    } else {
        format!("{name} · {}", model.id)
    };
    if let Some(context) = model.context_label() {
        label.push_str(&format!(" · {context}"));
    }
    label
}

fn infer_thinking_levels(provider: &str, model: &str) -> Vec<String> {
    let model = model.to_ascii_lowercase();
    let standard = &["low", "medium", "high"][..];
    let levels = match provider {
        "openai" | "openaiOAuth" if model.starts_with("gpt-5-pro") => &["high"][..],
        "openai" | "openaiOAuth" if model.starts_with("gpt-5.1") => {
            &["off", "low", "medium", "high"][..]
        }
        "openai" | "openaiOAuth" if model.starts_with("gpt-5.") || model.starts_with("gpt-6") => {
            if model.contains("-pro") {
                &["medium", "high", "xhigh"][..]
            } else if model.contains("-codex") {
                &["low", "medium", "high", "xhigh"][..]
            } else {
                &["off", "low", "medium", "high", "xhigh"][..]
            }
        }
        "openai" | "openaiOAuth" if model.starts_with("gpt-5") => {
            &["minimal", "low", "medium", "high"][..]
        }
        "opencode-go" if model == "deepseek-v4.1-flash" => &["low", "high", "max"][..],
        "opencode-go" => &[][..],
        "grok" if model.starts_with("grok-4.3") => &["off", "low", "medium"][..],
        "grok" if model.starts_with("grok-4.6") || model.starts_with("grok-4.7") => {
            &["low", "medium", "high", "xhigh"][..]
        }
        "grok" if model.starts_with("grok-3-mini") => &["low", "high"][..],
        "gemini" | "googleAiStudio"
            if model.contains("gemini-4-hydrogen") || model.contains("gemini-4-neon") =>
        {
            &["low", "medium", "high", "xhigh"][..]
        }
        "gemini" | "googleAiStudio" if model.contains("gemini-3-pro") => &["low", "high"][..],
        "gemini" | "googleAiStudio"
            if model.contains("gemini-3")
                && model.contains("flash")
                && !model.contains("gemini-3.8") =>
        {
            &["minimal", "low", "medium", "high"][..]
        }
        "gemini" | "googleAiStudio" if model.contains("gemini-2.5-flash") => {
            &["off", "low", "medium", "high"][..]
        }
        "gemini" | "googleAiStudio" if model.contains("gemini-2.0") => &[][..],
        _ => standard,
    };
    levels.iter().map(|level| (*level).to_owned()).collect()
}

pub(super) fn render_picker<T: 'static>(
    provider: &'static str,
    settings: &PublicSettings,
    inputs: &SettingsInputs,
    cx: &Context<T>,
    refresh: impl Fn(&mut T, &'static str, &mut Context<T>) + 'static,
    choose: impl Fn(&mut T, &'static str, String, &mut Context<T>) + Copy + 'static,
) -> AnyElement {
    let (saved, input) = inputs.model_fields(provider, settings);
    let fallback = ProviderPicker::default();
    let picker = inputs.pickers.get(provider).unwrap_or(&fallback);
    let value = input.map(|i| i.read(cx).value());
    let model = value.as_deref().unwrap_or(saved.model(provider)).trim();
    let connection = inputs.provider_connection_id(provider, settings, cx);
    let catalog = picker.catalog(connection);
    let option = picker.option(model, connection);
    let selected = selected_level(Some(picker), provider, model, saved, connection);
    let default_model = catalog.map_or(saved.default_model(provider), |catalog| {
        &catalog.default_model
    });
    let mut row = h_flex().gap_2().items_center().flex_wrap().text_xs();
    if let Some(input) = input {
        let busy = picker.pending.is_some();
        row = row.child(
            Button::new(named_id(format!("fetch:{provider}")))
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
                .on_click(cx.listener(move |this, _, _, cx| refresh(this, provider, cx))),
        );
        {
            let catalog = catalog.cloned();
            let input = input.clone();
            let current =
                (!model.is_empty()).then(|| option.map_or(model, |m| m.id.as_str()).to_owned());
            let default_model = default_model.to_owned();
            let app = cx.weak_entity();
            row = row.child(
                Button::new(named_id(format!("models:{provider}")))
                    .secondary()
                    .small()
                    .label(catalog.as_ref().map_or_else(
                        || "选择模型".to_owned(),
                        |catalog| format!("选择模型（{}）", catalog.models.len()),
                    ))
                    .dropdown_caret(true)
                    .dropdown_menu(move |mut menu, _, _| {
                        menu = menu.scrollable(true).max_h(px(300.));
                        let reset = input.clone();
                        let app = app.clone();
                        menu = menu.item(
                            PopupMenuItem::new(format!("使用推荐默认（{default_model}）"))
                                .checked(current.is_none())
                                .on_click(move |_, window, cx| {
                                    reset.update(cx, |state, cx| state.set_value("", window, cx));
                                    let _ = app.update(cx, |this, cx| {
                                        choose(this, provider, String::new(), cx)
                                    });
                                }),
                        );
                        let Some(catalog) = &catalog else {
                            return menu;
                        };
                        menu = menu.separator();
                        for m in &catalog.models {
                            let id = m.id.clone();
                            let label = model_menu_label(m);
                            let input = input.clone();
                            menu = menu.item(
                                PopupMenuItem::new(label)
                                    .checked(current.as_ref() == Some(&id))
                                    .on_click(move |_, window, cx| {
                                        input.update(cx, |state, cx| {
                                            state.set_value(id.clone(), window, cx)
                                        });
                                    }),
                            );
                        }
                        menu
                    }),
            );
        }
    }
    let offline = saved.levels(provider);
    let effective_id = if model.is_empty() {
        default_model
    } else {
        model
    };
    let (levels, inferred) = if let Some(option) = option {
        (option.thinking_levels.as_slice(), option.inferred)
    } else if provider == "deepseek"
        || (!offline.is_empty()
            && (model == saved.model(provider)
                || (saved.model(provider).is_empty()
                    && effective_id == saved.default_model(provider))))
    {
        (offline, false)
    } else {
        (&[][..], true)
    };
    let fallback_levels;
    let levels = if inferred && option.is_none() {
        fallback_levels = infer_thinking_levels(provider, effective_id);
        &fallback_levels
    } else {
        levels
    };
    row = row.child(if inferred {
        "思考等级（推断）"
    } else {
        "思考等级"
    });
    if selected != "auto" && !levels.iter().any(|level| level == selected) {
        row = row.child(format!("当前 {} 未列出", thinking_level_label(selected)));
    }
    for level in levels
        .iter()
        .map(String::as_str)
        .chain((input.is_some() && !levels.iter().any(|level| level == "auto")).then_some("auto"))
    {
        let value = level.to_owned();
        let active = level == selected;
        let btn = Button::new(named_id(format!("level:{provider}:{level}")))
            .small()
            .label(thinking_level_label(level).to_owned())
            .selected(active);
        row = row.child(
            if active {
                btn.primary()
            } else {
                btn.secondary()
            }
            .on_click(
                cx.listener(move |this, _, _, cx| choose(this, provider, value.clone(), cx)),
            ),
        );
    }
    let mut panel = v_flex().gap_1().child(row);
    if connection.is_some() {
        panel = panel.child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child("连接设置有未保存的更改。"),
        );
    }
    if let Some(err) = &picker.error {
        panel = panel.child(
            a11y_alert(named_id(format!("provider-error:{provider}")), err.clone())
                .text_xs()
                .text_color(cx.theme().danger),
        );
    }
    panel.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_search_fields_still_decode_alongside_opencode_model() {
        let settings: PublicSettings = serde_json::from_str(r#"{
            "deepseek":{"webSearchMode":"deepseek_native"},
            "opencode-go":{"hasApiKey":true,"webSearchMode":"hosted_model",
                "webSearchPriority":["openai","grok","gemini"]}
        }"#).unwrap();
        let go = settings.opencode_go;
        assert!(go.has_api_key);
        assert_eq!(go.web_search_mode, "hosted_model");
        assert_eq!(go.web_search_priority[0], "openai");
        assert_eq!(settings.deepseek.web_search_mode, "deepseek_native");
        let default = go.default_model("opencode-go");
        assert_eq!(default, "deepseek-v4.1-flash");
        assert_eq!(infer_thinking_levels("opencode-go", default), ["low", "high", "max"]);
        assert!(infer_thinking_levels("opencode-go", "custom").is_empty());
    }

    #[test]
    fn draft_tracks_only_its_model_and_preserves_manual_entry() {
        let catalog: ProviderCatalog=serde_json::from_str(r#"{
            "defaultModel":"a", "source":"openai", "models":[
                {"id":"a","thinkingLevels":["high","low"],"defaultThinking":"high","inferred":false},
                {"id":"b","defaultThinking":"auto","inferred":true}
            ]
        }"#).unwrap();
        let mut picker = ProviderPicker {
            catalog: Some(Arc::new(catalog)),
            ..Default::default()
        };
        let saved = ProviderView {
            thinking_level: "low".into(),
            ..Default::default()
        };
        assert_eq!(picker.option("", None).unwrap().id, "a");
        assert_eq!(picker.level_patch("", &saved.model, None), None);
        picker.draft = Some((String::new(), "high".into()));
        assert_eq!(picker.level_patch("", &saved.model, None), Some("high"));
        assert_eq!(picker.level_patch("b", &saved.model, None), Some("auto"));
        assert_eq!(picker.level_patch("custom", &saved.model, None), None);
    }

    #[test]
    fn recommendation_uses_alias_and_keeps_saved_catalog_separate_from_preview() {
        let catalog: ProviderCatalog = serde_json::from_value(json!({
            "defaultModel": "latest",
            "models": [
                {"id":"snapshot","aliases":["latest","exact"],"defaultThinking":"high","inferred":false},
                {"id":"exact","defaultThinking":"auto","inferred":true}
            ]
        })).unwrap();
        let preview: ProviderCatalog = serde_json::from_value(json!({
            "defaultModel": "preview",
            "models": [{"id":"preview","defaultThinking":"high","inferred":true}]
        }))
        .unwrap();
        let mut picker = ProviderPicker {
            catalog: Some(Arc::new(catalog)),
            preview: Some((1, Arc::new(preview))),
            draft: Some(("exact".into(), "low".into())),
            ..Default::default()
        };
        let saved = ProviderView {
            model: "exact".into(),
            thinking_level: "medium".into(),
            ..Default::default()
        };
        assert_eq!(picker.option("exact", None).unwrap().id, "exact");
        assert_eq!(picker.option("", None).unwrap().id, "snapshot");
        assert_eq!(picker.option("", Some(1)).unwrap().id, "preview");
        assert!(picker.option("", Some(2)).is_none());
        picker.draft = None;
        assert_eq!(picker.level_patch("", &saved.model, None), Some("high"));
        assert_eq!(picker.level_patch("exact", &saved.model, None), None);
    }

    #[test]
    fn offline_models_and_custom_models_have_thinking_options() {
        let saved = ProviderView {
            model: "api-model".into(),
            thinking_level: "off".into(),
            oauth_model: "oauth-model".into(),
            oauth_thinking_level: "xhigh".into(),
            oauth_thinking_levels: vec!["high".into(), "xhigh".into()],
            ..Default::default()
        };
        let picker = ProviderPicker::default();
        assert_eq!(
            selected_level(Some(&picker), "openai", "api-model", &saved, None),
            "off"
        );
        assert_eq!(
            selected_level(Some(&picker), "openaiOAuth", "oauth-model", &saved, None),
            "xhigh"
        );
        assert_eq!(saved.levels("openaiOAuth"), ["high", "xhigh"]);
        assert_eq!(
            infer_thinking_levels("openaiOAuth", "custom"),
            ["low", "medium", "high"]
        );
        assert_eq!(
            infer_thinking_levels("grok", "grok-4.3"),
            ["off", "low", "medium"]
        );
        assert_eq!(thinking_level_label("auto"), "模型默认");
        assert_eq!(thinking_level_label("off"), "关闭");
        assert_eq!(thinking_level_label("minimal"), "极低");
        assert_eq!(thinking_level_label("low"), "低");
        assert_eq!(thinking_level_label("medium"), "中");
        assert_eq!(thinking_level_label("high"), "高");
        assert_eq!(thinking_level_label("xhigh"), "超高");
        assert_eq!(thinking_level_label("max"), "最高");
    }

    #[test]
    fn dirty_check_only_visits_active_modes() {
        let hidden_drafts = ["openaiOAuth", "googleAiStudio"];
        assert_eq!(
            active_model_sources(false, false),
            ["openai", "deepseek", "opencode-go", "gemini", "grok"]
        );
        assert!(
            !active_model_sources(false, false)
                .into_iter()
                .any(|source| hidden_drafts.contains(&source))
        );
        assert_eq!(
            active_model_sources(true, false),
            ["openaiOAuth", "deepseek", "opencode-go", "gemini", "grok"]
        );
        assert_eq!(
            active_model_sources(false, true),
            ["openai", "deepseek", "opencode-go", "googleAiStudio", "grok"]
        );
    }

    #[test]
    fn model_menu_label_deduplicates_case_and_separator_variants() {
        let model = |id: &str, name: &str, context_window: u64| -> ProviderModel {
            serde_json::from_value(json!({
                "id": id,
                "name": name,
                "defaultThinking": "high",
                "inferred": false,
                "tokenLimits": { "contextWindow": context_window }
            }))
            .unwrap()
        };

        assert_eq!(
            model_menu_label(&model("gpt-6.2-sol", "GPT-6.2-Sol", 500_000)),
            "gpt-6.2-sol · 500K"
        );
        assert_eq!(
            model_menu_label(&model("gpt-6.1-terra", "GPT-6.1 Terra", 500_000)),
            "gpt-6.1-terra · 500K"
        );
        assert_eq!(
            model_menu_label(&model("gemini-2.5-pro", "Gemini 2.5 Pro", 1_048_576)),
            "gemini-2.5-pro · 1048K"
        );
        assert_eq!(
            model_menu_label(&model("deepseek-chat", "", 0)),
            "deepseek-chat"
        );
        assert_eq!(
            model_menu_label(&model(
                "gemini-2.5-pro-exp-03-25",
                "Gemini 2.5 Pro Experimental",
                1_048_576
            )),
            "Gemini 2.5 Pro Experimental · gemini-2.5-pro-exp-03-25 · 1048K"
        );
    }
}
