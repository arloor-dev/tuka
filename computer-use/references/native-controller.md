# 原生控制器调试参考

仅在用户明确要求底层 CLI/MCP 调试时使用。本文件中的 mac-ctl/win-ctl mcp 是旧的底层工具入口，不会调用 daemon worker。

# Desktop Computer-Use (`win-ctl` on Windows / `mac-ctl` on macOS)

原生编译的后台优先桌面控制工具（单二进制，同时支持 **CLI** 与 **MCP Server** 模式），用于对 Windows / macOS 桌面应用进行无打扰（尽量不切前台）的界面检查、截屏与交互操作。

- **Windows（原生 Rust + Win32 / UI Automation）**：
  ```powershell
  $WIN_CTL = "$env:USERPROFILE\.tuka\skills\win-computer-use\bin\win-ctl.exe"
  ```
- **macOS（原生 Swift + AXUIElement / ScreenCaptureKit）**：
  ```bash
  MAC_CTL="/Applications/Tuka.app/Contents/Helpers/mac-ctl"
  ```

## 三层后台优先执行策略

1. **L1 语义后台（首选，`mode: "ax"`）**：Windows 通过 UI Automation（`InvokePattern` / `TogglePattern` / `SelectionItemPattern` / `ExpandCollapsePattern` / `ValuePattern`）、macOS 通过 `AXUIElement` 直接操作 `@eN` 控件。Windows 在 `auto` 模式下读回复选框、选中项和展开/折叠状态，语义动作未得到验证时回退到后台点击。`Invoke` / `AXPress` 成功只表示应用接受了请求。等待界面稳定后检查结果，确认无效时可用 `--mode background` 绕过 `Invoke` / `AXPress`。该模式仍可通过语义选中表格行并读回验证。
   - **L1.5 坐标语义命中**：Windows 和 macOS 的 `auto` 坐标单击会先用 UIA / AX 尝试命中并操作坐标下的控件。未命中或语义操作失败时，回退到 L2。Windows 在 `background` 模式下只尝试读回验证的行选择，再回退到 L2。
2. **L2 进程/窗口级事件（`mode: "pid_event"`）**：Windows 使用 `PostMessageW` 投递后台鼠标点击、滚轮、文本和按键。`type` 的 `WM_CHAR` 和单键的 `WM_KEYDOWN` 优先投递到 `hwndFocus` 指向的目标窗内焦点子窗口，找不到时投递到目标窗口。macOS 通过 `CGEvent.postToPid` 定向投递。操作后通过树或截图验证界面状态。
3. **L3 短时激活兜底（最后手段，`mode: "activated"`）**：仅当发送全局修饰快捷键（如 `ctrl+b`），或确认 L1/L2 后台模式对某个特殊窗口（如 DirectInput/全屏游戏/极少数自绘控件）无效后，才显式传 `--mode activate` / `mode: "activate"` 短暂激活目标窗口并自动还原鼠标指针与用户原前台窗口（`restoredFocus: true`）。**不要主动默认传 `mode: "activate"`，也不要单轮并行发出多个 `activate` 调用。**

## Windows 标准工作流

### 1. 环境自检
```powershell
& $WIN_CTL doctor
```
检查 `accessibility`（UI Automation COM）、`screenLocked` 和 `isElevated`（若目标窗口为管理员权限运行，需管理员权限以跨越 UIPI）。

### 2. 定位目标窗口（锁定 `wid=` / HWND）
```powershell
& $WIN_CTL windows --app tuka
& $WIN_CTL windows --app msedge
```
后续示例中的 `$WID` 取自输出的 `wid=`，用 `--window` 指定它可避免多窗口歧义。

### 3. 后台感知界面（UI Automation 语义树 + 单窗后台截屏）
- **优先导出语义树**（获取 `@e1`, `@e2`... 控件引用，不激活窗口）：
  ```powershell
  & $WIN_CTL snapshot --window $WID
  & $WIN_CTL snapshot --window $WID --interactive --query "Submit" --bounds
  & $WIN_CTL snapshot --window $WID --interactive --query "Submit" --bounds --diff
  ```
- **后台单窗口截屏**（基于 `PrintWindow(PW_RENDERFULLCONTENT)`，窗口被完全遮挡也能抓图；自动裁掉 DWM 阴影边，默认输出 1x 逻辑像素尺寸，与相对点击坐标 **1:1 对齐**；高分屏需要原始物理像素原图时加 `--retina`）：
  ```powershell
  # 带 @eN 标注框（Set-of-Mark）
  & $WIN_CTL screenshot --window $WID -o $env:TEMP\win.png --annotate

  # 对 GPUI / DirectX 等自绘界面叠加 100px 坐标网格标尺
  & $WIN_CTL screenshot --window $WID -o $env:TEMP\win.png --grid

  # 保留 4K / HiDPI 原始物理像素 PNG（不做 1x 逻辑像素双线性缩放，适合文档配图或字体渲染排查）
  & $WIN_CTL screenshot --window $WID -o $env:TEMP\win_retina.png --retina
  ```

### 4. 执行交互（后台优先，支持操作后顺手截屏验收）
> **PowerShell 提示**：`@eN` 在 PowerShell 中会被解析为数组 Splatting 语法，调用 `click` / `fill` 时务必用单引号包裹（例如 `'@e5'`）。
```powershell
# L1 真后台语义点击（推荐）
& $WIN_CTL click --window $WID '@e5' --wait-ms 250 --screenshot $env:TEMP\after.png

# 已确认 UIA Invoke 无效时，绕过 Invoke 后重试
& $WIN_CTL click --window $WID '@e5' --mode background

# L1 真后台文本填充
& $WIN_CTL fill --window $WID '@e8' "Hello Tuka"

# 快捷键（修饰键组合自动 L3 短时激活并还原前台，单键走 L2 后台）
& $WIN_CTL key --window $WID ctrl+b --wait-ms 250 --screenshot $env:TEMP\after_key.png

# 输入文本（默认 L2，向窗内焦点子窗口投递 WM_CHAR）
& $WIN_CTL type --window $WID "search text"

# 坐标点击（相对窗口左上角的逻辑坐标，依次尝试 L1.5 UIA 命中和 L2 后台 PostMessageW）
& $WIN_CTL click --window $WID 220 180 --wait-ms 300 --screenshot $env:TEMP\after_click.png

# 滚动（方向语义由控制器转换；默认 L2 后台 WM_MOUSEWHEEL，不切前台）
& $WIN_CTL scroll --window $WID 500 300 --direction down --amount 120
```

### 5. 恢复窗口或切换虚拟桌面

```powershell
# 恢复同桌面的最小化、隐藏或离屏窗口
& $WIN_CTL show --window $WID

# 临时切换到其他虚拟桌面，记录输出中的 previousPid
& $WIN_CTL show --window $WID --no-restore-focus
# 完成该窗口的交互后，使用记录的 PID 恢复焦点
& $WIN_CTL restore-focus --pid $previousPid
```

## macOS 和 Windows 紧凑输出

macOS 的 `mac-ctl` 来自本项目 `computer-use/macos/`，Tuka 安装包内已附带二进制。独立构建可在 `computer-use/` 执行 `./install.sh`，然后使用 `./bin/mac-ctl`。

`mac-ctl` 和 `win-ctl` 的 CLI 及 MCP 工具内容均返回紧凑文本，窗口 ID 显示为 `wid=`，控件引用显示为 `@eN`，无需输出格式参数。MCP 使用 JSON-RPC 封装并内联返回截图图片块。Windows 截图输出示例为 `ok screenshot wid=98765 1200x900 logical=800x600 method=printwindow path=shot.png`，其中 `logical=` 给出交互坐标所用的逻辑尺寸。

```bash
"$MAC_CTL" doctor
"$MAC_CTL" windows --app Tuka
"$MAC_CTL" snapshot --window <WID>
"$MAC_CTL" snapshot --window <WID> --interactive     # 仅交互控件
"$MAC_CTL" snapshot --window <WID> --query "Submit"  # 关键词过滤
"$MAC_CTL" snapshot --window <WID> --bounds          # 附带坐标
"$MAC_CTL" snapshot --window <WID> --diff            # 相对上次快照的变化
```

在两个平台上，先获取完整快照，再保持筛选条件一致进行增量读取。`+` / `~` / `-` 分别表示新增 / 修改 / 移除节点。遇到完整快照回退时以完整快照为准，后续点击或输入使用最新的 `@eN` 引用。

## 滚动定位与结果验证

- 先从最新截图或元素边界确定真正的滚动容器（弹窗内列表、侧栏、详情区等）。`rx/ry` 是相对窗口左上角的逻辑点坐标，不是 0～1 比例，也不是 Retina 截图的物理像素；坐标必须落在目标容器内部。
- macOS 和 Windows 均使用 `--direction up|down|left|right --amount 120`（MCP 对应 `direction`、`amount`），表示查看哪边的内容。控制器负责平台符号转换，macOS 发送完整的连续 `began → changed → ended` 手势；正整数 amount 默认 120，整数分段保留余数，小于 6 也有效。
- 不要依据自然滚动或 Mos 设置在调用方取反。旧 `dx/dy` 接口已移除，方向必填；Windows amount 使用滚轮单位（120 为一格，范围 1–32767），macOS 使用像素请求量。不要为自动化更改用户设置或退出滚轮工具。
- `ok scroll` 只表示事件已投递。等待动画/界面更新稳定后，通过同一范围的快照、截图、可见条目或滚动条位置验证结果；未变化时先检查容器命中、边界和方向，确认实际移动后调整操作，再考虑显式激活窗口，不能重复同一无效操作。
- 点击列表条目后，同样要验证选中状态和详情标题，确认详情属于目标条目后再读取字段。

## 安全边界
- 默认禁止操作敏感系统与密码管理应用（Windows 设置 `SystemSettings.exe`、Windows 安全中心 `SecHealthUI.exe`、UAC/凭据弹窗 `CredentialUIBroker` / `consent`、1Password、Bitwarden、KeePassXC 等），且密码输入框值恒脱敏为 `<redacted>`。
- 禁止无目标全屏盲点：每条操作命令必须显式指定 `--window`、`--app`、`--title` 或 `--pid`。

## 作为 MCP Server 接入（Antigravity / MCP 客户端）

`win-ctl` 内置 stdio JSON-RPC 2.0 MCP Server，提供 `win_doctor`、`win_list_windows`、`win_snapshot`、`win_screenshot`、`win_click`、`win_fill`、`win_key`、`win_type`、`win_scroll`、`win_show`、`win_restore_focus`。`win_screenshot` 内联返回 PNG 图像块。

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

## 重新编译（Windows）

```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
```

## macOS 和 Windows 不可见窗口恢复

两平台的 `windows` 均区分 `[minimized]`、`[hidden]`、`[offscreen]`，并列出 `[tray] [no-window]` 应用。对这些目标发送输入前，使用对应平台的 `show --window <WID>`，或对零窗口应用使用 `show --app "应用名"` / `show --pid <pid>`。可用 `--title` 筛选窗口。`show` 默认恢复用户原前台焦点，显式 `--no-restore-focus` 可保留目标焦点。隐藏、最小化、同 Space 或同桌面离屏及托盘目标禁止通过 `--mode activate` 代替恢复。对应 MCP 工具为 `mac_show` / `win_show`。

macOS 后台表格选行通过 AXSelected 并读回验证。`auto` 对可观察状态的复选框/开关验证 AXPress，未变化才使用后台点击。无状态按钮需要在调用后检查界面，避免盲目重复动作。
macOS 15 AppKit 的普通 PID 鼠标点击仍可能抬升窗口，默认拒绝 first-mouse 的自绘视图也可能丢弃点击。
`ok [pid_event]` 只表示投递，不保证动作完成或 Z-order 不变；当前尚未满足通用鼠标投递的零抬窗保证。
不要通过伪造 Command 修饰键、将单击伪装成双击或偷偷激活来绕过这些限制。

## 跨 Space / 跨虚拟桌面与只读任务

- macOS 的 hidden、minimized、offscreen 及其他 Space 窗口均可直接 `snapshot` / `screenshot`，无需 `show` 或切换 Space。
- Windows 当前桌面被遮挡的窗口及 `[other-desktop]` 窗口均可直接 `snapshot` / `screenshot`，无需切换虚拟桌面。`[minimized]` 窗口报告 Win32 最小化边界，若只读返回空内容或占位结果，先 `show` 再读。
- 遇到 `show_failed`、`window_other_space` 或 `window_other_desktop`，但 `snapshot` 已有节点时，禁止连打 `show`，直接读树。
- `--query` 同时尝试中文和英文标识：例如「香港」以及 URL/Header 中的 `hongkong`、`account`，不能仅凭中文 `matched=0` 判断不存在。
- macOS 通过 `[other-space]` / `window_other_space` 标记其他 Space，判定基于前台窗口匹配整个活跃显示器矩形及目标正常坐标。Windows 通过 `[other-desktop]` / `window_other_desktop` 标记其他虚拟桌面。两平台均将当前 Space 或桌面上被遮挡的窗口视为 on-screen。
- macOS `[other-space]` 可后台执行并回读核验 `fill @eN`、单次左键 `click @eN`（表格选行及复选框、开关等有可读状态的控件），以及命中原生 `AXScrollArea` 和对应 `AXScrollBar` 的滚动。
- GPUI 虚拟列表滚动、无状态按钮、坐标点击、右键、双击以及 `key` / `type` 仍返回 `window_other_space`。遇到无法核实的 AX 动作，先回读状态再决定是否重试。Windows 其他虚拟桌面的后台输入仍返回 `window_other_desktop`。
- 确认需切换时，用 `show --window <WID> --no-restore-focus` 一次，记录 `previousPid`，完成本段操作后用 `restore-focus --pid <previousPid>` 归还。daemon 在完成、partial、超时、取消或错误时归还尚未恢复的原前台。显式 `--mode activate` 默认在单次操作后归还焦点；`--no-restore-focus` 保留目标前台。隐藏、最小化、同 Space 或同桌面离屏及托盘目标须先 `show`；恢复后可能发现目标仍在其他 Space 或虚拟桌面。
- 底层 MCP 对应 macOS 的 `mac_show` / `mac_restore_focus` 和 Windows 的 `win_show` / `win_restore_focus`。显示时传 `restoreFocus: false`，归还焦点时将 `previousPid` 传给 `pid`。直接使用底层 CLI/MCP 时，调用方负责最后归还焦点。
