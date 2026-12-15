use gpui::{AnyElement, App, Hsla, IntoElement as _, ParentElement as _, SharedString, Styled as _, px, rgb};
use gpui_component::{ActiveTheme, Icon, h_flex};
use gpui_kit_assets::IconName;

pub const DEEPSEEK_SVG_PATH: &str = "tuka/models/deepseek.svg";
pub const OPENAI_SVG_PATH: &str = "tuka/models/openai.svg";
pub const GROK_SVG_PATH: &str = "tuka/models/grok.svg";
pub const GEMINI_SVG_PATH: &str = "tuka/models/gemini.svg";
pub const OPENCODE_SVG_PATH: &str = "tuka/models/opencode.svg";

const DEEPSEEK_SVG_BYTES: &[u8] = include_bytes!("../../assets/models/deepseek.svg");
const OPENAI_SVG_BYTES: &[u8] = include_bytes!("../../assets/models/openai.svg");
const GROK_SVG_BYTES: &[u8] = include_bytes!("../../assets/models/grok.svg");
const GEMINI_SVG_BYTES: &[u8] = include_bytes!("../../assets/models/gemini.svg");
const OPENCODE_SVG_BYTES: &[u8] = include_bytes!("../../assets/models/opencode.svg");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelProvider {
    DeepSeek,
    OpenAI,
    Grok,
    Gemini,
    OpenCodeGo,
}

impl ModelProvider {
    pub fn parse(raw: &str) -> Option<Self> {
        let normalized = raw.trim().to_ascii_lowercase();
        if normalized.is_empty() {
            return None;
        }
        if normalized == "deepseek"
            || normalized == "deepseek_responses"
            || normalized.starts_with("deepseek")
        {
            Some(Self::DeepSeek)
        } else if normalized == "openai"
            || normalized.starts_with("openai")
            || normalized.starts_with("gpt-")
            || normalized.starts_with("o1")
            || normalized.starts_with("o3")
            || normalized.starts_with("o4")
        {
            Some(Self::OpenAI)
        } else if normalized == "grok"
            || normalized == "grok_responses"
            || normalized.starts_with("grok")
            || normalized == "xai"
        {
            Some(Self::Grok)
        } else if normalized == "gemini"
            || normalized == "google_ai_studio"
            || normalized.starts_with("gemini")
        {
            Some(Self::Gemini)
        } else if normalized == "opencode-go" {
            Some(Self::OpenCodeGo)
        } else {
            None
        }
    }

    pub fn asset_path(self) -> &'static str {
        match self {
            Self::DeepSeek => DEEPSEEK_SVG_PATH,
            Self::OpenAI => OPENAI_SVG_PATH,
            Self::Grok => GROK_SVG_PATH,
            Self::Gemini => GEMINI_SVG_PATH,
            Self::OpenCodeGo => OPENCODE_SVG_PATH,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::DeepSeek => "DeepSeek",
            Self::OpenAI => "OpenAI",
            Self::Grok => "Grok",
            Self::Gemini => "Gemini",
            Self::OpenCodeGo => "OpenCode Go",
        }
    }

    pub fn icon_color(self, cx: &App) -> Hsla {
        match self {
            Self::DeepSeek => rgb(0x5786fe).into(),
            Self::Gemini => rgb(0x4e86f6).into(),
            Self::OpenAI | Self::Grok | Self::OpenCodeGo => cx.theme().foreground,
        }
    }

    pub fn badge_bg(self, cx: &App) -> Hsla {
        let theme = cx.theme();
        let is_dark = theme.mode.is_dark();
        let alpha = if is_dark { 0.16 } else { 0.10 };
        match self {
            Self::DeepSeek => Hsla::from(rgb(0x5786fe)).opacity(alpha),
            Self::Gemini => Hsla::from(rgb(0x4e86f6)).opacity(alpha),
            Self::OpenAI | Self::Grok | Self::OpenCodeGo => theme.muted,
        }
    }
}

pub fn load_model_asset(path: &str) -> Option<&'static [u8]> {
    match path {
        DEEPSEEK_SVG_PATH => Some(DEEPSEEK_SVG_BYTES),
        OPENAI_SVG_PATH => Some(OPENAI_SVG_BYTES),
        GROK_SVG_PATH => Some(GROK_SVG_BYTES),
        GEMINI_SVG_PATH => Some(GEMINI_SVG_BYTES),
        OPENCODE_SVG_PATH => Some(OPENCODE_SVG_BYTES),
        _ => None,
    }
}

pub fn list_model_assets() -> Vec<SharedString> {
    vec![
        DEEPSEEK_SVG_PATH.into(),
        OPENAI_SVG_PATH.into(),
        GROK_SVG_PATH.into(),
        GEMINI_SVG_PATH.into(),
        OPENCODE_SVG_PATH.into(),
    ]
}

pub fn model_display_name(raw: &str) -> String {
    let trimmed = raw.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "deepseek" => ModelProvider::DeepSeek.display_name().to_string(),
        "openai" => ModelProvider::OpenAI.display_name().to_string(),
        "grok" => ModelProvider::Grok.display_name().to_string(),
        "opencode-go" => "OpenCode Go".to_string(),
        "gemini" => ModelProvider::Gemini.display_name().to_string(),
        _ => trimmed.to_string(),
    }
}

pub fn model_logo_icon(raw: &str, cx: &App) -> Icon {
    if let Some(provider) = ModelProvider::parse(raw) {
        Icon::default()
            .path(provider.asset_path())
            .text_color(provider.icon_color(cx))
    } else {
        Icon::new(IconName::Sparkles).text_color(cx.theme().muted_foreground)
    }
}

pub fn model_logo_badge(raw: &str, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let is_dark = theme.mode.is_dark();
    let bg = ModelProvider::parse(raw)
        .map(|provider| provider.badge_bg(cx))
        .unwrap_or(theme.muted);
    h_flex()
        .size(px(28.))
        .flex_shrink_0()
        .justify_center()
        .items_center()
        .rounded(px(8.))
        .bg(bg)
        .border_1()
        .border_color(crate::ui::theme::subtle_card_border(is_dark))
        .child(model_logo_icon(raw, cx).size(px(16.)))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_known_provider_and_model_ids() {
        assert_eq!(ModelProvider::parse("deepseek"), Some(ModelProvider::DeepSeek));
        assert_eq!(ModelProvider::parse("DeepSeek"), Some(ModelProvider::DeepSeek));
        assert_eq!(
            ModelProvider::parse("deepseek-v4-flash"),
            Some(ModelProvider::DeepSeek)
        );
        assert_eq!(ModelProvider::parse("openai"), Some(ModelProvider::OpenAI));
        assert_eq!(ModelProvider::parse("gpt-5.6-terra"), Some(ModelProvider::OpenAI));
        assert_eq!(ModelProvider::parse("grok"), Some(ModelProvider::Grok));
        assert_eq!(ModelProvider::parse("grok-4.6"), Some(ModelProvider::Grok));
        assert_eq!(ModelProvider::parse("opencode-go"), Some(ModelProvider::OpenCodeGo));
        assert_eq!(ModelProvider::parse("gemini"), Some(ModelProvider::Gemini));
        assert_eq!(
            ModelProvider::parse("gemini-4-hydrogen"),
            Some(ModelProvider::Gemini)
        );
        assert_eq!(ModelProvider::parse(""), None);
        assert_eq!(ModelProvider::parse("custom-model"), None);
    }

    #[test]
    fn formats_display_names_and_preserves_custom_names() {
        assert_eq!(model_display_name("deepseek"), "DeepSeek");
        assert_eq!(model_display_name("openai"), "OpenAI");
        assert_eq!(model_display_name("grok"), "Grok");
        assert_eq!(model_display_name("gemini"), "Gemini");
        assert_eq!(model_display_name("opencode-go"), "OpenCode Go");
        assert_eq!(model_display_name("custom-llm"), "custom-llm");
    }

    #[test]
    fn embedded_model_svg_assets_are_non_empty_svg_documents() {
        for path in list_model_assets() {
            let bytes = load_model_asset(path.as_ref())
                .unwrap_or_else(|| panic!("missing embedded asset for {path}"));
            let text = std::str::from_utf8(bytes).expect("svg should be valid utf-8");
            assert!(text.contains("<svg"), "{path} should contain <svg");
            assert!(text.contains("</svg>"), "{path} should contain </svg>");
            assert!(text.contains("<path"), "{path} should contain <path");
        }
    }
}
