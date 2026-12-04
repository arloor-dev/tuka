# Desktop Computer-Use (`win-ctl` / `mac-ctl`)

Background-first native desktop computer-use controller (**CLI + MCP Server + Agent Skill**):
- **Windows (`windows/` → `bin/win-ctl.exe`)**: Native Rust binary using Win32, COM UI Automation, `PrintWindow(PW_RENDERFULLCONTENT)`, `PostMessageW`, and `SendInput` (Per-Monitor DPI v2 aware).
- **macOS (`macos/` → `bin/mac-ctl`)**: Native Swift binary using `AXUIElement`, `ScreenCaptureKit`, and `CGEvent.postToPid`.

## Quick Install on Windows

```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
```

This runs unit tests, builds `bin\win-ctl.exe`, installs the Agent Skill to `%USERPROFILE%\.tuka\skills\win-computer-use\`, and runs `win-ctl doctor --pretty`.

### Windows MCP Server Configuration (`%USERPROFILE%\.gemini\config\mcp_config.json`)

```json
{
  "mcpServers": {
    "win-computer-use": {
      "command": "C:\\Users\\<your-user>\\.tuka\\skills\\win-computer-use\\bin\\win-ctl.exe",
      "args": ["mcp"]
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
"$MAC_CTL" scroll --window <WID> 500 300 --dy -400
```

For `--diff`, first take a full snapshot and keep the same filtering options on subsequent calls. Changes are marked `+` (added), `~` (modified), and `-` (removed). Always use the latest `@eN` references; when the baseline is incomplete or too many references have shifted, the controller returns a full snapshot instead.

## Using in Antigravity

External agents may load this repository's `computer-use/SKILL.md` explicitly. Tuka uses its bundled `computer-use` skill and isolated `computer_agent` automatically.

### Optional MCP configuration

Add to `~/.gemini/config/mcp_config.json` to expose all 9 tools natively (`mac_doctor`, `mac_list_windows`, `mac_snapshot`, `mac_screenshot`, `mac_click`, `mac_fill`, `mac_key`, `mac_type`, `mac_scroll`), with `mac_screenshot` returning inline PNG images directly to the model:

```json
{
  "mcpServers": {
    "mac-computer-use": {
      "command": "/Applications/Tuka.app/Contents/MacOS/mac-ctl",
      "args": ["mcp"]
    }
  }
}
```

## Safety Guardrails

- Every interaction requires an explicit `--window`, `--app`, or `--pid` target (no blind full-screen clicks).
- Sensitive security & credential apps (`System Settings`, `Keychain Access`, `Passwords`, `1Password`, `Bitwarden`, `KeePassXC`, `SecurityAgent`, `CoreAuthUI`) are blocked by default unless `--allow-sensitive` is explicitly passed.
- `AXSecureTextField` password values are always redacted as `<redacted>`.
