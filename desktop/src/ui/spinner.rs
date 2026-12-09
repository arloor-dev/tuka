use gpui::{
    App, Hsla, IntoElement, ParentElement as _, RenderOnce, Styled as _, TimedTransformation,
    Transformation, Window, div, prelude::FluentBuilder as _, svg,
};
use gpui_component::{Sizable, Size, resolve_icon_path};
use gpui_kit_assets::IconName;
use std::time::Duration;

// Cap scene-driven spinner presentation to 30 fps (33.3 ms — an exact divisor
// of 60/90/120/240/480 Hz displays) so GPUI's FramePacer skips intermediate
// vsync ticks without calling `present()` / `-[CAMetalLayer nextDrawable]`,
// preventing macOS GCD main-queue starvation (Zed #67699) while staying above
// the 24 fps smooth-motion threshold. The CADisplayLink itself still fires, and
// `Svg::with_timed_transformation` advances the sprite in the scene without
// calling `cx.notify(TukaApp)` or re-rendering the full chat timeline.
pub(crate) const SPINNER_MAX_FPS: f32 = 30.0;
const SPINNER_PERIOD: Duration = Duration::from_millis(800);
const SPINNER_ICON: IconName = IconName::LoaderCircle;

/// A scene-animated loading spinner that avoids triggering full-view re-renders
/// and caps GPU presentation rate to prevent macOS main-queue starvation.
#[derive(IntoElement)]
pub struct Spinner {
    size: Size,
    speed: Duration,
    color: Option<Hsla>,
}

impl Spinner {
    pub fn new() -> Self {
        Self {
            size: Size::Medium,
            speed: SPINNER_PERIOD,
            color: None,
        }
    }

    pub fn color(mut self, color: Hsla) -> Self {
        self.color = Some(color);
        self
    }

    fn timed_transformation(&self) -> TimedTransformation {
        // Keep the default `Easing::Linear` so rotation stays at a constant
        // angular velocity instead of pausing at the start/end of every turn.
        TimedTransformation::rotation(self.speed, Transformation::default())
            .with_max_fps(SPINNER_MAX_FPS)
    }
}

impl Default for Spinner {
    fn default() -> Self {
        Self::new()
    }
}

impl Sizable for Spinner {
    fn with_size(mut self, size: impl Into<Size>) -> Self {
        self.size = size.into();
        self
    }
}

impl RenderOnce for Spinner {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let text_color = self.color.unwrap_or_else(|| window.text_style().color);
        let path = resolve_icon_path(SPINNER_ICON.path(), cx);
        let spin = self.timed_transformation();

        div().child(
            svg()
                .flex_shrink_0()
                .text_color(text_color)
                .map(|this| match self.size {
                    Size::Size(px) => this.size(px),
                    Size::XSmall => this.size_3(),
                    Size::Small => this.size_3p5(),
                    Size::Medium => this.size_4(),
                    Size::Large => this.size_6(),
                })
                .path(path)
                .with_timed_transformation(spin),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spinner_timed_transformation_uses_linear_30fps_rotation() {
        let expected = TimedTransformation::rotation(SPINNER_PERIOD, Transformation::default())
            .with_max_fps(30.0);
        assert_eq!(Spinner::new().timed_transformation(), expected);
        assert_eq!(SPINNER_MAX_FPS, 30.0);
        assert_eq!(SPINNER_PERIOD, Duration::from_millis(800));
    }

    #[test]
    fn spinner_icon_asset_is_asymmetric_and_embedded() {
        use gpui::AssetSource as _;

        assert_eq!(SPINNER_ICON, IconName::LoaderCircle);
        let bytes = gpui_kit_assets::AllAssets
            .load(SPINNER_ICON.path().as_ref())
            .expect("spinner icon asset lookup should succeed")
            .expect("spinner icon SVG should be embedded in AllAssets");
        assert!(!bytes.is_empty());
    }

    #[test]
    fn spinner_builders_preserve_size_and_color() {
        let color = gpui::hsla(0.5, 0.5, 0.5, 1.0);
        let spinner = Spinner::new().xsmall().color(color);
        assert_eq!(spinner.size, Size::XSmall);
        assert_eq!(spinner.color, Some(color));

        let small = Spinner::new().small();
        assert_eq!(small.size, Size::Small);
    }
}
