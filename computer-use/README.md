# Desktop Computer-Use (`win-ctl` / `mac-ctl`)

Desktop task delegation (**standalone Skill + MCP → local daemon → isolated worker**).

External agents now use `tukad computer-use run` or `tukad computer-use mcp`.
The daemon owns model configuration, persistent sessions, run logs, device control,
and cancellation. Each task launches `tukad --automation-worker`; the external
agent receives a summary and evidence paths. The native controllers remain available
for diagnostics:

- **Windows (`windows/` → `bin/win-ctl.exe`)**: Native Rust binary using Win32, COM UI Automation, `PrintWindow(PW_RENDERFULLCONTENT)`, `PostMessageW`, and `SendInput` (Per-Monitor DPI v2 aware).
- **macOS (`macos/` → `bin/mac-ctl`)**: Native Swift binary using `AXUIElement`, `ScreenCaptureKit`, and `CGEvent.postToPid`.

## Quick Install on Windows

```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
```

This runs unit tests, builds `bin\win-ctl.exe` and `bin\tukad.exe`, installs the Agent Skill to `%USERPROFILE%\.tuka\skills\win-computer-use\`, and runs `win-ctl doctor`.

Like `mac-ctl`, `win-ctl` returns compact agent output with `wid=` window IDs and `@eN` control references. Windows snapshots support `--interactive`, `--query`, `--bounds`, and `--diff`. Window listings report `[minimized]`, `[hidden]`, `[offscreen]`, `[other-desktop]`, and `[tray] [no-window]`. Use `show` to reveal a window and `restore-focus --pid <previousPid>` after temporarily switching desktops for interaction. The daemon automatically returns outstanding focus when the task ends. See the [native controller reference](references/native-controller.md) for commands and examples.

### Windows MCP Server Configuration (`%USERPROFILE%\.gemini\config\mcp_config.json`)

```json
{
  "mcpServers": {
    "win-computer-use": {
      "command": "C:\\Users\\<your-user>\\.tuka\\skills\\win-computer-use\\bin\\tukad.exe",
      "args": ["computer-use", "mcp"]
    }
  }
}
```

---

## macOS (`mac-ctl`)

Designed for **Antigravity**, **Tuka**, **Codex**, **Claude Code**, and any local coding agent that needs to inspect, screenshot, and interact with macOS desktop applications **without stealing foreground focus whenever possible**.

## Architecture: 3-Tier Background-First Execution

1. **L1 Semantic Background (`mode: "ax"`)** — Uses `AXUIElement` (`kAXPressAction`, `kAXValueAttribute`) to inspect and operate controls via compact `@e1`, `@e2`... references without moving the cursor or activating the window (works even when the target window is occluded).
2. **L2 Process-Targeted Events (`mode: "pid_event"`)** — Uses `CGEvent.postToPid(pid)` to deliver keyboard shortcuts and Unicode text directly to the target process queue without bringing it to the front.
3. **L3 Brief Activation + Focus Restore (`mode: "activated"`)** — Fallback for self-drawn GPU/Metal apps (e.g. GPUI, games, Canvas) on raw coordinate clicks/scrolls; automatically saves and restores the user's previous frontmost application (`restoredFocus: true`).
4. **Background Window Capture** — Uses `ScreenCaptureKit` (`SCScreenshotManager.captureImage`) with a non-blocking 1.5s timeout fallback to WindowServer backing-store capture, outputting 1x logical-point PNGs so screenshot coordinates match click coordinates 1:1, with optional `--annotate` (Set-of-Mark `@eN` boxes) and `--grid` (100px coordinate ruler).

## Requirements

- macOS 14+ (tested on macOS 15.7 Apple Silicon)
- Swift 5.10+ / Command Line Tools (`xcode-select --install`)
- macOS Permissions granted to the host app running `mac-ctl`:
  - **Screen Recording** (`System Settings → Privacy & Security → Screen & System Audio Recording`)
  - **Accessibility** (`System Settings → Privacy & Security → Accessibility`)

## Build and use on macOS

The source is maintained in this Tuka repository under `computer-use/macos/`. A bundled Tuka installation includes the controller at `/Applications/Tuka.app/Contents/MacOS/mac-ctl`; no separate global skill installation is needed for Tuka.

To build a standalone binary from this repository:

```bash
cd /path/to/tuka/computer-use
./install.sh
./bin/mac-ctl doctor
```

## CLI Quick Reference

All commands return compact text for agents, including errors. Repeated labels and internal AX paths/actions are omitted; coordinates are included only when requested for snapshots. There are no JSON output switches. MCP still uses JSON-RPC framing, with compact text in tool content and inline PNGs for screenshots. Snapshot caches remain JSON internally.

```bash
MAC_CTL="/Applications/Tuka.app/Contents/MacOS/mac-ctl"

# Discover windows
"$MAC_CTL" windows --app Calculator

# Capture Accessibility tree (@e1, @e2...) in background
"$MAC_CTL" snapshot --window <WID>
"$MAC_CTL" snapshot --window <WID> --interactive
"$MAC_CTL" snapshot --window <WID> --query "Submit"
"$MAC_CTL" snapshot --window <WID> --bounds
"$MAC_CTL" snapshot --window <WID> --diff

# Capture background window screenshot (with @eN boxes or 100px grid)
"$MAC_CTL" screenshot --window <WID> -o /tmp/win.png --annotate
"$MAC_CTL" screenshot --window <WID> -o /tmp/win.png --grid

# True-background L1 click & fill
"$MAC_CTL" click --window <WID> @e6 --wait-ms 200 --screenshot /tmp/after.png
"$MAC_CTL" fill --window <WID> @e3 "hello world"

# Background L2 keyboard shortcut / text
"$MAC_CTL" key --window <WID> cmd+b
"$MAC_CTL" type --window <WID> "search text"

# Coordinate click / scroll (relative to window top-left in logical points)
"$MAC_CTL" click --window <WID> 220 180 --wait-ms 300 --screenshot /tmp/after.png
"$MAC_CTL" scroll --window <WID> 500 300 --direction down --amount 120
```

For `--diff`, first take a full snapshot and keep the same filtering options on subsequent calls. Changes are marked `+` (added), `~` (modified), and `-` (removed). Always use the latest `@eN` references; when the baseline is incomplete or too many references have shifted, the controller returns a full snapshot instead.

### Scroll direction and verification

Use `mac-ctl scroll --window <WID> <rx> <ry> --direction down --amount 120`
or MCP `mac_scroll` with `direction` and `amount`. Directions `up/down/left/right`
mean which content to reveal. Amount is a positive integer pixel delta, default 120.
The controller maps direction to Quartz signs and emits continuous pixel events
with a complete `began → changed → ended` sequence (no synthetic momentum).
Splitting preserves every pixel, including amounts below six.

This phased path avoids [Mos's mouse-wheel reversal/smoothing path](https://github.com/Caldis/Mos/blob/master/Mos/ScrollCore/ScrollCore.swift),
which ignores trackpad-style phased events. Do not compensate for Natural scrolling or Mos in
the caller. Other event remappers and apps can still alter or ignore injected
input, so a successful dispatch is not a movement guarantee.

The old CLI `--dx/--dy` and MCP `dx/dy` arguments have been removed; callers must
supply `direction`. Removed arguments are rejected even alongside valid direction
input, preventing silent execution of an outdated command. Windows `win-ctl` /
`win_scroll` use the same direction/amount interface, with amount in wheel units
(120 per notch, range 1–32767), while macOS uses pixel deltas. The controller owns
the platform-specific sign mapping.

Coordinates are logical points from the window's top-left and must lie inside
the intended pane. Start with a small scroll and compare visible rows or scrollbar
position after updates settle. If unchanged, check pane hit-testing and boundaries
before retrying or explicitly activating the window. Keep user preferences and
utilities unchanged. Browser automation uses its own semantic interface, e.g.
`scroll down 300 --selector <verified-container>` for nested panes.

## Standalone Skill and Antigravity MCP

Build both the daemon/client and native controller:

```bash
./install.sh
# Optionally install the self-contained Skill (including binaries/references):
./install.sh --install-skill --skill-dir "$HOME/.agents/skills/win-computer-use"
```

On Windows use `install.ps1` (builds both executables and installs the Skill by
default). Builds require the Go toolchain specified in `../daemon/go.mod` plus
Swift on macOS or Rust on Windows. Network proxy environment variables are inherited.

Start the updated Tuka app, or run `./bin/tukad --addr 127.0.0.1:0` for a standalone
daemon. Configure a model in Tuka's data-directory `config.json` or through the
existing provider environment variables. Do not run a second daemon against the
same data directory while Tuka is active. The standalone CLI and MCP reuse the
running daemon, so they share device serialization and human takeover state with
Tuka. They never auto-start a second instance.

```bash
./bin/tukad computer-use status
./bin/tukad computer-use run --app Calculator --task 'Read the current display; do not click or type'
```

Load this folder's `SKILL.md` in the external agent, or configure
`~/.gemini/config/mcp_config.json`:

```json
{
  "mcpServers": {
    "computer-use": {
      "command": "/Applications/Tuka.app/Contents/MacOS/tukad",
      "args": ["computer-use", "mcp"]
    }
  }
}
```

A standalone installation can use its absolute `bin/tukad` path instead. Windows
uses `bin/tukad.exe`. Refresh the MCP connection after changing configuration.
The tools are `computer_agent`, `computer_status`, `computer_takeover`, and
`computer_resume`. MCP startup and tool discovery work without a running daemon;
actual calls report a clear connection error until the daemon is ready.

The daemon atomically publishes a private `computer-endpoint.json` (0600 on Unix)
containing its loopback address and token, and removes its own file on shutdown.
Clients re-read this file for each request so a daemon restart does not require an
MCP restart. Custom data directories use `TUKA_DATA_DIR` or a subcommand
`--data-dir` flag; explicit connections use `TUKA_DAEMON_URL` plus
`TUKA_DAEMON_TOKEN`. Tokens must not be placed in command arguments. Loopback
connections bypass outbound proxies; model traffic retains the normal proxy setup.

`run` supports `--task`, `--app`, `--title`, `--window`, and `--model`. Each call
creates a fresh persisted session; include prior findings when continuing a task.
JSON results include summary, evidence paths, journal ID and partial/stop status.
Partial results have a nonzero CLI exit status and MCP `isError=true`.
Ctrl-C, request cancellation, and MCP disconnect cancel the task and worker.
`status` lists control IDs; `takeover --run-id <control-id>` stops a run and
reserves the device for the user. Only invoke `resume` after the user explicitly
returns control. Control IDs differ from journal IDs in task results.

For native-controller debugging only, `mac-ctl mcp` / `win-ctl mcp` still expose
the original low-level tools. They do not invoke the daemon worker and are not
the recommended external-agent configuration.

## Safety Guardrails

- Every interaction requires an explicit `--window`, `--app`, or `--pid` target (no blind full-screen clicks).
- Sensitive security & credential apps (`System Settings`, `Keychain Access`, `Passwords`, `1Password`, `Bitwarden`, `KeePassXC`, `SecurityAgent`, `CoreAuthUI`) are blocked by default unless `--allow-sensitive` is explicitly passed.
- `AXSecureTextField` password values are always redacted as `<redacted>`.
