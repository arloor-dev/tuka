---
name: win-computer-use
description: Delegate Windows and macOS native desktop UI tasks to Tuka's local daemon and isolated computer worker through a standalone CLI or MCP. Use for inspecting, screenshotting, or interacting with desktop apps. Web-page tasks should use browser tools.
---

# Desktop Computer Use

将完整的桌面操作任务交给本机 Tuka daemon；daemon 使用自身配置的模型启动独立 `tukad --automation-worker`，处理窗口快照、截图和交互，仅返回摘要及证据路径。外部 Agent 不需要自己循环调用点击/截图工具，也不需要向 MCP 传递模型密钥。

## 入口选择

- 已连接 `tuka-computer-use` MCP 时，调用 `computer_agent`，传入 `task`，可选 `app`、`title`、`window_id` 和 `model`。
- 未连接 MCP 时，使用本 Skill 目录下的 `bin/tukad`（Windows 为 `bin/tukad.exe`）执行 CLI。使用绝对路径，不依赖当前工作目录。
- macOS 安装版也可使用 `/Applications/Tuka.app/Contents/MacOS/tukad`。
- daemon 必须已启动并配置模型。先执行 `computer-use status` 检查；找不到 endpoint 时按错误说明启动新版 Tuka，或运行同目录 `tukad --addr 127.0.0.1:0`。已有 Tuka 在运行时不要另启一个使用相同数据目录的 daemon。

## 独立 Skill / CLI

macOS（将路径替换为实际 Skill 路径）：

```bash
TUKAD="/absolute/path/to/win-computer-use/bin/tukad"
"$TUKAD" computer-use status
"$TUKAD" computer-use run --app Calculator --task '读取计算器当前显示值，只读，不点击或输入'
```

Windows：

```powershell
$TUKAD = "$env:USERPROFILE\.tuka\skills\win-computer-use\bin\tukad.exe"
& $TUKAD computer-use status
& $TUKAD computer-use run --app Calculator --task '读取计算器当前显示值，只读，不点击或输入'
```

`run` 支持 `--app`、`--title`、`--window`、`--model`。`--task` 应包含目标、允许执行的操作、期望结果及完成条件；延续任务时带上上次摘要和证据，每次调用创建独立会话，不隐式续用上次上下文。

- 保持用户任务范围：查询单个条目的字段时，读取目标条目、字段和值即可，不额外要求遍历无关规则或截图收尾。仅在用户要求或确实需要消除歧义时补充截图。
- 交接时逐字保留已确认的完整字段名和值，并说明来源。完整的控件 `val` 不能被后续截图中截断的文本覆盖；放大图片也不能恢复不可见的后缀。截图与控件内容冲突时，只复核该字段。
- 收到部分结果时，先看已有摘要是否已经满足用户目标；仍需继续时只委派具体缺项，并携带当前选中项、筛选状态和已读取的精确值，避免重复点击开关或重新搜索。

CLI 输出 JSON。检查 `summary`、`partial`、`stop_reason`、`run_id`、`trace_path`、`subagent_session_id` 和 `screenshots`。`partial=true` 时 CLI 返回非零状态、MCP 设置 `isError=true`，仍保留阶段性结果。根据证据汇报，不能把部分完成当作成功，也不要盲目重复可能已经生效的操作。

## daemon 连接与取消

默认从 daemon 数据目录的私有 `computer-endpoint.json` 发现地址。使用自定义目录时在子命令之后传 `--data-dir <dir>`，或设置 `TUKA_DATA_DIR`。默认目录为 macOS `~/Library/Application Support/tuka`、Windows `%AppData%\tuka`。

也可使用 `TUKA_DAEMON_URL` 和 `TUKA_DAEMON_TOKEN` 指定本机连接；token 只放环境变量，不写入命令参数、回复或日志。仅支持 loopback HTTP，模型请求仍继承 daemon 的系统代理设置。

- CLI Ctrl-C / 终止客户端、MCP 请求取消或连接断开会取消对应任务并清理 worker。
- `computer_status` / `computer-use status` 查看当前操控任务。
- 用户要求接管时，使用 status 返回的控制任务 `id` 调用 `computer_takeover`（`run_id` 参数），或 `computer-use takeover --run-id <id>`。这里的 ID 与任务结果中的日志 `run_id` 不同。
- 接管后会暂停新的操控。仅在用户明确交回控制后调用 `computer_resume` 或 `computer-use resume`；它不会自动重启旧任务。

## MCP 配置

```json
{
  "mcpServers": {
    "computer-use": {
      "command": "/absolute/path/to/win-computer-use/bin/tukad",
      "args": ["computer-use", "mcp"]
    }
  }
}
```

Windows 的 command 使用 `tukad.exe`。更改配置后刷新 MCP 连接。暴露工具为 `computer_agent`、`computer_status`、`computer_takeover`、`computer_resume`。

普通桌面任务使用上述任务级入口。只有在明确排查原生控制器时，才读取 [底层控制器参考](references/native-controller.md)，其中保留 `mac-ctl` / `win-ctl` 的 CLI 和旧 MCP 用法。

## macOS 跨 Space 与只读任务

- 只读任务直接 `snapshot` / `screenshot`：hidden、minimized、offscreen、其他 Space 均可后台读取，不需要 `show`，不切 Space。
- 遇到 `show_failed` 或 `window_other_space`，但 `snapshot` 已有节点时，禁止连打 `show`，直接读树。
- `--query` 同时尝试中文和英文标识：例如「香港」以及 URL/Header 中的 `hongkong`、`account`，不能仅凭中文 `matched=0` 判断不存在。
- `[other-space]` / `window_other_space` 区分于 `[hidden]`、`[minimized]`、同 Space `[offscreen]` 及 `[tray] [no-window]`；同 Space 遮挡窗口仍是 on-screen。其他 Space 判定基于前台窗口匹配整个活跃显示器矩形及目标正常坐标。
- 需要点击、滚动或输入时：`show --window <WID> --no-restore-focus` 一次切过去，记录返回的 `previousPid`，完成本段 `click` / `scroll` / `fill` / `key` / `type`，再 `restore-focus --pid <previousPid>`。不要每条命令之间来回切 Space。daemon 在运行正常结束、partial、超时、取消或错误时自动归还尚未恢复的最初前台。
- `auto` / `background` 对其他 Space 输入报 `window_other_space`；显式 `--mode activate` 允许激活其他 Space 并等待坐标刷新，默认单次操作后恢复焦点，`--no-restore-focus` 保持目标 Space。hidden、minimized、同 Space offscreen、tray 输入仍须先 `show`，禁止直接 activate；取消隐藏/最小化后可能重新判定为其他 Space。
- 底层 MCP 对应 `mac_show` 的 `restoreFocus: false` 与 `mac_restore_focus` 的 `pid`；直接使用底层 CLI/MCP 时，调用方负责最后归还焦点。
