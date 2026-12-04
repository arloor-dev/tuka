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
            "--dx", "--dy",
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
      mac-ctl doctor
      mac-ctl windows [--app <name>] [--title <substr>] [--pid <pid>] [--on-screen]
      mac-ctl snapshot --window <id> | --app <name> [--max-nodes N] [--max-depth N] [--interactive|--no-text] [--bounds] [--query <substr>] [--diff]
      mac-ctl screenshot --window <id> | --app <name> -o <path.png> [--annotate] [--grid] [--retina]
      mac-ctl click --window <id> | --app <name> (<@eN> | <rx> <ry>) [--right] [--double] [--mode auto|background|activate] [--no-restore-focus] [--wait-ms N] [--screenshot <path>]
      mac-ctl fill --window <id> | --app <name> <@eN> <text> [--mode auto|background|activate] [--wait-ms N] [--screenshot <path>]
      mac-ctl key --window <id> | --app <name> <combo> [--mode auto|background|activate] [--wait-ms N] [--screenshot <path>]
      mac-ctl type --window <id> | --app <name> <text> [--mode auto|background|activate] [--wait-ms N] [--screenshot <path>]
      mac-ctl scroll --window <id> | --app <name> <rx> <ry> --dy <px> [--dx <px>] [--mode auto|background|activate]
      mac-ctl mcp                                  # Start stdio JSON-RPC 2.0 MCP server
      mac-ctl overlay [--idle-timeout <sec>]       # Run click-through floating virtual cursor overlay

    OUTPUT: compact text for agents (including errors).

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
                print(OutputFormatter.formatWindows(list))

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
                    throw MacCtlError("invalid_argument", "用法：mac-ctl scroll --window <id> <rx> <ry> --dy <px>")
                }
                let dx = Int32(parsed.int("--dx") ?? 0)
                let dy = Int32(parsed.int("--dy") ?? -300)
                let res = try await Engine.scroll(
                    selector: parsed.selector(),
                    rx: rx,
                    ry: ry,
                    dx: dx,
                    dy: dy,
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
