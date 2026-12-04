---
name: win-computer-use
description: Background-first Windows & macOS native desktop computer-use controller (CLI + MCP Server) for inspecting, screenshotting, and interacting with desktop applications without stealing foreground focus whenever possible. Use when verifying desktop app UI, clicking native/GPU app controls, capturing occluded windows (PrintWindow on Windows / ScreenCaptureKit on macOS), or automating desktop GUI workflows.
---

# Desktop Computer-Use (`win-ctl` on Windows / `mac-ctl` on macOS)

原生编译的后台优先桌面控制工具（单二进制，同时支持 **CLI** 与 **MCP Server** 模式），用于对 Windows / macOS 桌面应用进行无打扰（尽量不切前台）的界面检查、截屏与交互操作。

- **Windows（原生 Rust + Win32 / UI Automation）**：
  ```powershell
  $WIN_CTL = "$env:USERPROFILE\.tuka\skills\win-computer-use\bin\win-ctl.exe"
  ```
- **macOS（原生 Swift + AXUIElement / ScreenCaptureKit）**：
  ```bash
  MAC_CTL="/Applications/Tuka.app/Contents/MacOS/mac-ctl"
  ```

## 三层后台优先执行策略

1. **L1 语义后台（首选，`mode: "ax"`）**：Windows 通过 **UI Automation**（`InvokePattern` / `TogglePattern` / `SelectionItemPattern` / `ExpandCollapsePattern` / `ValuePattern`）、macOS 通过 `AXUIElement` 直接操作控件，**完全不切前台、不移动鼠标、窗口被完全遮挡也可点击与输入**（GPUI / AccessKit、Electron、Chromium、Win32 应用均优先尝试 `snapshot`）。
2. **L2 进程/窗口级事件（次选，`mode: "pid_event"`）**：Windows 默认 `auto` 模式下的坐标点击、滚轮滚动、文本输入、单键均通过 `PostMessageW`（`WM_MOUSEMOVE` + `WM_LBUTTONDOWN`/`WM_LBUTTONUP` / `WM_MOUSEWHEEL` / `WM_CHAR` / `WM_KEYDOWN`）定向投递到目标窗口句柄；macOS 默认 `auto` 模式下坐标点击会先尝试按坐标反查 `AXUIElement` 执行真后台 `AXPress`，未命中时再通过 `CGEvent.postToPid` 定向投递，**均不切前台、不抢鼠标**。
3. **L3 短时激活兜底（最后手段，`mode: "activated"`）**：仅当发送全局修饰快捷键（如 `ctrl+b`），或确认 L1/L2 后台模式对某个特殊窗口（如 DirectInput/全屏游戏/极少数自绘控件）无效后，才显式传 `--mode activate` / `mode: "activate"` 短暂激活目标窗口并自动还原鼠标指针与用户原前台窗口（`restoredFocus: true`）。**不要主动默认传 `mode: "activate"`，也不要单轮并行发出多个 `activate` 调用。**

## Windows 标准工作流

### 1. 环境自检
```powershell
& $WIN_CTL doctor --pretty
```
检查 `accessibility`（UI Automation COM）与 `isElevated`（若目标窗口为管理员权限运行，需管理员权限以跨越 UIPI）。

### 2. 定位目标窗口（锁定 `windowId` / HWND）
```powershell
& $WIN_CTL windows --app tuka --pretty
& $WIN_CTL windows --app msedge --pretty
```
后续所有命令优先传 `--window <windowId>`（避免多窗口歧义）。

### 3. 后台感知界面（UI Automation 语义树 + 单窗后台截屏）
- **优先导出语义树**（获取 `@e1`, `@e2`... 控件引用，不激活窗口）：
  ```powershell
  & $WIN_CTL snapshot --window <WID> --pretty
  ```
- **后台单窗口截屏**（基于 `PrintWindow(PW_RENDERFULLCONTENT)`，窗口被完全遮挡也能抓图；自动裁掉 DWM 阴影边，默认输出 1x 逻辑像素尺寸，与相对点击坐标 **1:1 对齐**）：
  ```powershell
  # 带 @eN 标注框（Set-of-Mark）
  & $WIN_CTL screenshot --window <WID> -o $env:TEMP\win.png --annotate

  # 对 GPUI / DirectX 等自绘界面叠加 100px 坐标网格标尺
  & $WIN_CTL screenshot --window <WID> -o $env:TEMP\win.png --grid
  ```

### 4. 执行交互（后台优先，支持操作后顺手截屏验收）
> **PowerShell 提示**：`@eN` 在 PowerShell 中会被解析为数组 Splatting 语法，调用 `click` / `fill` 时务必用单引号包裹（例如 `'@e5'`）。
```powershell
# L1 真后台语义点击（推荐）
& $WIN_CTL click --window <WID> '@e5' --wait-ms 250 --screenshot $env:TEMP\after.png

# L1 真后台文本填充
& $WIN_CTL fill --window <WID> '@e8' "Hello Tuka"

# 快捷键（修饰键组合自动 L3 短时激活并还原前台，单键走 L2 后台）
& $WIN_CTL key --window <WID> ctrl+b --wait-ms 250 --screenshot $env:TEMP\after_key.png

# 输入文本（默认 L2 后台 WM_CHAR；对 GPUI/Electron 可加 --mode activate）
& $WIN_CTL type --window <WID> "search text"

# 坐标点击（相对窗口左上角 1x 逻辑坐标；默认 L2 后台 PostMessageW，不切前台；仅在确认无效时加 --mode activate）
& $WIN_CTL click --window <WID> 220 180 --wait-ms 300 --screenshot $env:TEMP\after_click.png

# 滚动（负 dy 向下滚，正 dy 向上滚；默认 L2 后台 WM_MOUSEWHEEL，不切前台）
& $WIN_CTL scroll --window <WID> 500 300 --dy -400
```

## macOS 紧凑输出

macOS 的 `mac-ctl` 来自本项目 `computer-use/macos/`，Tuka 安装包内已附带二进制。独立构建可在 `computer-use/` 执行 `./install.sh`，然后使用 `./bin/mac-ctl`。

CLI 及 MCP 工具内容统一返回面向 Agent 的紧凑文本，无需输出格式参数。MCP 的 JSON-RPC 协议封装和截图图片块保持不变。

```bash
"$MAC_CTL" doctor
"$MAC_CTL" windows --app Tuka
"$MAC_CTL" snapshot --window <WID>
"$MAC_CTL" snapshot --window <WID> --interactive     # 仅交互控件
"$MAC_CTL" snapshot --window <WID> --query "Submit"  # 关键词过滤
"$MAC_CTL" snapshot --window <WID> --bounds          # 附带坐标
"$MAC_CTL" snapshot --window <WID> --diff            # 相对上次快照的变化
```

先获取完整快照，再保持筛选条件一致进行增量读取。`+` / `~` / `-` 分别表示新增 / 修改 / 移除节点；遇到完整快照回退时以完整快照为准，后续点击或输入必须使用最新的 `@eN` 引用。以上输出与筛选行为仅适用于 macOS。

## 安全边界
- 默认禁止操作敏感系统与密码管理应用（Windows 设置 `SystemSettings.exe`、Windows 安全中心 `SecHealthUI.exe`、UAC/凭据弹窗 `CredentialUIBroker` / `consent`、1Password、Bitwarden、KeePassXC 等），且密码输入框值恒脱敏为 `<redacted>`。
- 禁止无目标全屏盲点：每条操作命令必须显式指定 `--window`、`--app`、`--title` 或 `--pid`。

## 作为 MCP Server 接入（Antigravity / MCP 客户端）

同一二进制内置 stdio JSON-RPC 2.0 MCP Server（支持 `win_doctor`、`win_list_windows`、`win_snapshot`、`win_screenshot`、`win_click`、`win_fill`、`win_key`、`win_type`、`win_scroll`，其中 `win_screenshot` 直接内联返回 PNG 图像块）：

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
