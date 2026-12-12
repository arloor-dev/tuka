use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RectDTO {
    pub h: f64,
    pub w: f64,
    pub x: f64,
    pub y: f64,
}

impl RectDTO {
    pub fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self {
            x: (x * 10.0).round() / 10.0,
            y: (y * 10.0).round() / 10.0,
            w: (w * 10.0).round() / 10.0,
            h: (h * 10.0).round() / 10.0,
        }
    }

    pub fn center_x(&self) -> f64 {
        self.x + self.w / 2.0
    }

    pub fn center_y(&self) -> f64 {
        self.y + self.h / 2.0
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowInfo {
    pub app_name: String,
    pub bounds: RectDTO,
    pub bundle_id: String,
    pub is_frontmost: bool,
    #[serde(default)]
    pub is_hidden: bool,
    #[serde(default)]
    pub is_minimized: bool,
    pub is_on_screen: bool,
    #[serde(default)]
    pub is_other_desktop: bool,
    pub pid: u32,
    pub title: String,
    pub window_id: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DoctorResult {
    pub accessibility: bool,
    pub hints: Vec<String>,
    pub is_elevated: bool,
    pub ok: bool,
    pub os_version: String,
    pub platform: String,
    pub screen_recording: bool,
    #[serde(default)]
    pub screen_locked: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunningAppInfo {
    pub pid: u32,
    pub name: String,
    pub bundle_id: String,
    pub is_hidden: bool,
    pub is_tray: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AxNode {
    pub actions: Vec<String>,
    pub ax_path: Vec<usize>,
    #[serde(default)]
    pub depth: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub enabled: bool,
    pub focused: bool,
    pub frame: RectDTO,
    #[serde(rename = "ref")]
    pub node_ref: String,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subrole: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotResult {
    pub node_count: usize,
    pub nodes: Vec<AxNode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub truncated: bool,
    pub window: WindowInfo,
}

#[derive(Debug, Default)]
pub struct SnapshotFormatOptions {
    pub with_bounds: bool,
    pub query: Option<String>,
    pub previous: Option<SnapshotResult>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenshotResult {
    pub annotated: bool,
    pub capture_method: String,
    pub grid: bool,
    pub height: u32,
    pub node_count: usize,
    pub path: String,
    pub width: u32,
    pub window: WindowInfo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    Ax,
    PidEvent,
    Activated,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionResult {
    pub action: String,
    pub detail: String,
    pub mode: ExecutionMode,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_pid: Option<u32>,
    pub restored_focus: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screenshot_path: Option<String>,
    pub window: WindowInfo,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ErrorResponse {
    pub code: String,
    pub error: String,
    pub ok: bool,
}

#[derive(Debug, Clone, Default)]
pub struct WindowSelector {
    pub window_id: Option<u64>,
    pub app: Option<String>,
    pub title: Option<String>,
    pub pid: Option<u32>,
}

impl WindowSelector {
    pub fn is_empty(&self) -> bool {
        self.window_id.is_none()
            && self.pid.is_none()
            && self
                .app
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty)
            && self
                .title
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty)
    }
}

pub fn host_allow_focus() -> bool {
    parse_allow_focus(std::env::var("TUKA_COMPUTER_ALLOW_FOCUS").ok().as_deref())
}

pub fn parse_allow_focus(raw: Option<&str>) -> bool {
    let Some(val) = raw.map(|s| s.trim().to_ascii_lowercase()) else {
        return true;
    };
    if val.is_empty() {
        return true;
    }
    !matches!(val.as_str(), "0" | "false" | "no" | "off")
}

#[derive(Debug, Clone)]
pub struct ActionOptions {
    pub allow_focus: bool,
    pub restore_focus: bool,
    pub wait_ms: u64,
    pub screenshot_out: Option<String>,
    pub annotate_screenshot: bool,
    pub grid_screenshot: bool,
    pub allow_sensitive: bool,
}

impl Default for ActionOptions {
    fn default() -> Self {
        Self {
            allow_focus: host_allow_focus(),
            restore_focus: true,
            wait_ms: 150,
            screenshot_out: None,
            annotate_screenshot: false,
            grid_screenshot: false,
            allow_sensitive: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CtlError {
    pub code: String,
    pub message: String,
}

impl CtlError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn to_response(&self) -> ErrorResponse {
        ErrorResponse {
            ok: false,
            code: self.code.clone(),
            error: self.message.clone(),
        }
    }
}

impl fmt::Display for CtlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for CtlError {}

pub type CtlResult<T> = Result<T, CtlError>;

pub fn sort_json_value(val: serde_json::Value) -> serde_json::Value {
    match val {
        serde_json::Value::Object(map) => {
            let mut entries: Vec<(String, serde_json::Value)> = map.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            let mut out = serde_json::Map::new();
            for (k, v) in entries {
                out.insert(k, sort_json_value(v));
            }
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(arr) => {
            serde_json::Value::Array(arr.into_iter().map(sort_json_value).collect())
        }
        other => other,
    }
}

/// Directional input shared by the CLI and MCP; signs belong to the controller.
#[derive(Debug, PartialEq)]
pub struct ScrollInput {
    pub direction: &'static str,
    pub amount: i32,
    pub dx: i32,
    pub dy: i32,
}

impl ScrollInput {
    pub fn parse(direction: Option<&str>, amount: Option<&str>) -> CtlResult<Self> {
        let amount = amount.unwrap_or("120").parse::<i32>().map_err(|_| {
            CtlError::new("invalid_argument", "amount 必须是正整数。")
        })?;
        // WM_MOUSE(W)HEEL carries a signed 16-bit delta per message.
        if !(1..=32767).contains(&amount) {
            return Err(CtlError::new("invalid_argument", "amount 必须介于 1 和 32767 之间。"));
        }
        // WM_MOUSEHWHEEL: positive means right (unlike Quartz horizontal input).
        // https://learn.microsoft.com/en-us/windows/win32/inputdev/wm-mousehwheel
        let (direction, dx, dy) = match direction {
            Some("up") => ("up", 0, amount),
            Some("down") => ("down", 0, -amount),
            Some("left") => ("left", -amount, 0),
            Some("right") => ("right", amount, 0),
            _ => return Err(CtlError::new("invalid_argument", "需要 direction：up、down、left 或 right。")),
        };
        Ok(Self { direction, amount, dx, dy })
    }
}
