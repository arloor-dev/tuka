mod accessibility;
mod engine;
mod event_injector;
mod mcp_server;
mod models;
mod output_formatter;
mod overlay;
mod safety;
mod screen_capture;
mod show;
mod tray;
mod window_manager;

use crate::models::{
    ActionOptions, CtlError, CtlResult, ScrollInput, SnapshotFormatOptions, WindowSelector,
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
    "--wait",
    "--wait-ms",
    "--screenshot",
    "--max-nodes",
    "--max-depth",
    "--query",
    "-q",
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
        if self.values.contains_key("--mode")
            || self.has_flag(&["--mode", "--background", "--activate"])
        {
            return Err(CtlError::new(
                "invalid_argument",
                "已移除 --mode/--background/--activate，控制器自动路由并由宿主通过 TUKA_COMPUTER_ALLOW_FOCUS 控制焦点策略。",
            ));
        }
        let mut opts = ActionOptions::default();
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
  show <target> [--no-restore-focus]       Reveal a hidden, minimized, or offscreen window
  restore-focus --pid <PID>                Return focus to the previous foreground window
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

SNAPSHOT FLAGS:
  --max-nodes <N>                     Maximum emitted nodes (default: 250)
  --max-depth <N>                     Maximum UI Automation traversal depth (default: 16)
  --interactive / --no-text           Omit static text
  --query, -q <text>                  Filter nodes by case-insensitive substring
  --bounds / --with-bounds            Include window-relative logical bounds per node
  --diff                              Compare with the previous cached snapshot for the window

ACTION FLAGS:
  --no-restore-focus                  Keep the target foreground after activation or show
  --wait-ms <ms>                      Delay after action (default: 150)
  --screenshot <path>                 Capture post-action 1x PNG
  --annotate / --grid                 Overlay @eN boxes or 100px coordinate grid
  --allow-sensitive                   Allow operating blocked system/password apps

ROUTING & HOST FOCUS POLICY
  Routing is automatic (no --mode flag). Plain clicks try L1 UIA press or L1.5 UIA hit-testing, then L2 background PostMessageW.
  Right/double clicks, scrolling, plain keys, and typing use L2 background messages.
  Modifier key combos use temporary activation when permitted by host env TUKA_COMPUTER_ALLOW_FOCUS (default true).

WINDOW VISIBILITY
  Snapshot and screenshot are read-only and can target hidden, minimized, offscreen, or other-desktop windows.
  Use show before input to hidden, tray, minimized, or same-desktop offscreen windows.
  For [other-desktop], use show --window <HWND> --no-restore-focus, save previousPid, then
  run restore-focus --pid <previousPid> when done.

OUTPUT
  Command results and errors use compact text. Legacy --pretty is accepted."#
    );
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
        return match overlay::run_overlay(timeout) {
            Ok(()) => 0,
            Err(err) => {
                eprintln!("{}", output_formatter::format_error(&err.to_response()));
                1
            }
        };
    }

    let parsed = ParsedArgs::parse(&args[1..]);

    match dispatch_cli(subcmd, &parsed) {
        Ok(code) => code,
        Err(err) => {
            println!("{}", output_formatter::format_error(&err.to_response()));
            1
        }
    }
}

fn dispatch_cli(subcmd: &str, parsed: &ParsedArgs) -> CtlResult<i32> {
    let output = match subcmd {
        "doctor" => {
            let res = engine::doctor();
            println!("{}", output_formatter::format_doctor(&res));
            return Ok(if res.ok { 0 } else { 2 });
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
            let apps = if include_offscreen && title.is_none() {
                window_manager::windowless_apps(app.as_deref(), pid)
            } else {
                Vec::new()
            };
            output_formatter::format_windows(&res, &apps)
        }
        "show" => {
            if parsed.has_flag(&["--window", "-w", "--pid", "--app", "-a", "--title", "-t"]) {
                return Err(CtlError::new("invalid_argument", "show 的目标参数缺少值。"));
            }
            let res = engine::show(
                &parsed.selector()?,
                !parsed.has_flag(&["--no-restore-focus"]),
                parsed.has_flag(&["--allow-sensitive"]),
            )?;
            output_formatter::format_action(&res)
        }
        "restore-focus" => {
            let pid = parsed.str_flag(&["--pid"])
                .and_then(|value| value.parse::<u32>().ok())
                .filter(|&pid| pid > 0)
                .ok_or_else(|| CtlError::new("invalid_argument", "restore-focus 需要正整数 --pid。"))?;
            engine::restore_focus(pid)?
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
            let include_text = !parsed.has_flag(&["--interactive", "--no-text"]);
            let allow_sensitive = parsed.has_flag(&["--allow-sensitive"]);
            let (res, previous) = engine::snapshot_with_previous(
                &sel, max_nodes, max_depth, include_text, allow_sensitive,
            )?;
            let options = SnapshotFormatOptions {
                with_bounds: parsed.has_flag(&["--bounds", "--with-bounds"]),
                query: parsed.str_flag(&["--query", "-q"]),
                previous: previous.filter(|_| parsed.has_flag(&["--diff"])),
            };
            output_formatter::format_snapshot(&res, &options)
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
            output_formatter::format_screenshot(&res)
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
                output_formatter::format_action(&res)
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
                output_formatter::format_action(&res)
            } else {
                return Err(CtlError::new(
                    "invalid_argument",
                    "click 需要传入 <@eN> 或 <rx> <ry>。",
                ));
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
            output_formatter::format_action(&res)
        }
        "key" => {
            let sel = parsed.selector()?;
            let opts = parsed.action_options()?;
            let combo = parsed.positionals.first().ok_or_else(|| {
                CtlError::new("invalid_argument", "key 需要传入 <combo>（如 ctrl+b）。")
            })?;
            let res = engine::key(&sel, combo, &opts)?;
            output_formatter::format_action(&res)
        }
        "type" => {
            let sel = parsed.selector()?;
            let opts = parsed.action_options()?;
            let text = parsed
                .positionals
                .first()
                .ok_or_else(|| CtlError::new("invalid_argument", "type 需要传入 <text>。"))?;
            let res = engine::type_text(&sel, text, &opts)?;
            output_formatter::format_action(&res)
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
            output_formatter::format_action(&res)
        }
        other => {
            return Err(CtlError::new(
                "unknown_command",
                format!("未知子命令：{other}（运行 `win-ctl help` 查看用法）"),
            ));
        }
    };
    println!("{output}");
    Ok(0)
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
            is_hidden: false,
            is_minimized: false,
            is_other_desktop: false,
        }
    }

    #[test]
    fn legacy_visibility_and_lock_fields_default_to_false() {
        let mut raw = serde_json::to_value(sample_window("Editor", "editor.exe")).unwrap();
        for field in ["isHidden", "isMinimized", "isOtherDesktop"] {
            raw.as_object_mut().unwrap().remove(field);
        }
        let win: WindowInfo = serde_json::from_value(raw).unwrap();
        assert!(!win.is_hidden && !win.is_minimized && !win.is_other_desktop);

        let doctor: crate::models::DoctorResult = serde_json::from_value(serde_json::json!({
            "ok": true, "accessibility": true, "screenRecording": true, "isElevated": false,
            "hints": [], "platform": "windows", "osVersion": "Windows"
        }))
        .unwrap();
        assert!(!doctor.screen_locked);
    }

    #[test]
    fn visibility_guard_prioritizes_hidden_minimized_and_other_desktop() {
        let mut win = sample_window("Editor", "editor.exe");
        assert!(engine::require_visible(&win).is_ok());
        win.is_on_screen = false;
        win.is_hidden = true;
        win.is_minimized = true;
        win.is_other_desktop = true;
        let error = engine::require_visible(&win).unwrap_err();
        assert_eq!(error.code, "window_hidden");
        assert!(error.message.contains("show --app \"Editor\""));
        win.is_hidden = false;
        let error = engine::require_visible(&win).unwrap_err();
        assert_eq!(error.code, "window_minimized");
        assert!(error.message.contains("show --window 987654"));
        win.is_minimized = false;
        let error = engine::require_visible(&win).unwrap_err();
        assert_eq!(error.code, "window_other_desktop");
        for hint in [
            "snapshot/screenshot",
            "show --window 987654 --no-restore-focus",
            "restore-focus --pid <previousPid>",
        ] {
            assert!(error.message.contains(hint));
        }
        win.is_other_desktop = false;
        assert_eq!(
            engine::require_visible(&win).unwrap_err().code,
            "window_offscreen"
        );
    }

    #[test]
    fn focus_return_requires_activation_and_target_still_foreground() {
        for activated in [false, true] {
            for previous in [None, Some(0), Some(12), Some(34)] {
                for current in [None, Some(0), Some(12), Some(34), Some(56)] {
                    let expected =
                        (activated && previous == Some(12) && current == Some(34)).then_some(12);
                    assert_eq!(
                        event_injector::focus_return_pid(activated, previous, 34, current),
                        expected
                    );
                }
            }
        }
    }

    #[test]
    fn cli_rejects_removed_mode_flags_and_parses_host_allow_focus() {
        let parse = |args: &[&str]| {
            ParsedArgs::parse(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
        };
        for flags in [
            &["--mode", "auto"][..],
            &["--mode=background"],
            &["--mode=activate"],
            &["--background"],
            &["--activate"],
        ] {
            assert_eq!(
                parse(flags).action_options().unwrap_err().code,
                "invalid_argument"
            );
        }
        assert!(crate::models::parse_allow_focus(None));
        assert!(crate::models::parse_allow_focus(Some("true")));
        assert!(!crate::models::parse_allow_focus(Some("false")));
        assert!(!crate::models::parse_allow_focus(Some("0")));
    }

    #[test]
    fn cli_show_and_restore_focus_validate_arguments() {
        let parse = |args: &[&str]| {
            ParsedArgs::parse(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
        };
        let show_args = parse(&[
            "--app",
            "Tray App",
            "--title=Main",
            "--no-restore-focus",
            "--allow-sensitive",
        ]);
        let sel = show_args.selector().unwrap();
        assert_eq!(sel.app.as_deref(), Some("Tray App"));
        assert_eq!(sel.title.as_deref(), Some("Main"));
        assert!(show_args.has_flag(&["--no-restore-focus"]));
        assert!(show_args.has_flag(&["--allow-sensitive"]));
        assert_eq!(
            dispatch_cli("show", &parse(&[])).unwrap_err().code,
            "missing_target"
        );
        assert_eq!(
            dispatch_cli("show", &parse(&["--window"]))
                .unwrap_err()
                .code,
            "invalid_argument"
        );
        assert_eq!(
            dispatch_cli("show", &parse(&["--pid", "-1"]))
                .unwrap_err()
                .code,
            "invalid_argument"
        );
        assert_eq!(
            dispatch_cli("show", &parse(&["--window=0"]))
                .unwrap_err()
                .code,
            "app_not_found"
        );
        for flags in [
            &[][..],
            &["--pid"],
            &["--pid=0"],
            &["--pid", "-1"],
            &["--pid", "true"],
            &["--pid=4294967296"],
        ] {
            assert_eq!(
                dispatch_cli("restore-focus", &parse(flags))
                    .unwrap_err()
                    .code,
                "invalid_argument"
            );
        }
        assert_eq!(
            dispatch_cli("restore-focus", &parse(&["--pid", "4294967295"]))
                .unwrap_err()
                .code,
            "app_not_found"
        );
    }

    #[test]
    fn mcp_show_and_restore_focus_validate_arguments() {
        let call = |name: &str, arguments: serde_json::Value| -> serde_json::Value {
            let request = serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": name, "arguments": arguments }
            });
            let line = mcp_server::handle_line(&request.to_string()).unwrap();
            serde_json::from_str::<serde_json::Value>(&line).unwrap()["result"].clone()
        };
        let result = call("win_show", serde_json::json!({}));
        assert_eq!(result["isError"], true);
        assert!(
            result["content"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with("error [missing_target]")
        );
        for json in [
            "{}",
            "{\"pid\":true}",
            "{\"pid\":false}",
            "{\"pid\":0}",
            "{\"pid\":-1}",
            "{\"pid\":1.5}",
            "{\"pid\":4294967296}",
            "{\"pid\":null}",
            "{\"pid\":\"42\"}",
        ] {
            let result = call("win_restore_focus", serde_json::from_str(json).unwrap());
            assert_eq!(result["isError"], true);
            assert!(
                result["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .starts_with("error [invalid_argument]"),
                "{json}"
            );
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
        let window_id = u64::MAX - u64::from(std::process::id());
        let mut snap = SnapshotResult {
            window: WindowInfo {
                window_id,
                ..sample_window("Calculator", "CalculatorApp.exe")
            },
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
                depth: 2,
            }],
            note: None,
        };
        accessibility::save_snapshot(&snap).expect("save snapshot");
        let loaded = accessibility::load_snapshot(window_id).expect("load snapshot");
        assert_eq!(loaded, snap);
        let path = accessibility::cache_path(window_id);
        let mut legacy = serde_json::to_value(&snap).unwrap();
        legacy["nodes"][0].as_object_mut().unwrap().remove("depth");
        std::fs::write(&path, legacy.to_string()).unwrap();
        assert_eq!(accessibility::load_snapshot(window_id).unwrap().nodes[0].depth, 0);

        snap.nodes[0].depth = 3;
        accessibility::save_snapshot(&snap).expect("replace cached snapshot");
        assert_eq!(accessibility::load_snapshot(window_id).unwrap(), snap);
        std::fs::remove_file(path).unwrap();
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
        assert!(instructions.contains("automatic"));
        assert!(instructions.contains("compact text"));

        // tools/list -> 11 tools
        let list_reply =
            mcp_server::handle_line(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#).unwrap();
        let list_val: serde_json::Value = serde_json::from_str(&list_reply).unwrap();
        let tools = list_val["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 11);
        let show = tools.iter().find(|tool| tool["name"] == "win_show").unwrap();
        assert_eq!(show["inputSchema"]["properties"]["restoreFocus"]["type"], "boolean");
        let restore = tools.iter().find(|tool| tool["name"] == "win_restore_focus").unwrap();
        assert_eq!(restore["inputSchema"]["required"], serde_json::json!(["pid"]));
        assert_eq!(restore["inputSchema"]["properties"]["pid"]["minimum"], 1);
        let windows = tools.iter().find(|tool| tool["name"] == "win_list_windows").unwrap();
        let window_props = &windows["inputSchema"]["properties"];
        assert_eq!(window_props["pid"]["type"], "integer");
        assert_eq!(window_props["onScreenOnly"]["type"], "boolean");
        let snapshot = tools.iter().find(|tool| tool["name"] == "win_snapshot").unwrap();
        let snapshot_props = &snapshot["inputSchema"]["properties"];
        for (field, kind) in [
            ("maxDepth", "integer"),
            ("interactiveOnly", "boolean"),
            ("withBounds", "boolean"),
            ("query", "string"),
            ("diff", "boolean"),
        ] {
            assert_eq!(snapshot_props[field]["type"], kind, "{field}");
        }

        // tools/call win_doctor -> isError == false
        let doc_reply = mcp_server::handle_line(
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"win_doctor","arguments":{}}}"#,
        )
        .unwrap();
        let doc_val: serde_json::Value = serde_json::from_str(&doc_reply).unwrap();
        assert_eq!(doc_val["result"]["isError"], false);
        let doctor = doc_val["result"]["content"][0]["text"].as_str().unwrap();
        assert!(doctor.starts_with("ok doctor | ") || doctor.starts_with("fail doctor | "));
        assert!(doctor.contains(" | screenRecording=true accessibility="));
        assert!(doctor.contains(" elevated="));

        let windows_reply = mcp_server::handle_line(
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"win_list_windows","arguments":{"pid":0,"onScreenOnly":true}}}"#,
        )
        .unwrap();
        let windows_val: serde_json::Value = serde_json::from_str(&windows_reply).unwrap();
        assert_eq!(windows_val["result"]["isError"], false);
        assert_eq!(windows_val["result"]["content"][0]["text"], "# 0 windows");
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
    fn cli_parser_accepts_snapshot_filters_and_aliases() {
        for flags in [
            vec!["--interactive", "--query", "Save changes", "--bounds", "--diff"],
            vec!["--no-text", "-q", "Save changes", "--with-bounds", "--diff"],
            vec!["--diff", "--query=Save changes", "--bounds", "--interactive"],
        ] {
            let args = flags.into_iter().map(String::from).collect::<Vec<_>>();
            let parsed = ParsedArgs::parse(&args);
            assert!(parsed.has_flag(&["--interactive", "--no-text"]));
            assert_eq!(parsed.str_flag(&["--query", "-q"]).as_deref(), Some("Save changes"));
            assert!(parsed.has_flag(&["--bounds", "--with-bounds"]));
            assert!(parsed.has_flag(&["--diff"]));
            assert!(parsed.positionals.is_empty());
        }

        let defaults = ParsedArgs::parse(&[]);
        assert!(!defaults.has_flag(&["--interactive", "--no-text", "--bounds", "--with-bounds", "--diff"]));
        assert_eq!(defaults.str_flag(&["--query", "-q"]), None);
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
            let error = dispatch_cli("scroll", &ParsedArgs::parse(&args)).unwrap_err();
            assert!(output_formatter::format_error(&error.to_response()).starts_with("error [invalid_argument]: "));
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
            assert!(response["result"]["content"][0]["text"].as_str().unwrap().starts_with("error [invalid_argument]: "));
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
