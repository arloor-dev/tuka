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
    pub is_on_screen: bool,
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
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AxNode {
    pub actions: Vec<String>,
    pub ax_path: Vec<usize>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestedMode {
    Auto,
    Background,
    Activate,
}

impl RequestedMode {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "background" => Self::Background,
            "activate" => Self::Activate,
            _ => Self::Auto,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ActionOptions {
    pub mode: RequestedMode,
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
            mode: RequestedMode::Auto,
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

/// Serializes any Serialize value with sorted object keys (deterministic JSON output).
pub fn to_json_string<T: Serialize>(value: &T, pretty: bool) -> CtlResult<String> {
    let val = serde_json::to_value(value)
        .map_err(|e| CtlError::new("encode_error", format!("JSON 编码失败：{e}")))?;
    let sorted = sort_json_value(val);
    let res = if pretty {
        serde_json::to_string_pretty(&sorted)
    } else {
        serde_json::to_string(&sorted)
    };
    res.map_err(|e| CtlError::new("encode_error", format!("JSON 序列化失败：{e}")))
}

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
