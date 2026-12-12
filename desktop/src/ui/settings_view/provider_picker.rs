use super::*;
use gpui_component::menu::{DropdownMenu, PopupMenuItem};
use std::sync::Arc;

#[derive(Default)]
pub struct ProviderPicker {
    pub catalog: Option<Arc<ProviderCatalog>>,
    pub pending: Option<u64>,
    pub error: Option<String>,
    // Bind the choice to the model input, including a blank (default) model.
    draft: Option<(String, String)>,
}

impl ProviderPicker {
    fn option(&self, model: &str) -> Option<&ProviderModel> {
        let catalog = self.catalog.as_ref()?;
        let id = if model.is_empty() {
            &catalog.default_model
        } else {
            model
        };
        catalog.models.iter().find(|m| m.id == id)
    }

    fn level_patch(&self, model: &str, saved: &ProviderView) -> Option<&str> {
        if let Some((id, level)) = &self.draft
            && id == model
        {
            return Some(level);
        }
        if model != saved.model {
            return self.option(model).map(|m| m.default_thinking.as_str());
        }
        None
    }
}

impl SettingsInputs {
    fn model_fields<'a>(
        &'a self,
        provider: &str,
        settings: &'a PublicSettings,
    ) -> (&'a ProviderView, Option<&'a Entity<InputState>>) {
        match provider {
            "deepseek" => (&settings.deepseek, None),
            "openai" | "openaiOAuth" => (&settings.openai, Some(&self.openai_model)),
            "grok" => (&settings.grok, Some(&self.grok_model)),
            "googleAiStudio" => (
                &settings.google_ai_studio,
                Some(&self.google_ai_studio_model),
            ),
            "gemini" => (&settings.gemini, Some(&self.gemini_model)),
            _ => unreachable!(),
        }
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
            || saved.model.clone(),
            |i| i.read(cx).value().trim().to_owned(),
        );
        self.pickers.entry(provider).or_default().draft = Some((id, level));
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
        let model = value.as_deref().unwrap_or(&saved.model).trim();
        picker.level_patch(model, saved)
    }

    pub(super) fn levels_dirty(&self, settings: &PublicSettings, cx: &App) -> bool {
        self.pickers.keys().any(|provider| {
            let (saved, _) = self.model_fields(provider, settings);
            self.thinking_level(provider, settings, cx)
                .is_some_and(|level| level != saved.thinking_level)
        })
    }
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
    let model = value.as_deref().unwrap_or(&saved.model).trim();
    let option = picker.option(model);
    let selected = picker.level_patch(model, saved).unwrap_or_else(|| {
        if model == saved.model {
            &saved.thinking_level
        } else {
            ""
        }
    });
    let selected = if selected.is_empty() {
        "high"
    } else {
        selected
    };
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
                } else if picker.catalog.is_some() {
                    "刷新列表"
                } else {
                    "拉取模型"
                })
                .on_click(cx.listener(move |this, _, _, cx| refresh(this, provider, cx))),
        );
        if let Some(catalog) = picker.catalog.clone() {
            let input = input.clone();
            let current = option.map(|m| m.id.clone());
            row = row.child(
                Button::new(named_id(format!("models:{provider}")))
                    .secondary()
                    .small()
                    .label(format!("选择模型（{}）", catalog.models.len()))
                    .dropdown_caret(true)
                    .dropdown_menu(move |mut menu, _, _| {
                        menu = menu.scrollable(true).max_h(px(300.));
                        for m in &catalog.models {
                            let id = m.id.clone();
                            let label = if m.name.is_empty() || m.name == id {
                                id.clone()
                            } else {
                                format!("{} · {}", m.name, id)
                            };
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
    let levels = option.map_or(&saved.thinking_levels, |m| &m.thinking_levels);
    row = row.child(if option.is_some_and(|m| m.inferred) {
        "思考等级（推断）"
    } else {
        "思考等级"
    });
    if input.is_some() && option.is_none() {
        row = row.child(format!(
            "{selected} · {}",
            if picker.catalog.is_some() {
                "请选择列表中的模型"
            } else {
                "拉取后可选"
            }
        ));
    } else {
        if selected != "auto" && !levels.iter().any(|l| l == selected) {
            row = row.child(format!("当前 {selected} 未列出"));
        }
        for level in levels
            .iter()
            .map(String::as_str)
            .chain(input.is_some().then_some("auto"))
        {
            let value = level.to_owned();
            let label = match level {
                "off" => "关闭",
                "auto" => "模型默认",
                other => other,
            };
            row =
                row.child(
                    Button::new(named_id(format!("level:{provider}:{level}")))
                        .small()
                        .secondary()
                        .label(label.to_owned())
                        .selected(level == selected)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            choose(this, provider, value.clone(), cx)
                        })),
                );
        }
    }
    let mut panel = v_flex().gap_1().child(row);
    if provider == "grok" {
        panel = panel.child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child("模型列表只请求生效的 Grok Base URL，不会切换到其他地址。"),
        );
    }
    if let Some(err) = &picker.error {
        panel = panel.child(
            div()
                .text_xs()
                .text_color(cx.theme().danger)
                .child(err.clone()),
        );
    }
    panel.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(picker.option("").unwrap().id, "a");
        assert_eq!(picker.level_patch("", &saved), None);
        picker.draft = Some((String::new(), "high".into()));
        assert_eq!(picker.level_patch("", &saved), Some("high"));
        assert_eq!(picker.level_patch("b", &saved), Some("auto"));
        assert_eq!(picker.level_patch("custom", &saved), None);
    }
}
