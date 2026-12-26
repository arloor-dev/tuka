pub mod a11y;
pub mod ansi;
pub mod app_shell;
pub mod chat_view;
pub mod clipboard_image;
#[cfg(feature="code-highlighting")]
mod code_highlight;
pub mod image_cache;
pub mod image_viewer;
pub mod markdown_view;
pub mod mermaid;
pub mod memory_view;
pub mod model_icons;
pub mod preferences;
pub mod qr;
pub mod question_panel;
pub mod selectable_text;
pub mod settings_view;
pub mod sidebar_model;
pub mod spinner;
pub mod theme;

use gpui::{App, Window};
use std::rc::Rc;

type AppAction = Rc<dyn Fn(&mut App)>;
type AppCallback<T> = Rc<dyn Fn(T, &mut App)>;
type AppCallback2<T, U> = Rc<dyn Fn(T, U, &mut App)>;
type WindowAction = Rc<dyn Fn(&mut Window, &mut App)>;
type WindowCallback<T> = Rc<dyn Fn(T, &mut Window, &mut App)>;
mod terminal;
pub(crate) use terminal::init_terminal_settings;
#[cfg(all(target_os = "macos", feature = "timeline-bench"))]
pub(crate) use terminal::STAGE_POSITION;
