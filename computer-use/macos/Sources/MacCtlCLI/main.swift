import Foundation
import MacCtlCore

struct CLIParser {
    let args: [String]
    var flags: [String: String] = [:]
    var boolFlags: Set<String> = []
    var positionals: [String] = []

    init(_ rawArgs: [String]) {
        self.args = rawArgs
        let valueTaking: Set<String> = [
            "--window", "-w",
            "--app", "-a",
            "--title", "-t",
            "--pid",
            "--out", "-o",
            "--mode",
            "--wait", "--wait-ms",
            "--screenshot",
            "--max-nodes",
            "--max-depth",
            "--query", "-q",
            "--direction", "--amount",
            "--idle-timeout",
        ]
        var i = 0
        while i < rawArgs.count {
            let tok = rawArgs[i]
            if tok == "--" {
                positionals.append(contentsOf: rawArgs[(i + 1)...])
                break
            }
            if tok.hasPrefix("-") && !isNegativeNumber(tok) {
                if let eqIdx = tok.firstIndex(of: "=") {
                    let key = String(tok[..<eqIdx])
                    let val = String(tok[tok.index(after: eqIdx)...])
                    flags[key] = val
                } else if valueTaking.contains(tok), i + 1 < rawArgs.count {
                    flags[tok] = rawArgs[i + 1]
                    i += 1
                } else {
                    boolFlags.insert(tok)
                }
            } else {
                positionals.append(tok)
            }
            i += 1
        }
    }

    private func isNegativeNumber(_ s: String) -> Bool {
        s.hasPrefix("-") && Double(s) != nil
    }

    func string(_ keys: String...) -> String? {
        for k in keys {
            if let v = flags[k] { return v }
        }
        return nil
    }

    func int(_ keys: String...) -> Int? {
        for k in keys {
            if let v = flags[k], let n = Int(v) { return n }
        }
        return nil
    }

    func has(_ keys: String...) -> Bool {
        for k in keys {
            if boolFlags.contains(k) || flags[k] != nil { return true }
        }
        return false
    }

    func selector() -> WindowSelector {
        WindowSelector(
            windowId: int("--window", "-w").map { UInt32($0) },
            app: string("--app", "-a"),
            title: string("--title", "-t"),
            pid: int("--pid").map { Int32($0) }
        )
    }

    func actionOptions() -> ActionOptions {
        let modeStr = string("--mode") ?? (has("--background") ? "background" : (has("--activate") ? "activate" : "auto"))
        let mode = RequestedMode(rawValue: modeStr) ?? .auto
        let restoreFocus = !has("--no-restore-focus")
        return ActionOptions(
            mode: mode,
            restoreFocus: restoreFocus,
            allowSensitive: has("--allow-sensitive"),
            waitMs: int("--wait-ms", "--wait") ?? 150,
            screenshotOut: string("--screenshot"),
            annotateScreenshot: has("--annotate"),
            gridScreenshot: has("--grid")
        )
    }
}

func printUsage() {
    let usage = """
    mac-ctl — Background-first macOS Computer Use Controller (CLI + MCP)

    USAGE:
      mac-ctl restore-focus --pid <previousPid>
      mac-ctl doctor
      mac-ctl show (--window <id> | --app <name> | --pid <pid>) [--title <substr>] [--no-restore-focus]
      mac-ctl windows [--app <name>] [--title <substr>] [--pid <pid>] [--on-screen]
      mac-ctl snapshot --window <id> | --app <name> [--max-nodes N] [--max-depth N] [--interactive|--no-text] [--bounds] [--query <substr>] [--diff]
      mac-ctl screenshot --window <id> | --app <name> -o <path.png> [--annotate] [--grid] [--retina]
      mac-ctl click --window <id> | --app <name> (<@eN> | <rx> <ry>) [--right] [--double] [--mode auto|background|activate] [--no-restore-focus] [--wait-ms N] [--screenshot <path>]
        click mode: auto tries AX first; background uses verified AX row selection or window-targeted mouse events without activation.
      mac-ctl fill --window <id> | --app <name> <@eN> <text> [--mode auto|background|activate] [--wait-ms N] [--screenshot <path>]
      mac-ctl key --window <id> | --app <name> <combo> [--mode auto|background|activate] [--wait-ms N] [--screenshot <path>]
      mac-ctl type --window <id> | --app <name> <text> [--mode auto|background|activate] [--wait-ms N] [--screenshot <path>]
      mac-ctl scroll --window <id> | --app <name> <rx> <ry> --direction up|down|left|right [--amount <px>] [--mode auto|background|activate]
      mac-ctl mcp                                  # Start stdio JSON-RPC 2.0 MCP server
      mac-ctl overlay [--idle-timeout <sec>]       # Run click-through floating virtual cursor overlay

    OUTPUT: compact text for agents (including errors).

    VISIBILITY: Read-only snapshot/screenshot work directly on hidden/minimized/offscreen/other-Space windows without show or Space switching. After show_failed/window_other_space with snapshot nodes, never repeat show; read the tree. Try Chinese and English --query identifiers (香港, hongkong, account from URL/Header).
    [other-space] auto/background can verify fill @eN, single left click @eN on table rows or readable state controls, and scroll when the native AXScrollArea has an axis-matching AXScrollBar.
    GPUI virtual-list scroll, stateless buttons, coordinate clicks, right/double clicks, key and type return window_other_space. Read back uncertain AX results before retrying. To switch, run show --window <WID> --no-restore-focus once, keep previousPid, finish the segment, then run restore-focus --pid <previousPid>. The daemon returns outstanding focus at run end, including partial/timeout/cancellation/error; direct CLI/MCP callers restore it themselves.
    Explicit --mode activate can cross Spaces, wait for stable geometry and active focus, then restore focus by default. Hidden/minimized/same-Space offscreen/tray input still requires show first. Unhide/unminimize may reveal other-Space state.
      show restores the user's focus by default. A successful PID dispatch does not prove the control acted.
      Some AppKit views reject first mouse; pointer delivery may reorder background windows.

    SCROLL: rx/ry are logical points from the window's top-left, inside the target pane.
      Prefer --direction: down reveals lower content, right reveals content to the right.
      --amount is a positive integer pixel delta (default 120). Directional input sends
      began/changed/ended pixel events, avoiding Mos's mouse-wheel reversal/smoothing.
      Direction is required. Try amount 120, then verify the pane moved; ok confirms dispatch only.
      Integer splitting preserves the full delta, including amounts below 6.

    GLOBAL FLAGS:
      --allow-sensitive    Allow interacting with blocked security/settings apps
    """
    print(usage)
}

@main
struct MacCtlMain {
    static func main() {
        let raw = Array(CommandLine.arguments.dropFirst())
        guard let subcommand = raw.first else {
            printUsage()
            exit(0)
        }

        if subcommand == "-h" || subcommand == "--help" || subcommand == "help" {
            printUsage()
            exit(0)
        }

        if subcommand == "overlay" {
            let parsed = CLIParser(Array(raw.dropFirst()))
            let timeout = Double(parsed.int("--idle-timeout") ?? 180)
            MainActor.assumeIsolated {
                CursorOverlayHost.run(idleTimeoutSeconds: timeout)
            }
            exit(0)
        }

        Task {
            await runAsyncCommand(subcommand: subcommand, args: Array(raw.dropFirst()))
            exit(0)
        }
        dispatchMain()
    }

    private static func runAsyncCommand(subcommand: String, args: [String]) async {
        if subcommand == "mcp" {
            await McpServer.runStdioLoop()
            return
        }

        let parsed = CLIParser(args)

        do {
            switch subcommand {
            case "doctor":
                let res = Engine.doctor()
                print(OutputFormatter.formatDoctor(res))
                if !res.ok { exit(2) }

            case "windows", "list-windows":
                let list = Engine.listWindows(
                    app: parsed.string("--app", "-a"),
                    title: parsed.string("--title", "-t"),
                    pid: parsed.int("--pid").map { Int32($0) },
                    includeOffScreen: !parsed.has("--on-screen")
                )
                print(OutputFormatter.formatWindows(list, windowlessApps: parsed.has("--on-screen") || parsed.string("--title", "-t") != nil ? [] :
                    WindowManager.windowlessApps(app: parsed.string("--app", "-a"), pid: parsed.int("--pid").map { Int32($0) })))

            case "restore-focus":
                guard let rawPid = parsed.string("--pid"), let pid = Int32(rawPid), pid > 0 else {
                    throw MacCtlError("invalid_argument", "restore-focus 需要 --pid <正整数>。")
                }
                print(try await Engine.restoreFocus(pid: pid))

            case "show":
                let result = try await Engine.show(selector: parsed.selector(), restoreFocus: !parsed.has("--no-restore-focus"), allowSensitive: parsed.has("--allow-sensitive"))
                print(OutputFormatter.formatAction(result))

            case "snapshot":
                let useDiff = parsed.has("--diff")
                let (res, prev) = try Engine.snapshotWithPrevious(
                    selector: parsed.selector(),
                    maxNodes: parsed.int("--max-nodes") ?? 250,
                    maxDepth: parsed.int("--max-depth") ?? 16,
                    includeStaticText: !parsed.has("--no-text", "--interactive"),
                    allowSensitive: parsed.has("--allow-sensitive")
                )
                let fmtOpts = SnapshotFormatOptions(
                    withBounds: parsed.has("--bounds", "--with-bounds"),
                    query: parsed.string("--query", "-q"),
                    previous: useDiff ? prev : nil
                )
                print(OutputFormatter.formatSnapshot(res, options: fmtOpts))

            case "screenshot", "capture":
                let out = parsed.string("--out", "-o")
                    ?? parsed.positionals.first
                    ?? FileManager.default.temporaryDirectory
                        .appendingPathComponent("mac-ctl-\(Int(Date().timeIntervalSince1970)).png").path
                let res = try await Engine.screenshot(
                    selector: parsed.selector(),
                    outPath: out,
                    retina: parsed.has("--retina"),
                    annotate: parsed.has("--annotate"),
                    grid: parsed.has("--grid"),
                    allowSensitive: parsed.has("--allow-sensitive")
                )
                print(OutputFormatter.formatScreenshot(res))

            case "click":
                let pos = parsed.positionals
                let res: ActionResult
                if pos.count == 1 && pos[0].hasPrefix("@") {
                    res = try await Engine.click(
                        selector: parsed.selector(),
                        ref: pos[0],
                        rightButton: parsed.has("--right"),
                        doubleClick: parsed.has("--double"),
                        options: parsed.actionOptions()
                    )
                } else if pos.count >= 2, let rx = Double(pos[0]), let ry = Double(pos[1]) {
                    res = try await Engine.click(
                        selector: parsed.selector(),
                        rx: rx,
                        ry: ry,
                        rightButton: parsed.has("--right"),
                        doubleClick: parsed.has("--double"),
                        options: parsed.actionOptions()
                    )
                } else {
                    throw MacCtlError("invalid_argument", "用法：mac-ctl click --window <id> (<@eN> | <rx> <ry>)")
                }
                print(OutputFormatter.formatAction(res))

            case "fill":
                guard parsed.positionals.count >= 2 else {
                    throw MacCtlError("invalid_argument", "用法：mac-ctl fill --window <id> <@eN> <text>")
                }
                let res = try await Engine.fill(
                    selector: parsed.selector(),
                    ref: parsed.positionals[0],
                    text: parsed.positionals[1],
                    options: parsed.actionOptions()
                )
                print(OutputFormatter.formatAction(res))

            case "key":
                guard let combo = parsed.positionals.first else {
                    throw MacCtlError("invalid_argument", "用法：mac-ctl key --window <id> <combo>")
                }
                let res = try await Engine.key(
                    selector: parsed.selector(),
                    combo: combo,
                    options: parsed.actionOptions()
                )
                print(OutputFormatter.formatAction(res))

            case "type":
                guard let text = parsed.positionals.first else {
                    throw MacCtlError("invalid_argument", "用法：mac-ctl type --window <id> <text>")
                }
                let res = try await Engine.typeText(
                    selector: parsed.selector(),
                    text: text,
                    options: parsed.actionOptions()
                )
                print(OutputFormatter.formatAction(res))

            case "scroll":
                guard parsed.positionals.count >= 2,
                      let rx = Double(parsed.positionals[0]),
                      let ry = Double(parsed.positionals[1])
                else {
                    throw MacCtlError("invalid_argument", "用法：mac-ctl scroll --window <id> <rx> <ry> --direction up|down|left|right [--amount <px>]")
                }
                if parsed.has("--dx") || parsed.has("--dy") {
                    throw MacCtlError("invalid_argument", "--dx/--dy 已移除，请使用 --direction 和 --amount。")
                }
                for flag in ["--direction", "--amount"] {
                    if parsed.has(flag) && parsed.string(flag) == nil {
                        throw MacCtlError("invalid_argument", "\(flag) 缺少参数值。")
                    }
                }
                let input = try ScrollInput.parse(
                    direction: parsed.string("--direction"), amount: parsed.string("--amount")
                )
                let res = try await Engine.scroll(
                    selector: parsed.selector(),
                    rx: rx,
                    ry: ry,
                    input: input,
                    options: parsed.actionOptions()
                )
                print(OutputFormatter.formatAction(res))

            default:
                throw MacCtlError("unknown_command", "未知子命令：\(subcommand)。运行 `mac-ctl --help` 查看帮助。")
            }
        } catch let err as MacCtlError {
            print(OutputFormatter.formatError(ErrorResponse(code: err.code, error: err.message)))
            exit(1)
        } catch {
            print(OutputFormatter.formatError(ErrorResponse(code: "internal_error", error: error.localizedDescription)))
            exit(1)
        }
    }
}
