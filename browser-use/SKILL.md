---
name: tuka-browser
description: Operate the user's already-running Microsoft Edge and its signed-in profile through Tuka. Use for live web tasks that need the user's Edge session, such as checking a signed-in page or testing and capturing a page in Edge.
---

# Tuka Browser

Delegate the entire browser task to `tukad browser run`. Tuka uses its configured model and isolated browser worker. Give it the task, the allowed actions, and a clear completion condition. Use `--url` for a known starting page and reuse `--tab-group` for follow-ups on the same task.

On Windows, start the Tuka desktop app and use its bundled CLI in PowerShell:

```powershell
$tukad = Join-Path $env:LOCALAPPDATA 'Programs/Tuka/tukad.exe'
& $tukad browser run --url 'https://example.com' --tab-group '标题检查' --task '读取页面标题并报告，确认后停止'
```

If Tuka is installed elsewhere, use its actual `tukad` path. On macOS the bundled CLI is normally `/Applications/Tuka.app/Contents/MacOS/tukad`. Use `browser run --help` for options.

The CLI defaults to the running Edge and requires a live attachment. Omit `--profile` when using the user's existing browser. `mode=extension_bridge` or `mode=attached` confirms a live connection. If attachment fails, report the prerequisite shown by the CLI. Keep live attachment required when a task depends on the user's sign-in.

The command needs access to the host's Tuka data directory and loopback daemon. When Antigravity uses a terminal sandbox, request host execution for this command through its normal command approval flow.

Read `summary`, `current_url`, and `partial` in the JSON. `partial=true` exits nonzero and includes `stop_reason`. Use `screenshots` and `trace_path` when the user needs evidence or the result needs checking. Before retrying, check whether any state-changing step may already have taken effect. Ctrl+C cancels the task. While the Browser Bridge controls a tab, click 「我要接管」 at the bottom of that page to stop the current browser task. If the result reports `stop_reason=human_takeover`, wait for the user to ask to continue, then start a new task and read the current page again.
