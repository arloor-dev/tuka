# 桌面端本机终端

在聊天工作台的顶部选择 **终端**，或按 `Cmd + J`（Windows `Ctrl + J`）展开/收起。按 `Ctrl + Shift + 反引号` 或在新标签页点击「终端」新建终端标签（`Cmd + T` / Windows `Ctrl + T`、`Ctrl + Shift + T` 打开新的右侧边栏标签页）。工作区目录旁的「内置」会在该目录新建标签，原外部终端按钮仍然可用。仅支持 Tuka 自管的 macOS / Windows 本机实例；外部 daemon（包括回环地址）、Direct、SSH 和 Relay 不能启动内置终端。加载失败时先刷新工作区。

**终端以当前用户身份运行，工作区只是启动目录，不是沙箱。** macOS 启动用户的登录交互 Shell，默认回退 `/bin/zsh`；Windows 从绝对 PATH 条目查找 `pwsh.exe`，否则使用系统 Windows PowerShell。启动时仅传递白名单环境；Shell 自己的配置和账户权限仍然生效。终端与 Agent 的一次性 `shell` 工具没有共享进程、环境或输入输出。

## 标签与进程

- 拖动顶部边界改变高度；最大化保留侧栏与导航。普通高度比例保存在本实例的桌面偏好中。
- 同一实例、相同规范化主目录共享标签。切换任务、项目、收起面板或收到托盘不会结束进程。附加目录启动的标签也属于主目录组。通过「其他终端」查看各组启动目录和状态、关闭后台标签；要操作另一组，请先切回所属项目。
- 切走工作区时正在显示的终端，切回后会重新显示并沿用原进程，不抢走聊天输入框的焦点。手动收起的面板保持收起；加载期间选中的其他标签也不会被终端替换。
- 从托盘或 Dock 重开原窗口时，右侧栏会恢复关窗前的展开或收起状态、宽度、标签顺序和选中项。当前工作区未关闭的终端会重新连接原进程。按 `Cmd + T`（Windows `Ctrl + T`）会选中新标签页，原终端仍在标签栏中，不需要再按 `Cmd + J`。完全退出应用后不恢复这些标签。
- 单工作区最多 8 个运行中标签，全局最多 16 个运行中终端，每个最多回滚 5000 行。退出的标签保留末屏且不占用运行名额（同一工作区达 8 个标签或全局达 32 个标签时，自动淘汰最早的已退出标签）。「重新打开」启动新进程，不重放旧输入。关闭运行中含前台任务的标签、完全退出或更新重启会结束相应终端及其中运行的程序。不要依赖终端保活已脱离会话的后台服务。
- 终端屏幕、标签、命令和待输入栏不会由 Tuka 作为终端记录落盘。Shell 历史、运行程序自己的日志、手动复制及加入聊天的内容不受此限制。

## 输入与联动

网格聚焦时，`Esc`、`Ctrl+C`、`Ctrl+B`、`Tab` 交给终端；`Shift+PageUp/PageDown/Home/End` 或滚轮查看历史，输入回到底部。双击选词、三击选行，应用接管鼠标时按住 Shift 拖选。macOS 支持 `Cmd+C/V/W/K/A`（复制、粘贴、关闭、清屏、全选）、`Cmd+1..8` / `Cmd+9`（末标签） / `Cmd+Shift+[/]` / `Ctrl+Tab` 切换标签、`Cmd+Shift+L` 引用选区、`Option+Left/Right/Backspace` 按词移动/删除与 `Cmd+Left/Right/Backspace` 行编辑；Windows 支持 `Ctrl+Shift+C/V/W/K/A/L` 与 `Ctrl+Tab` 切换标签；`Cmd+T`（Windows `Ctrl+T` / 终端内 `Ctrl+Shift+T`）打开新的右侧边栏标签页。空闲 Shell 关闭时直接关闭，仅在存在活跃前台子进程或备用屏幕时二次确认。

- 选中文本后点「引用到对话」、使用右键菜单或按 `Cmd+Shift+L`（Windows `Ctrl+Shift+L`）。最多 32 KiB，只追加到当前草稿，不提交。发送前请检查敏感信息。
- 已结束的 Shell 工具卡片和已闭合的 Shell 代码块可以「发送到终端」。仅打开可编辑预览，不启动 Shell，也不写入。工具的工作目录是提示，不会自动 `cd`。在标签条选择目标；没有标签时先新建。检查目标程序后再按「粘入当前终端」或 `Cmd+Enter`（Windows `Ctrl+Enter`），按 `Esc` 丢弃。编辑器里的 Enter 只是换行。
- 普通粘贴和联动都限制为 64 KiB，移除末尾换行，不附加回车。拒绝危险控制字符；多行和 Tab 需要应用启用括号粘贴，多行另需确认。备用屏幕不接受联动粘入。写失败时先检查是否已部分输入，不要盲目重试。**不追加回车不等于程序不会执行输入**，终端无法判断对面是否空闲或正在要求密码。

## 在 macOS 内置终端看 Codex 年度回顾

Codex CLI 0.180.0 的年度回顾按终端名称选用绘图方式。默认的 `TERM_PROGRAM=Tuka` 会走字符色块；要使用像素画面，退出当前 Codex，在本机终端直接运行（不要经过 tmux、screen 或 Zellij）：

```sh
TERM_PROGRAM=ghostty codex
```

在 `/usage` 中回放年度回顾。这个环境变量只对本次进程及其子进程生效，不要全局 `export`。画面按终端宽高比居中，窄面板上下仍会留空。

内置终端只实现本场景需要的 Kitty 图形子集：单个光标定位的直传 PNG（`a=T,f=100,C=1,c=…,r=…`），支持分块、负层级字幕、整帧替换及删除。不支持文件路径、共享内存或虚拟占位符，不代表完整 Ghostty 兼容。单帧 PNG 上限 4 MiB、解码上限 2,097,152 像素；不写入终端历史。

## 开发与验证

会话由 `MainWindowHost` 持有。`src/terminal` 负责平台 PTY、模拟器与后台线程，`src/ui/terminal` 负责可见画面和输入，`src/ui/app_shell/terminals.rs` 负责工作区和草稿路由。Windows 以 ConPTY + 创建时 Job 属性约束进程树；macOS 使用 portable-pty 和独立 fd，避免写端析构自动发送换行。模拟器拒绝 OSC 52。新增依赖的[许可告知](../src/terminal/LICENSES.txt)编入二进制，可用 `tuka --terminal-licenses` 输出。未引入其他 GPUI、WebView 或 Zed 实现。

自动化入口和范围见[桌面测试](desktop-app-testing.md)。仅在 Mac mini 上复测时，从仓库根目录执行：

```sh
python3 scripts/test-desktop.py regression --platform macos --suite unit terminal
```

- `unit` 中的 `macos_system_tui_and_repl` 使用临时 HOME、固定样本和系统自带的 Vim、less、bc，检查首末行跳转、备用屏幕恢复与交互计算。`close_reaps_hup_ignoring_foreground_job` 将忽略 SIGHUP 的程序设为 PTY 独立前台进程组，关闭标签后同时检查会话状态和进程是否消失。这些测试走真实 PTY 与模拟器，不验证屏幕显示。
- `terminal` 分别测试真实 PTY 的吞吐与回响、离线工作台的可见输出和交互。回响计时止于网格出现应答，不是按键到屏幕的延迟。可见输出直接注入模拟器，不启动用户 Shell。工作台长稳测试也不能替代终端反复开关的资源检查。

人工验收请使用专用账户与临时项目，不连接生产实例；分别记录真实登录配置、中文输入法候选框与取消、Emoji、明暗主题和 DPI、Vim/less/tmux/REPL 的实际键鼠操作、文件拖放、托盘销毁重挂、零窗口退出取消、多窗口状态和资源回落。不要为测试实际安装更新。
