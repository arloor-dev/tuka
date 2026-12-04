mod accessibility;
mod engine;
mod event_injector;
mod mcp_server;
mod models;
mod overlay;
mod safety;
mod screen_capture;
mod window_manager;

use crate::models::{
    ActionOptions, CtlError, CtlResult, RequestedMode, ScrollInput, WindowSelector, to_json_string,
};
use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

const VALUE_FLAGS: &[&str] = &[
    "--window",
    "-w",
    "--app",
    "-a",
    "--title",
    "-t",
    "--pid",
    "--out",
    "-o",
    "--mode",
    "--wait",
    "--wait-ms",
    "--screenshot",
    "--max-nodes",
    "--max-depth",
    "--direction",
    "--amount",
    "--idle-timeout",
];

struct ParsedArgs {
    values: HashMap<String, String>,
    bools: HashSet<String>,
    positionals: Vec<String>,
}

impl ParsedArgs {
    fn parse(args: &[String]) -> Self {
        let mut values = HashMap::new();
        let mut bools = HashSet::new();
        let mut positionals = Vec::new();
        let mut after_sep = false;
        let mut i = 0usize;

        while i < args.len() {
            let tok = &args[i];
            if after_sep {
                positionals.push(tok.clone());
                i += 1;
                continue;
            }
            if tok == "--" {
                after_sep = true;
                i += 1;
                continue;
            }
            // Treat negative numbers (e.g., -400) as positionals, not flags
            if tok.starts_with('-') && tok.parse::<f64>().is_ok() {
                positionals.push(tok.clone());
                i += 1;
                continue;
            }
            if tok.starts_with('-') {
                if let Some((k, v)) = tok.split_once('=') {
                    values.insert(k.to_string(), v.to_string());
                    i += 1;
                    continue;
                }
                if VALUE_FLAGS.contains(&tok.as_str()) {
                    if i + 1 < args.len() {
                        values.insert(tok.clone(), args[i + 1].clone());
                        i += 2;
                        continue;
                    }
                }
                bools.insert(tok.clone());
                i += 1;
                continue;
            }
            positionals.push(tok.clone());
            i += 1;
        }

        Self {
            values,
            bools,
            positionals,
        }
    }

    fn str_flag(&self, keys: &[&str]) -> Option<String> {
        for &k in keys {
            if let Some(v) = self.values.get(k) {
                return Some(v.clone());
            }
        }
        None
    }

    fn has_flag(&self, keys: &[&str]) -> bool {
        keys.iter().any(|&k| self.bools.contains(k))
    }

    fn selector(&self) -> CtlResult<WindowSelector> {
        let window_id = match self.str_flag(&["--window", "-w"]) {
            Some(s) => Some(s.parse::<u64>().map_err(|_| {
                CtlError::new("invalid_argument", format!("无效的 --window 参数：{s}"))
            })?),
            None => None,
        };
        let pid = match self.str_flag(&["--pid"]) {
            Some(s) => Some(s.parse::<u32>().map_err(|_| {
                CtlError::new("invalid_argument", format!("无效的 --pid 参数：{s}"))
            })?),
            None => None,
        };
        Ok(WindowSelector {
            window_id,
            app: self.str_flag(&["--app", "-a"]),
            title: self.str_flag(&["--title", "-t"]),
            pid,
        })
    }

    fn action_options(&self) -> CtlResult<ActionOptions> {
        let mut opts = ActionOptions::default();
        if let Some(m) = self.str_flag(&["--mode"]) {
            opts.mode = RequestedMode::parse(&m);
        } else if self.has_flag(&["--background"]) {
            opts.mode = RequestedMode::Background;
        } else if self.has_flag(&["--activate"]) {
            opts.mode = RequestedMode::Activate;
        }
        if self.has_flag(&["--no-restore-focus"]) {
            opts.restore_focus = false;
        }
        if let Some(w) = self.str_flag(&["--wait-ms", "--wait"]) {
            opts.wait_ms = w.parse::<u64>().map_err(|_| {
                CtlError::new("invalid_argument", format!("无效的 --wait-ms 参数：{w}"))
            })?;
        }
        opts.screenshot_out = self.str_flag(&["--screenshot"]);
        opts.annotate_screenshot = self.has_flag(&["--annotate"]);
        opts.grid_screenshot = self.has_flag(&["--grid"]);
        opts.allow_sensitive = self.has_flag(&["--allow-sensitive"]);
        Ok(opts)
    }
}

fn print_usage() {
    println!(
        r#"win-ctl — Background-first Windows native desktop computer-use controller (CLI + MCP Server)

USAGE:
  win-ctl <subcommand> [options]

SUBCOMMANDS:
  doctor                                   Check UI Automation & environment readiness
  windows | list-windows [filters]         Discover desktop windows (--app, --title, --pid, --on-screen)
  snapshot <target> [options]              Capture UI Automation semantic tree (@e1, @e2...)
  screenshot | capture <target> [outPath]  Capture background window PNG (--out/-o, --retina, --annotate, --grid)
  click <target> <@eN | rx ry> [options]   Click semantic ref or relative logical coords (--right, --double)
  fill <target> <@eN> <text> [options]     Fill text into semantic ref
  key <target> <combo> [options]           Send key/shortcut (e.g. ctrl+b, enter, esc)
  type <target> <text> [options]           Type Unicode text
  scroll <target> <rx> <ry> [options]      Scroll at relative coords (--direction up|down|left|right, --amount default 120)
  mcp                                      Run stdio JSON-RPC 2.0 MCP Server
  overlay [--idle-timeout <sec>]           Run click-through floating virtual cursor overlay
  help                                     Show this help message

TARGET FLAGS:
  --window, -w <HWND>   Target window ID (preferred)
  --app, -a <name>      Target process/app name substring
  --title, -t <text>    Target window title substring
  --pid <PID>           Target owning process PID

ACTION FLAGS:
  --mode <auto|background|activate>   Execution tier (default: auto)
  --background / --activate           Shorthand mode flags
  --no-restore-focus                  Do not restore previous foreground window after L3 activation
  --wait-ms <ms>                      Delay after action (default: 150)
  --screenshot <path>                 Capture post-action 1x PNG
  --annotate / --grid                 Overlay @eN boxes or 100px coordinate grid
  --allow-sensitive                   Allow operating blocked system/password apps
  --pretty                            Pretty-print JSON output"#
    );
}

fn emit_json<T: serde::Serialize>(val: &T, pretty: bool) -> i32 {
    match to_json_string(val, pretty) {
        Ok(s) => {
            println!("{s}");
            0
        }
        Err(err) => emit_error(&err, pretty),
    }
}

fn emit_error(err: &CtlError, pretty: bool) -> i32 {
    let resp = err.to_response();
    if let Ok(s) = to_json_string(&resp, pretty) {
        println!("{s}");
    } else {
        println!(
            "{{\"code\":\"encode_error\",\"error\":\"JSON encode failed\",\"ok\":false}}"
        );
    }
    1
}

fn run_cli(args: &[String]) -> i32 {
    if args.is_empty() {
        print_usage();
        return 0;
    }
    let subcmd = args[0].as_str();
    if matches!(subcmd, "help" | "-h" | "--help") {
        print_usage();
        return 0;
    }
    if subcmd == "mcp" {
        mcp_server::run_stdio_loop();
        return 0;
    }
    if subcmd == "overlay" {
        let parsed = ParsedArgs::parse(&args[1..]);
        let timeout = parsed
            .str_flag(&["--idle-timeout"])
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(180);
        return overlay::run_overlay(timeout);
    }

    let parsed = ParsedArgs::parse(&args[1..]);
    let pretty = parsed.has_flag(&["--pretty"]);

    match dispatch_cli(subcmd, &parsed, pretty) {
        Ok(code) => code,
        Err(err) => emit_error(&err, pretty),
    }
}

fn dispatch_cli(subcmd: &str, parsed: &ParsedArgs, pretty: bool) -> CtlResult<i32> {
    match subcmd {
        "doctor" => {
            let res = engine::doctor();
            let ok = res.ok;
            let _ = emit_json(&res, pretty);
            Ok(if ok { 0 } else { 2 })
        }
        "windows" | "list-windows" => {
            let app = parsed.str_flag(&["--app", "-a"]);
            let title = parsed.str_flag(&["--title", "-t"]);
            let pid = match parsed.str_flag(&["--pid"]) {
                Some(s) => Some(s.parse::<u32>().map_err(|_| {
                    CtlError::new("invalid_argument", format!("无效的 --pid 参数：{s}"))
                })?),
                None => None,
            };
            let include_offscreen = !parsed.has_flag(&["--on-screen"]);
            let res =
                engine::list_windows(app.as_deref(), title.as_deref(), pid, include_offscreen);
            Ok(emit_json(&res, pretty))
        }
        "snapshot" => {
            let sel = parsed.selector()?;
            let max_nodes = parsed
                .str_flag(&["--max-nodes"])
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(250);
            let max_depth = parsed
                .str_flag(&["--max-depth"])
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(16);
            let include_text = !parsed.has_flag(&["--no-text"]);
            let allow_sensitive = parsed.has_flag(&["--allow-sensitive"]);
            let res =
                engine::snapshot(&sel, max_nodes, max_depth, include_text, allow_sensitive)?;
            Ok(emit_json(&res, pretty))
        }
        "screenshot" | "capture" => {
            let sel = parsed.selector()?;
            let out_path = parsed
                .str_flag(&["--out", "-o"])
                .or_else(|| parsed.positionals.first().cloned())
                .unwrap_or_else(|| {
                    let secs = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    std::env::temp_dir()
                        .join(format!("win-ctl-{secs}.png"))
                        .to_string_lossy()
                        .into_owned()
                });
            let retina = parsed.has_flag(&["--retina"]);
            let annotate = parsed.has_flag(&["--annotate"]);
            let grid = parsed.has_flag(&["--grid"]);
            let allow_sensitive = parsed.has_flag(&["--allow-sensitive"]);
            let res =
                engine::screenshot(&sel, &out_path, retina, annotate, grid, allow_sensitive)?;
            Ok(emit_json(&res, pretty))
        }
        "click" => {
            let sel = parsed.selector()?;
            let opts = parsed.action_options()?;
            let right_button = parsed.has_flag(&["--right"]);
            let double_click = parsed.has_flag(&["--double"]);
            if parsed.positionals.len() == 1 && parsed.positionals[0].starts_with('@') {
                let res = engine::click_ref(
                    &sel,
                    &parsed.positionals[0],
                    right_button,
                    double_click,
                    &opts,
                )?;
                Ok(emit_json(&res, pretty))
            } else if parsed.positionals.len() >= 2 {
                let rx = parsed.positionals[0].parse::<f64>().map_err(|_| {
                    CtlError::new(
                        "invalid_argument",
                        format!("无效的 X 坐标：{}", parsed.positionals[0]),
                    )
                })?;
                let ry = parsed.positionals[1].parse::<f64>().map_err(|_| {
                    CtlError::new(
                        "invalid_argument",
                        format!("无效的 Y 坐标：{}", parsed.positionals[1]),
                    )
                })?;
                let res = engine::click_coords(&sel, rx, ry, right_button, double_click, &opts)?;
                Ok(emit_json(&res, pretty))
            } else {
                Err(CtlError::new(
                    "invalid_argument",
                    "click 需要传入 <@eN> 或 <rx> <ry>。",
                ))
            }
        }
        "fill" => {
            let sel = parsed.selector()?;
            let opts = parsed.action_options()?;
            if parsed.positionals.len() < 2 {
                return Err(CtlError::new(
                    "invalid_argument",
                    "fill 需要传入 <@eN> <text>。",
                ));
            }
            let res =
                engine::fill_ref(&sel, &parsed.positionals[0], &parsed.positionals[1], &opts)?;
            Ok(emit_json(&res, pretty))
        }
        "key" => {
            let sel = parsed.selector()?;
            let opts = parsed.action_options()?;
            let combo = parsed.positionals.first().ok_or_else(|| {
                CtlError::new("invalid_argument", "key 需要传入 <combo>（如 ctrl+b）。")
            })?;
            let res = engine::key(&sel, combo, &opts)?;
            Ok(emit_json(&res, pretty))
        }
        "type" => {
            let sel = parsed.selector()?;
            let opts = parsed.action_options()?;
            let text = parsed
                .positionals
                .first()
                .ok_or_else(|| CtlError::new("invalid_argument", "type 需要传入 <text>。"))?;
            let res = engine::type_text(&sel, text, &opts)?;
            Ok(emit_json(&res, pretty))
        }
        "scroll" => {
            let sel = parsed.selector()?;
            let opts = parsed.action_options()?;
            if parsed.positionals.len() < 2 {
                return Err(CtlError::new(
                    "invalid_argument",
                    "scroll 需要传入 <rx> <ry>。",
                ));
            }
            let rx = parsed.positionals[0].parse::<f64>().map_err(|_| {
                CtlError::new(
                    "invalid_argument",
                    format!("无效的 X 坐标：{}", parsed.positionals[0]),
                )
            })?;
            let ry = parsed.positionals[1].parse::<f64>().map_err(|_| {
                CtlError::new(
                    "invalid_argument",
                    format!("无效的 Y 坐标：{}", parsed.positionals[1]),
                )
            })?;
            if ["--dx", "--dy"].iter().any(|key| parsed.values.contains_key(*key) || parsed.bools.contains(*key)) {
                return Err(CtlError::new("invalid_argument", "--dx/--dy 已移除，请使用 --direction 和 --amount。"));
            }
            if parsed.has_flag(&["--direction", "--amount"]) {
                return Err(CtlError::new("invalid_argument", "--direction 或 --amount 缺少参数值。"));
            }
            let input = ScrollInput::parse(
                parsed.str_flag(&["--direction"]).as_deref(),
                parsed.str_flag(&["--amount"]).as_deref(),
            )?;
            let res = engine::scroll(&sel, rx, ry, &input, &opts)?;
            Ok(emit_json(&res, pretty))
        }
        other => Err(CtlError::new(
            "unknown_command",
            format!("未知子命令：{other}（运行 `win-ctl help` 查看用法）"),
        )),
    }
}

fn main() {
    window_manager::init_dpi_awareness();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = run_cli(&args);
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{AxNode, RectDTO, SnapshotResult, WindowInfo};

    fn sample_window(app_name: &str, bundle_id: &str) -> WindowInfo {
        WindowInfo {
            window_id: 987654,
            pid: 1234,
            app_name: app_name.to_string(),
            bundle_id: bundle_id.to_string(),
            title: app_name.to_string(),
            bounds: RectDTO::new(100.0, 100.0, 800.0, 600.0),
            is_on_screen: true,
            is_frontmost: false,
        }
    }

    #[test]
    fn safety_blocks_sensitive_apps_by_default() {
        let win_settings = sample_window("Settings", "SystemSettings.exe");
        let win_sec = sample_window("Windows Security", "SecHealthUI.exe");
        let onepass = sample_window("1Password", "1Password.exe");
        let cn_settings = sample_window("系统设置", "");
        let calc = sample_window("Calculator", "CalculatorApp.exe");
        let tuka = sample_window("Tuka", "tuka.exe");

        assert!(safety::is_sensitive(&win_settings));
        assert!(safety::is_sensitive(&win_sec));
        assert!(safety::is_sensitive(&onepass));
        assert!(safety::is_sensitive(&cn_settings));
        assert!(!safety::is_sensitive(&calc));
        assert!(!safety::is_sensitive(&tuka));

        assert!(safety::check_allowed(&win_settings, false).is_err());
        assert!(safety::check_allowed(&win_settings, true).is_ok());
    }

    #[test]
    fn keystroke_parsing_handles_combos_and_errors() {
        let k1 = event_injector::parse_keystroke("ctrl+b").unwrap();
        assert_eq!(k1.vk, b'B' as u16);
        assert!(k1.ctrl && !k1.shift && !k1.alt && !k1.win);

        let k2 = event_injector::parse_keystroke("Ctrl+Shift+I").unwrap();
        assert_eq!(k2.vk, b'I' as u16);
        assert!(k2.ctrl && k2.shift);

        let k3 = event_injector::parse_keystroke("esc").unwrap();
        assert_eq!(k3.vk, 0x1B);
        assert!(!k3.has_modifiers());

        let k4 = event_injector::parse_keystroke("enter").unwrap();
        assert_eq!(k4.vk, 0x0D);

        assert!(event_injector::parse_keystroke("").is_err());
        assert!(event_injector::parse_keystroke("ctrl+").is_err());
        assert!(event_injector::parse_keystroke("ctrl+nonexistent_key").is_err());
    }

    #[test]
    fn snapshot_session_cache_round_trips_cleanly() {
        let snap = SnapshotResult {
            window: sample_window("Calculator", "CalculatorApp.exe"),
            node_count: 1,
            truncated: false,
            nodes: vec![AxNode {
                node_ref: "@e1".to_string(),
                role: "Button".to_string(),
                subrole: Some("button".to_string()),
                title: Some("7".to_string()),
                description: None,
                value: None,
                enabled: true,
                focused: false,
                actions: vec!["Invoke".to_string()],
                frame: RectDTO::new(12.0, 180.0, 50.0, 50.0),
                ax_path: vec![0, 2, 1],
            }],
            note: None,
        };
        accessibility::save_snapshot(&snap).expect("save snapshot");
        let loaded = accessibility::load_snapshot(987654).expect("load snapshot");
        assert_eq!(loaded, snap);
        let _ = std::fs::remove_file(accessibility::cache_path(987654));
    }

    #[test]
    fn mcp_protocol_handshake_and_tools() {
        // Notification returns None
        assert!(
            mcp_server::handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
                .is_none()
        );

        // Malformed JSON -> -32700
        let err_reply = mcp_server::handle_line("not-json").unwrap();
        let err_val: serde_json::Value = serde_json::from_str(&err_reply).unwrap();
        assert_eq!(err_val["error"]["code"], -32700);

        // initialize -> protocolVersion 2024-11-05 + background-first instructions
        let init_reply =
            mcp_server::handle_line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
                .unwrap();
        let init_val: serde_json::Value = serde_json::from_str(&init_reply).unwrap();
        assert_eq!(init_val["result"]["protocolVersion"], "2024-11-05");
        let instructions = init_val["result"]["instructions"].as_str().unwrap_or("");
        assert!(instructions.contains("win_snapshot"));
        assert!(instructions.contains("activate"));

        // tools/list -> 9 tools
        let list_reply =
            mcp_server::handle_line(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#).unwrap();
        let list_val: serde_json::Value = serde_json::from_str(&list_reply).unwrap();
        assert_eq!(list_val["result"]["tools"].as_array().unwrap().len(), 9);

        // tools/call win_doctor -> isError == false
        let doc_reply = mcp_server::handle_line(
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"win_doctor","arguments":{}}}"#,
        )
        .unwrap();
        let doc_val: serde_json::Value = serde_json::from_str(&doc_reply).unwrap();
        assert_eq!(doc_val["result"]["isError"], false);
    }

    #[test]
    fn cli_parser_handles_negative_numbers_as_values_not_flags() {
        let raw: Vec<String> = vec![
            "--window", "123", "500", "300", "--amount", "-400", "--pretty",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let parsed = ParsedArgs::parse(&raw);
        assert_eq!(parsed.str_flag(&["--window"]).as_deref(), Some("123"));
        assert_eq!(parsed.str_flag(&["--amount"]).as_deref(), Some("-400"));
        assert_eq!(parsed.positionals, vec!["500", "300"]);
        assert!(parsed.has_flag(&["--pretty"]));
    }

    #[test]
    fn scroll_requires_semantic_input_and_rejects_removed_flags() {
        for (direction, dx, dy) in [("up", 0, 125), ("down", 0, -125), ("left", -125, 0), ("right", 125, 0)] {
            let input = ScrollInput::parse(Some(direction), Some("125")).unwrap();
            assert_eq!((input.dx, input.dy), (dx, dy));
        }
        assert_eq!(ScrollInput::parse(Some("down"), None).unwrap().amount, 120);
        for (direction, amount) in [(None, None), (Some("diagonal"), None), (Some("down"), Some("0")), (Some("down"), Some("-1")), (Some("down"), Some("1.5")), (Some("down"), Some("32768"))] {
            assert!(ScrollInput::parse(direction, amount).is_err());
        }
        for flags in [
            vec!["--dx", "0"], vec!["--dy=-120"],
            vec!["--direction", "down", "--dx=0"],
            vec!["--direction", "down", "--dy", "0"],
            vec!["--direction"], vec!["--direction", "down", "--amount"], vec![],
        ] {
            let mut args = vec!["--window", "0", "1", "1"];
            args.extend(flags);
            let args = args.into_iter().map(String::from).collect::<Vec<_>>();
            let error = dispatch_cli("scroll", &ParsedArgs::parse(&args), false).unwrap_err();
            assert_eq!(error.code, "invalid_argument");
        }
        let listing: serde_json::Value = serde_json::from_str(&mcp_server::handle_line(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#
        ).unwrap()).unwrap();
        let schema = &listing["result"]["tools"].as_array().unwrap().iter()
            .find(|tool| tool["name"] == "win_scroll").unwrap()["inputSchema"];
        assert_eq!(schema["required"], serde_json::json!(["rx", "ry", "direction"]));
        assert!(schema["properties"].get("dx").is_none());
        assert!(schema["properties"].get("dy").is_none());
        for fields in [
            serde_json::json!({"dy":120}), serde_json::json!({"dx":0}), serde_json::json!({"direction":"down","dy":0}),
            serde_json::json!({"direction":"down","dx":0}), serde_json::json!({"direction":"down","amount":false}),
            serde_json::json!({"direction":"down","amount":1.5}), serde_json::json!({"direction":"down","amount":null}),
            serde_json::json!({"direction":"down","amount":32768}), serde_json::json!({"amount":120}), serde_json::json!({}),
        ] {
            let mut args = fields.as_object().unwrap().clone();
            args.insert("rx".into(), serde_json::json!(1));
            args.insert("ry".into(), serde_json::json!(1));
            args.insert("windowId".into(), serde_json::json!(0));
            let request = serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"win_scroll","arguments":args}});
            let response: serde_json::Value = serde_json::from_str(&mcp_server::handle_line(&request.to_string()).unwrap()).unwrap();
            assert_eq!(response["result"]["isError"], true);
            assert!(response["result"]["content"][0]["text"].as_str().unwrap().contains("invalid_argument"));
        }
    }

    #[test]
    fn split_scroll_deltas_preserves_exact_total_for_small_and_large_deltas() {
        assert!(event_injector::split_scroll_deltas(0, 6).is_empty());

        let small_neg = event_injector::split_scroll_deltas(-3, 6);
        assert_eq!(small_neg, vec![-1, -1, -1]);
        assert_eq!(small_neg.iter().sum::<i32>(), -3);

        let large_neg = event_injector::split_scroll_deltas(-400, 6);
        assert_eq!(large_neg.len(), 6);
        assert_eq!(large_neg.iter().sum::<i32>(), -400);

        let pos = event_injector::split_scroll_deltas(125, 6);
        assert_eq!(pos.len(), 6);
        assert_eq!(pos.iter().sum::<i32>(), 125);
    }
}
