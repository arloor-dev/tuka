use crate::engine;
use crate::models::{
    ActionOptions, CtlError, ScrollInput, SnapshotFormatOptions, WindowSelector,
    sort_json_value,
};
use crate::output_formatter;
use crate::window_manager;
use base64::Engine as _;
use serde_json::{Map, Value, json};
use std::io::{self, BufRead, Write};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn run_stdio_loop() {
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    for line_res in stdin.lock().lines() {
        let Ok(line) = line_res else {
            break;
        };
        if line.trim().is_empty() {
            continue;
        }
        if let Some(reply) = handle_line(&line) {
            let _ = writeln!(stdout, "{reply}");
            let _ = stdout.flush();
        }
    }
}

const SERVER_INSTRUCTIONS: &str = "Background-first Windows desktop controller with automatic routing. Tool results use compact text.\n\
1. Use `win_snapshot` to inspect UI Automation `@eN` controls before calling `win_click` or `win_fill` by ref. Use `interactiveOnly` or `query` to narrow the output, `withBounds` for logical coordinates, and `diff` to compare with the cached snapshot.\n\
2. Routing is automatic (no `mode` parameter). Plain clicks try L1 UIA press by ref or L1.5 UIA hit-testing by coordinates, then fall back to L2 `PostMessageW`. Scrolling and typing default to L2. Focus switching is controlled by host policy (`TUKA_COMPUTER_ALLOW_FOCUS`).\n\
3. Snapshot and screenshot are read-only and can target hidden, minimized, offscreen, and other-desktop windows without changing focus. Use `win_show` before input to hidden, tray, minimized, or same-desktop offscreen windows.\n\
4. For an other-desktop interaction, call `win_show` with `restoreFocus: false`, keep `previousPid`, and pass it to `win_restore_focus` after the interaction. Run focus-changing calls serially.";

pub fn handle_line(line: &str) -> Option<String> {
    let req: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(_) => {
            return Some(encode_json(json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32700, "message": "Parse error" }
            })));
        }
    };

    let obj = req.as_object()?;
    let id = obj.get("id").cloned()?; // Notifications have no id -> return None
    let method = obj.get("method").and_then(Value::as_str).unwrap_or("");
    let params = obj.get("params").and_then(Value::as_object);

    let response = match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "instructions": SERVER_INSTRUCTIONS,
                "serverInfo": { "name": "win-ctl", "version": "1.1.0" }
            }
        }),
        "ping" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {}
        }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "tools": tool_definitions() }
        }),
        "tools/call" => {
            let name = params
                .and_then(|p| p.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let args = params
                .and_then(|p| p.get("arguments"))
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();

            match dispatch_tool(name, &args) {
                Ok(result_obj) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": result_obj
                }),
                Err(DispatchError::UnknownTool(tool_name)) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32602, "message": format!("Unknown tool: {tool_name}") }
                }),
                Err(DispatchError::Tool(err)) => {
                    let text = output_formatter::format_error(&err.to_response());
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": text_tool_result(text, true)
                    })
                }
            }
        }
        _ => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("Method not found: {method}") }
        }),
    };

    Some(encode_json(response))
}

enum DispatchError {
    UnknownTool(String),
    Tool(CtlError),
}

impl From<CtlError> for DispatchError {
    fn from(value: CtlError) -> Self {
        Self::Tool(value)
    }
}

fn dispatch_tool(name: &str, args: &Map<String, Value>) -> Result<Value, DispatchError> {
    let canonical = name.strip_prefix("mac_").map(|rest| format!("win_{rest}"));
    let effective = canonical.as_deref().unwrap_or(name);

    match effective {
        "win_doctor" => {
            let res = engine::doctor();
            Ok(text_tool_result(output_formatter::format_doctor(&res), false))
        }
        "win_list_windows" => {
            let app = arg_str(args, "app");
            let title = arg_str(args, "title");
            let pid = arg_u64(args, "pid").and_then(|v| u32::try_from(v).ok());
            let include_offscreen = !arg_bool(args, "onScreenOnly").unwrap_or(false);
            let res = engine::list_windows(app.as_deref(), title.as_deref(), pid, include_offscreen);
            let apps = if include_offscreen && title.is_none() {
                window_manager::windowless_apps(app.as_deref(), pid)
            } else {
                Vec::new()
            };
            Ok(text_tool_result(output_formatter::format_windows(&res, &apps), false))
        }
        "win_show" => {
            let sel = parse_selector(args);
            let res = engine::show(
                &sel,
                arg_bool(args, "restoreFocus").unwrap_or(true),
                arg_bool(args, "allowSensitive").unwrap_or(false),
            )?;
            Ok(text_tool_result(output_formatter::format_action(&res), false))
        }
        "win_restore_focus" => {
            let pid = args.get("pid").and_then(Value::as_u64)
                .and_then(|pid| u32::try_from(pid).ok())
                .filter(|&pid| pid > 0)
                .ok_or_else(|| CtlError::new("invalid_argument", "win_restore_focus 需要正整数 pid。"))?;
            Ok(text_tool_result(engine::restore_focus(pid)?, false))
        }
        "win_snapshot" => {
            let sel = parse_selector(args);
            let max_nodes = arg_u64(args, "maxNodes").unwrap_or(250) as usize;
            let max_depth = arg_u64(args, "maxDepth").unwrap_or(16) as usize;
            let include_text = !arg_bool(args, "interactiveOnly").unwrap_or(false);
            let allow_sensitive = arg_bool(args, "allowSensitive").unwrap_or(false);
            let (res, previous) = engine::snapshot_with_previous(
                &sel, max_nodes, max_depth, include_text, allow_sensitive,
            )?;
            let options = SnapshotFormatOptions {
                with_bounds: arg_bool(args, "withBounds").unwrap_or(false),
                query: arg_str(args, "query"),
                previous: previous.filter(|_| arg_bool(args, "diff").unwrap_or(false)),
            };
            Ok(text_tool_result(output_formatter::format_snapshot(&res, &options), false))
        }
        "win_screenshot" => {
            let sel = parse_selector(args);
            let annotate = arg_bool(args, "annotate").unwrap_or(false);
            let grid = arg_bool(args, "grid").unwrap_or(false);
            let allow_sensitive = arg_bool(args, "allowSensitive").unwrap_or(false);
            let out_path = arg_str(args, "outPath").unwrap_or_else(|| {
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                std::env::temp_dir()
                    .join(format!("win-ctl-mcp-{ts}.png"))
                    .to_string_lossy()
                    .into_owned()
            });
            let shot = engine::screenshot(&sel, &out_path, false, annotate, grid, allow_sensitive)?;
            let png_bytes = std::fs::read(&shot.path).map_err(|e| {
                CtlError::new("capture_failed", format!("读取截图文件失败：{e}"))
            })?;
            let b64 = base64::engine::general_purpose::STANDARD.encode(png_bytes);
            Ok(json!({
                "content": [
                    { "type": "text", "text": output_formatter::format_screenshot(&shot) },
                    { "type": "image", "mimeType": "image/png", "data": b64 }
                ],
                "isError": false
            }))
        }
        "win_click" => {
            let sel = parse_selector(args);
            let opts = parse_action_options(args)?;
            let right_button = arg_bool(args, "rightButton").unwrap_or(false);
            let double_click = arg_bool(args, "doubleClick").unwrap_or(false);
            let res = if let Some(node_ref) = arg_str(args, "ref") {
                engine::click_ref(&sel, &node_ref, right_button, double_click, &opts)?
            } else if let (Some(rx), Some(ry)) = (arg_f64(args, "rx"), arg_f64(args, "ry")) {
                engine::click_coords(&sel, rx, ry, right_button, double_click, &opts)?
            } else {
                return Err(CtlError::new(
                    "invalid_argument",
                    "win_click 需要传入 ref（如 \"@e1\"）或坐标 (rx, ry)。",
                )
                .into());
            };
            Ok(text_tool_result(output_formatter::format_action(&res), false))
        }
        "win_fill" => {
            let sel = parse_selector(args);
            let opts = parse_action_options(args)?;
            let node_ref = arg_str(args, "ref").ok_or_else(|| {
                CtlError::new("invalid_argument", "win_fill 需要传入 ref 参数。")
            })?;
            let text = arg_str(args, "text").ok_or_else(|| {
                CtlError::new("invalid_argument", "win_fill 需要传入 text 参数。")
            })?;
            let res = engine::fill_ref(&sel, &node_ref, &text, &opts)?;
            Ok(text_tool_result(output_formatter::format_action(&res), false))
        }
        "win_key" => {
            let sel = parse_selector(args);
            let opts = parse_action_options(args)?;
            let combo = arg_str(args, "combo").ok_or_else(|| {
                CtlError::new("invalid_argument", "win_key 需要传入 combo 参数。")
            })?;
            let res = engine::key(&sel, &combo, &opts)?;
            Ok(text_tool_result(output_formatter::format_action(&res), false))
        }
        "win_type" => {
            let sel = parse_selector(args);
            let opts = parse_action_options(args)?;
            let text = arg_str(args, "text").ok_or_else(|| {
                CtlError::new("invalid_argument", "win_type 需要传入 text 参数。")
            })?;
            let res = engine::type_text(&sel, &text, &opts)?;
            Ok(text_tool_result(output_formatter::format_action(&res), false))
        }
        "win_scroll" => {
            let sel = parse_selector(args);
            let opts = parse_action_options(args)?;
            let rx = arg_f64(args, "rx").ok_or_else(|| {
                CtlError::new("invalid_argument", "win_scroll 需要传入 rx 参数。")
            })?;
            let ry = arg_f64(args, "ry").ok_or_else(|| {
                CtlError::new("invalid_argument", "win_scroll 需要传入 ry 参数。")
            })?;
            if args.contains_key("dx") || args.contains_key("dy") {
                return Err(CtlError::new("invalid_argument", "dx/dy 已移除，请使用 direction 和 amount。").into());
            }
            let amount = match args.get("amount") {
                Some(value) => Some(value.as_i64().ok_or_else(|| {
                    CtlError::new("invalid_argument", "amount 必须是正整数。")
                })?.to_string()),
                None => None,
            };
            let direction = arg_str(args, "direction");
            let input = ScrollInput::parse(direction.as_deref(), amount.as_deref())?;
            let res = engine::scroll(&sel, rx, ry, &input, &opts)?;
            Ok(text_tool_result(output_formatter::format_action(&res), false))
        }
        _ => Err(DispatchError::UnknownTool(name.to_string())),
    }
}

fn text_tool_result(text: String, is_error: bool) -> Value {
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": is_error
    })
}

fn parse_selector(args: &Map<String, Value>) -> WindowSelector {
    WindowSelector {
        window_id: arg_u64(args, "windowId"),
        app: arg_str(args, "app"),
        title: arg_str(args, "title"),
        pid: arg_u64(args, "pid").and_then(|v| u32::try_from(v).ok()),
    }
}

fn parse_action_options(args: &Map<String, Value>) -> Result<ActionOptions, CtlError> {
    if args.contains_key("mode")
        || args.contains_key("background")
        || args.contains_key("activate")
    {
        return Err(CtlError::new(
            "invalid_argument",
            "已移除 mode 参数，控制器自动路由并由宿主控制焦点策略。",
        ));
    }
    let mut opts = ActionOptions::default();
    if let Some(rf) = arg_bool(args, "restoreFocus") {
        opts.restore_focus = rf;
    }
    if let Some(allow) = arg_bool(args, "allowSensitive") {
        opts.allow_sensitive = allow;
    }
    Ok(opts)
}

fn arg_str(args: &Map<String, Value>, key: &str) -> Option<String> {
    args.get(key).and_then(Value::as_str).map(ToString::to_string)
}

fn arg_bool(args: &Map<String, Value>, key: &str) -> Option<bool> {
    args.get(key).and_then(Value::as_bool)
}

fn arg_u64(args: &Map<String, Value>, key: &str) -> Option<u64> {
    args.get(key).and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_i64().filter(|&n| n >= 0).map(|n| n as u64))
            .or_else(|| v.as_f64().filter(|&n| n >= 0.0).map(|n| n as u64))
    })
}

fn arg_f64(args: &Map<String, Value>, key: &str) -> Option<f64> {
    args.get(key).and_then(Value::as_f64)
}

fn encode_json(val: Value) -> String {
    serde_json::to_string(&sort_json_value(val)).unwrap_or_else(|_| "{}".to_string())
}

fn target_props() -> Map<String, Value> {
    let mut m = Map::new();
    m.insert(
        "windowId".to_string(),
        json!({ "type": "integer", "description": "Target window HWND ID (preferred when known)." }),
    );
    m.insert(
        "app".to_string(),
        json!({ "type": "string", "description": "Target application/process name substring (e.g. 'tuka', 'msedge', 'notepad')." }),
    );
    m.insert(
        "title".to_string(),
        json!({ "type": "string", "description": "Optional window title substring filter." }),
    );
    m.insert(
        "pid".to_string(),
        json!({ "type": "integer", "description": "Optional owning process PID." }),
    );
    m.insert(
        "allowSensitive".to_string(),
        json!({ "type": "boolean", "description": "Allow operating blocked system/password apps (default false)." }),
    );
    m
}

fn merge_props(extra: Value) -> Value {
    let mut props = target_props();
    if let Value::Object(map) = extra {
        for (k, v) in map {
            props.insert(k, v);
        }
    }
    Value::Object(props)
}

pub fn tool_definitions() -> Vec<Value> {
    let restore_schema = json!({
        "type": "boolean",
        "description": "Restore previous foreground window after temporary activation (default true; only relevant for modifier key combos)."
    });

    vec![
        json!({
            "name": "win_doctor",
            "description": "Check Windows UI Automation availability, screen lock, and elevation state.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "win_list_windows",
            "description": "List Windows desktop application windows with visibility, IDs, PIDs, titles, and bounds. Includes tray-hidden apps without normal windows unless filtering by title or onScreenOnly.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "app": { "type": "string", "description": "Filter by app/executable name substring." },
                    "title": { "type": "string", "description": "Filter by window title substring." },
                    "pid": { "type": "integer", "description": "Filter by owning process PID." },
                    "onScreenOnly": { "type": "boolean", "description": "Include only on-screen windows (default false)." }
                }
            }
        }),
        json!({
            "name": "win_show",
            "description": "Reveal a hidden, tray, minimized, or offscreen window. For another virtual desktop, set restoreFocus=false and retain previousPid for win_restore_focus.",
            "inputSchema": {
                "type": "object",
                "properties": merge_props(json!({
                    "restoreFocus": { "type": "boolean", "description": "Return focus to the previous foreground window when possible (default true)." }
                }))
            }
        }),
        json!({
            "name": "win_restore_focus",
            "description": "Return focus to the previous foreground window using previousPid from win_show or an activated action.",
            "inputSchema": {
                "type": "object",
                "properties": { "pid": { "type": "integer", "minimum": 1, "maximum": u32::MAX } },
                "required": ["pid"]
            }
        }),
        json!({
            "name": "win_snapshot",
            "description": "Capture a compact Windows UI Automation tree with @eN refs, optional filters, and cached diffs.",
            "inputSchema": {
                "type": "object",
                "properties": merge_props(json!({
                    "maxNodes": { "type": "integer", "description": "Maximum emitted nodes (default 250)." },
                    "maxDepth": { "type": "integer", "description": "Maximum UI Automation traversal depth (default 16)." },
                    "interactiveOnly": { "type": "boolean", "description": "Omit static text nodes (default false)." },
                    "withBounds": { "type": "boolean", "description": "Include window-relative logical bounds per node (default false)." },
                    "query": { "type": "string", "description": "Case-insensitive substring filter on ref, role, title, description, or value." },
                    "diff": { "type": "boolean", "description": "Compare with the previous cached snapshot for this window (default false)." }
                }))
            }
        }),
        json!({
            "name": "win_screenshot",
            "description": "Capture a background window screenshot with compact metadata and an inline 1x PNG.",
            "inputSchema": {
                "type": "object",
                "properties": merge_props(json!({
                    "annotate": { "type": "boolean", "description": "Overlay @eN Set-of-Mark bounding boxes." },
                    "grid": { "type": "boolean", "description": "Overlay 100px logical coordinate ruler grid." },
                    "outPath": { "type": "string", "description": "Optional file path to save the PNG." }
                }))
            }
        }),
        json!({
            "name": "win_click",
            "description": "Click by @eN ref from win_snapshot or by relative logical coordinates (rx, ry). Plain clicks try L1 UIA press by ref or L1.5 UIA hit-testing by coordinates, then fall back to L2 background PostMessageW. Right and double clicks go straight to L2.",
            "inputSchema": {
                "type": "object",
                "properties": merge_props(json!({
                    "ref": { "type": "string", "description": "Element reference like '@e1' from win_snapshot (preferred)." },
                    "rx": { "type": "number", "description": "Relative X coordinate in logical pixels from window top-left." },
                    "ry": { "type": "number", "description": "Relative Y coordinate in logical pixels from window top-left." },
                    "restoreFocus": restore_schema,
                    "doubleClick": { "type": "boolean" },
                    "rightButton": { "type": "boolean" }
                }))
            }
        }),
        json!({
            "name": "win_fill",
            "description": "Fill text into a control in the background by @eN ref (L1 UIA ValuePattern, falling back to L2 background click+WM_CHAR).",
            "inputSchema": {
                "type": "object",
                "required": ["ref", "text"],
                "properties": merge_props(json!({
                    "ref": { "type": "string" },
                    "text": { "type": "string" },
                    "restoreFocus": restore_schema
                }))
            }
        }),
        json!({
            "name": "win_key",
            "description": "Send a key or shortcut combo (e.g. 'enter', 'esc', 'ctrl+b') to a target window. Plain keys run in background (L2 PostMessageW); modifier combos activate briefly when permitted by host policy.",
            "inputSchema": {
                "type": "object",
                "required": ["combo"],
                "properties": merge_props(json!({
                    "combo": { "type": "string" },
                    "restoreFocus": restore_schema
                }))
            }
        }),
        json!({
            "name": "win_type",
            "description": "Type Unicode text into a target window in the background (L2 WM_CHAR).",
            "inputSchema": {
                "type": "object",
                "required": ["text"],
                "properties": merge_props(json!({
                    "text": { "type": "string" },
                    "restoreFocus": restore_schema
                }))
            }
        }),
        json!({
            "name": "win_scroll",
            "description": "Scroll smoothly at relative window coordinates (rx, ry) in the background (L2 WM_MOUSEWHEEL); use direction up/down/left/right and positive amount (default 120 wheel units).",
            "inputSchema": {
                "type": "object",
                "required": ["rx", "ry", "direction"],
                "additionalProperties": false,
                "properties": merge_props(json!({
                    "rx": { "type": "number" },
                    "ry": { "type": "number" },
                    "direction": { "type": "string", "enum": ["up", "down", "left", "right"], "description": "Which content to reveal; the controller maps platform-specific signs." },
                    "amount": { "type": "integer", "minimum": 1, "maximum": 32767, "default": 120, "description": "Positive wheel units (120 is one notch), not pixels; actual distance depends on the app and system settings." },
                    "restoreFocus": restore_schema
                }))
            }
        }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win_click_schema_omits_mode_and_dispatch_rejects_mode() {
        for tool in tool_definitions() {
            assert!(tool["inputSchema"]["properties"]["mode"].is_null());
        }
        let click = tool_definitions()
            .into_iter()
            .find(|tool| tool["name"] == "win_click")
            .unwrap();
        let description = click["description"].as_str().unwrap();
        for text in [
            "L1 UIA press by ref",
            "L1.5 UIA hit-testing by coordinates",
            "L2 background PostMessageW",
        ] {
            assert!(
                description.contains(text),
                "missing {text:?} in {description:?}"
            );
        }
        let schema = &click["inputSchema"];
        let props = &schema["properties"];
        assert_eq!(schema["type"], "object");
        assert_eq!(props["ref"]["type"], "string");
        assert_eq!(props["rx"]["type"], "number");
        assert_eq!(props["ry"]["type"], "number");
        assert_eq!(props["rightButton"]["type"], "boolean");
        assert_eq!(props["doubleClick"]["type"], "boolean");
        assert_eq!(props["restoreFocus"]["type"], "boolean");
        assert!(schema["required"].is_null());

        let req = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "win_click", "arguments": { "windowId": 1, "ref": "@e1", "mode": "background" } }
        });
        let reply: Value = serde_json::from_str(&handle_line(&req.to_string()).unwrap()).unwrap();
        assert_eq!(reply["result"]["isError"], true);
        assert!(
            reply["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("[invalid_argument]")
        );
    }
}
