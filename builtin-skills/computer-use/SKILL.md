---
name: computer-use
description: Background-first desktop application automation via Tuka's isolated computer subagent (`computer_agent`), backed by native `win-ctl` (Windows UI Automation + PrintWindow + PostMessageW) and `mac-ctl` (macOS AXUIElement + ScreenCaptureKit + CGEvent). Use when the user needs to inspect, screenshot, click, type, or automate native desktop applications (such as GPUI/Electron/Win32/AppKit apps) outside web browsers.
metadata:
  adk_additional_tools: inspect_image
---

# computer-use (Subagent Mode)

In Tuka, native desktop application control runs inside an **isolated computer subagent** via the `computer_agent` tool rather than directly in the main agent's shell. This keeps verbose UI Automation / Accessibility trees, annotated screenshots, and multi-step GUI exploration out of the main agent's context window.

## How to use

Call the `computer_agent` tool with a clear task description and completion criteria:

- `task` (required): What desktop operation to perform, what to inspect or verify, and when to stop.
- `app` (optional): Target application/process name substring (e.g. `tuka`, `notepad`, `WeChat`, `Finder`).
- `title` (optional): Optional window title substring filter.
- `window_id` (optional): Optional explicit target window ID (HWND on Windows / CGWindowID on macOS) when known.

## Scope and completion

- Preserve the user's scope. For a single-item lookup, request the item's identity, relevant field/value, and a stopping condition. Do not add a full inventory, unavailable history/diffs, or tool diagnostics as requirements.
- Example: “Read the target rule's account override field and value. Return once identified; report original value or enablement only if visible, otherwise say it is not shown. Read only.”
- If the current detail pane already answers the question, return the evidence. Additional screenshots or navigation are needed only to resolve a real ambiguity.
- A `partial` result may already answer the user’s question. Use verified findings first and explain uncertainty. Continue only for an unmet core requirement with new information or a materially different method; do not automatically repeat the same task.

## Background-first execution tiers

1. **L1 Semantic Background (`snapshot` + `@eN`)**: Uses Windows UI Automation (`Invoke` / `Toggle` / `Select` / `ExpandCollapse` / `SetValue`) or macOS `AXUIElement` without stealing foreground focus or moving the cursor—even when the window is occluded.
2. **L2 Window/Process Event (`PostMessageW` / `CGEvent.postToPid`)**: Default for coordinate clicks, scrolling, plain keys, and text typing in `auto` mode—operates in the background without bringing the app to the front.
3. **L3 Temporary Activation (`--mode activate`)**: Last resort only (global modifier shortcuts like `ctrl+b`, or apps verified via screenshot to ignore background messages), automatically restoring the user's previous foreground window and cursor afterward.

## macOS output

The macOS controller returns compact text for agents, with window IDs shown as `wid` and controls as `@eN`. The subagent can use `snapshot --interactive`, `--query <text>`, `--bounds`, or `--diff` to reduce output. Take a full snapshot first, keep the same filtering options for incremental reads, and use the latest references after each snapshot. A diff uses `+` / `~` / `-` for added / modified / removed nodes and falls back to a full snapshot when necessary.

## Important rules

- For web pages and browser workflows, prefer `browser_agent` instead of `computer_agent`.
- For scrolling tasks, identify the specific pane and require the subagent to verify visible rows or scrollbar movement after a small trial. On macOS and Windows, use `--direction up|down|left|right --amount 120`; the controller maps platform-specific direction and sends a complete continuous gesture on macOS. Amount uses pixels on macOS and wheel units on Windows (120 per notch, maximum 32767). Do not calculate signs or invert for Natural scrolling/Mos. An `ok` dispatch is not proof that the pane moved. Keep the user's scrolling preferences and utilities unchanged.
- Do **not** invoke `win-ctl` or `mac-ctl` directly in the main agent's `shell` for routine desktop automation—delegate to `computer_agent` so snapshots and visual loops stay isolated.
- Sensitive system/security/password apps (Windows Settings, Windows Security, UAC, Keychain, 1Password, Bitwarden, etc.) are blocked by default. Never attempt to bypass authentication, UAC, or CAPTCHAs.
- When `computer_agent` returns `screenshot_details` (or `screenshots`) and you genuinely need to visually verify a window state yourself, pick the exact screenshot `path` using `screenshot_details` (`step`, `kind`, `label`, `app`, `title`, `window_id`) rather than guessing by filename, and call `inspect_image` with that path. Avoid redundant `inspect_image` calls when the subagent already verified the outcome cleanly.

## macOS Spaces and read-only tasks

- Read-only tasks use `snapshot` / `screenshot` directly for hidden, minimized, offscreen and other-Space windows, without `show` or switching Spaces.
- After `show_failed` or `window_other_space`, if snapshot already has nodes, never repeatedly call `show`; read the tree directly.
- Try both Chinese and English identifiers with `--query`: e.g. 香港 and URL/Header values such as `hongkong` or `account`. A Chinese-only `matched=0` is not evidence of absence.
- `[other-space]` / `window_other_space` indicates a normal, non-hidden, non-minimized offscreen window while the foreground window fills an active display. Occluded on-screen windows are never other-Space windows. This differs from hidden, minimized, same-Space offscreen and tray/windowless states.
- For interaction, run `show --window <WID> --no-restore-focus` once, retain `previousPid`, complete a short sequence of click/scroll/fill/key/type, then `restore-focus --pid <previousPid>`. Do not switch back between commands. The daemon returns outstanding original focus on completion, partial results, timeout, cancellation or error.
- Auto/background input rejects other-Space targets. Explicit `--mode activate` permits a Space transition and waits for refreshed bounds, restoring focus by default; `--no-restore-focus` keeps the target Space. Hidden, minimized, same-Space offscreen and tray input still requires `show` first; never bypass this with activate. Unhide/unminimize can reveal other-Space state.
- Native MCP equivalents are `mac_show` with `restoreFocus: false` and `mac_restore_focus` with `pid`. Direct CLI/MCP callers own final focus restoration.
