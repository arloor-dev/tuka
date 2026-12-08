---
name: agent-browser
description: Browser automation via Tuka's isolated browser subagent powered by agent-browser. Use when the user needs to interact with websites, including navigating pages, filling forms, clicking buttons, taking screenshots, extracting data from JS-rendered pages, testing web apps, or automating any browser task using the user's Edge (or fallback Chrome) profile.
allowed-tools: Bash(agent-browser:*), Bash(npx agent-browser:*)
metadata:
  adk_additional_tools: inspect_image
---

# agent-browser (Subagent Mode)

In Tuka, browser automation runs inside an **isolated browser subagent** via the `browser_agent` tool rather than directly in the main agent's shell. This keeps verbose accessibility snapshots, DOM dumps, and multi-step navigation out of the main agent's context window.

## How to use

Call the `browser_agent` tool with a clear task description and completion criteria:

- `task` (required): What to accomplish, what data to extract, and when to stop.
- `url` (optional): Starting URL to open first.
- `tab_group` (recommended): Concise intent-based tab group name (2–12 characters, e.g. `PR 审查`, `机票比价`, `文档检索`). Reuse the exact same `tab_group` for follow-up steps of the same intent so tabs stay together, and choose a distinct `tab_group` for a new intent so tabs are isolated in separate Chrome/Edge tab groups.
- `headed` (optional): Defaults to `true` (reuses an already-running browser window via the Tuka Browser Bridge extension when installed, or via live WebSocket CDP if remote debugging is enabled; otherwise falls back to opening a visible browser window). Set `false` only when headless execution is explicitly needed.
- `browser` (optional): Defaults to `auto` (Microsoft Edge under the user's profile; falls back to Google Chrome if Edge is not installed). Can be overridden to `edge` or `chrome`.
- `profile` (optional): Profile directory or display name (defaults to the browser's active user profile).
- `close_after` (optional): Defaults to `false` so follow-up browser tasks in the same conversation can reuse open tabs; set `true` to close the managed browser immediately after the task.

## Important rules

- A tab controlled through the Browser Bridge shows 「我要接管」 at the bottom of the page. If the user clicks it and the tool reports `human_takeover`, wait for the user to ask to continue. Read a fresh snapshot on the next invocation.

- Keep delegation scoped to the user's requested outcome, with a clear stopping condition. Do not add site-wide inventories, unrelated tabs, unavailable history/diffs, or tool diagnostics to a single-item lookup. Return once the answer is supported, or a requested change has been verified.
- A `partial` result may already answer the user’s question. Use verified findings first and explain uncertainty. Continue only for an unmet core requirement with new information or a materially different method; do not automatically repeat the same task.
- Do **not** run `agent-browser` directly through `shell` in the main agent for normal web browsing/automation tasks — always delegate to `browser_agent` so browser context stays isolated.
- Do **not** probe `http://127.0.0.1:9222/json/version`, run `agent-browser connect 9222`, or write ad-hoc raw WebSocket CDP scripts in `shell`: Chromium/Edge M144+ (`edge://inspect/#remote-debugging`) serves WebSocket-only CDP via `DevToolsActivePort` (HTTP `/json/*` returns 404), and each new raw WebSocket connection triggers a separate "Allow remote debugging?" confirmation popup in Edge. `browser_agent` automatically connects via WebSocket and reuses one persistent approved session.
- Browser automation over CDP works even when the browser window is in the background; foreground visibility is only needed when the user must complete interactive login/SSO/2FA.
- Do not assume `window` scrolls the main page: modern SPAs and admin dashboards often lock `html`/`body` to viewport height and scroll an inner container (such as `main`, `.content`, nested lists, dialogs, or sidebars). Prefer `scrollintoview <selector-or-@eN>` when the target is already in the DOM, or identify the actual overflowing container (`scrollHeight > clientHeight`) and use `scroll down 300 --selector <verified-container>` instead of repeatedly scrolling `window`. Use direction words with positive CSS-pixel amounts; DOM/CDP scrolling does not inherit macOS Natural scrolling or Mos wheel reversal. Run dependent follow-ups (`eval`/`screenshot` after `scroll` or `wait`) in the next turn rather than in parallel, and verify that the target container's `scrollTop` or viewport position actually moved (`✓ Done`, `window.scrollY`, or live data refreshes do not prove a container scrolled). For wheel-driven custom surfaces, move the CDP pointer inside the pane before sending `mouse wheel` (positive `dy` views lower content).
- Only fall back to specialized `agent-browser` CLI workflows (such as Electron desktop app automation or `agent-browser doctor`) if the user explicitly asks for CLI diagnostics outside normal browser control.
- When `browser_agent` returns `screenshot_details` (or `screenshots`) and you genuinely need to visually double-check a result yourself (such as before a risky submit/publish or after a partial cutoff), pick the exact screenshot `path` using `screenshot_details` (`step`, `kind`, `label`, `url`, `title`) rather than guessing by filename, and call `inspect_image` with that path. Avoid redundant `inspect_image` calls when the subagent already verified the outcome cleanly.
