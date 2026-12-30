# 桌面端内置终端

在聊天工作台的顶部选择 **终端**，或按 `Cmd + J`（Windows `Ctrl + J`）展开/收起。按 `Ctrl + Shift + 反引号` 或在新标签页点击「终端」新建终端标签（`Cmd + T` / Windows `Ctrl + T`、`Ctrl + Shift + T` 打开新的右侧边栏标签页）。工作区目录旁的「内置」会在该目录新建标签，原外部终端按钮仍然可用。支持 macOS 14 及以上版本、Windows x64 的自管本机实例，也支持通过 Direct、SSH 转发或 Relay 连接的远程实例。远端需要新版 `tukad`、开启远程终端并授予当前连接实例管理权限。

**终端以当前用户身份运行，工作区只是启动目录，不是沙箱。** macOS 启动用户的登录交互 Shell，默认回退 `/bin/zsh`；Windows 从绝对 PATH 条目查找 `pwsh.exe`，否则使用系统 Windows PowerShell。启动时仅传递白名单环境；Shell 自己的配置和账户权限仍然生效。终端与 Agent 的一次性 `shell` 工具没有共享进程、环境或输入输出。

## 标签与进程

- 标签默认显示 Shell 名称（如 `zsh`），不附加会话编号。Shell 或程序通过 OSC 0 / OSC 2 设置标题时，标签栏会自动更新，包括未选中的标签。清空标题后恢复显示 Shell 名称。
- 左右拖动右侧工作台的左边界调整宽度，松开后将宽度比例保存到本实例的桌面偏好。双击边界恢复默认宽度。
- 同一实例、相同规范化主目录共享标签。切换任务、项目、收起面板或收到托盘后，终端转入后台。远程实例若设置为「立即断开」，关闭窗口时会结束该实例的终端。附加目录启动的标签也属于主目录组。通过「其他终端」查看各组启动目录和状态、关闭后台标签；要操作另一组，请先切回所属项目。
- 切走工作区时正在显示的终端，只要仍在运行，切回后就会重新显示并沿用原进程，不抢走聊天输入框的焦点。手动收起的面板保持收起；加载期间选中的其他标签也不会被终端替换。
- 从托盘或 Dock 重开原窗口时，右侧栏会恢复关窗前的展开或收起状态、宽度、标签顺序和选中项。当前工作区未关闭的终端会重新连接原进程。按 `Cmd + T`（Windows `Ctrl + T`）会选中新标签页，原终端仍在标签栏中，不需要再按 `Cmd + J`。完全退出应用后不恢复这些标签。
- 每个实例最多同时运行 **16 个终端**，可全部用于同一工作区。每个终端最多回滚 5000 行。远程实例的运行名额由连接到该守护进程的客户端共享。
- 桌面端每 30 秒检查一次本机和远程终端。**后台连续空闲 30 分钟**后自动关闭进程并移除标签，保留待输入栏的草稿。当前窗口中正在显示的终端受保护。重新查看、输入、收到终端输出，或前台任务结束，都会重新计时。远程心跳不算输出。
- 启动、重连、使用备用屏幕或检测到前台任务时不自动关闭。Unix 检查终端前台进程组，Windows 检查 Job 中的进程数。Shell 内建命令和共用 Shell 进程组的程序可能无法识别。远程断线另按下文的断线规则处理。
- Shell 自行退出或启动失败时保留末屏，便于查看退出码和报错，不占用运行名额。每个实例的标签达到 32 个后，新建时自动移除最早的已退出或失败标签。「重新打开」启动新进程，不重放旧输入。关闭运行中含前台任务的标签、完全退出或更新重启会结束相应终端及其中运行的程序。不要依赖终端保活已脱离会话的后台服务。
- 终端屏幕、标签、命令和待输入栏不会由 Tuka 作为终端记录落盘。Shell 历史、运行程序自己的日志、手动复制及加入聊天的内容不受此限制。

## 输入与联动

网格聚焦时，`Esc`、`Ctrl+C`、`Ctrl+B`、`Tab` 交给终端；`Shift+PageUp/PageDown/Home/End` 或滚轮查看历史，输入回到底部。双击选词、三击选行，应用接管鼠标时按住 Shift 拖选。macOS 支持 `Cmd+C/V/W/K/A`（复制、粘贴、关闭、清屏、全选）、`Cmd+1..8` / `Cmd+9`（按序号选择终端 / 最后一个终端）、`Cmd+Shift+L` 引用选区、`Option+Left/Right/Backspace` 按词移动/删除与 `Cmd+Left/Right/Backspace` 行编辑；Windows 用 `Ctrl+Shift+C/V/K/A/L` 复制、粘贴、清屏、全选和引用选区。

Windows 在右侧工作区内用 `Ctrl+W` 关闭当前标签页，终端聚焦时也一样，Shell 不再收到 `Ctrl+W`。用 `Ctrl+1`～`Ctrl+8` 选择标签栏中对应位置的标签页，用 `Ctrl+9` 选择最后一个，所有类型的标签页都参与排序。

焦点在右侧工作区内时，`Ctrl+Tab` / `Ctrl+Shift+Tab` 按标签栏顺序向后 / 向前循环切换，包括终端和其他类型的标签页。Windows 也可用 `Ctrl+Shift+]` / `Ctrl+Shift+[`，macOS 也可用 `Cmd+Shift+]` / `Cmd+Shift+[`。`Cmd+T`（Windows `Ctrl+T` / 终端内 `Ctrl+Shift+T`）打开新的右侧边栏标签页。空闲 Shell 关闭时直接关闭，仅在存在活跃前台子进程或备用屏幕时二次确认。

- 选中文本后点「引用到对话」、使用右键菜单或按 `Cmd+Shift+L`（Windows `Ctrl+Shift+L`）。最多 32 KiB，只追加到当前草稿，不提交。发送前请检查敏感信息。
- 已完成且未中断的 Shell 工具卡片和已闭合的 Shell 代码块可以「发送到终端」。右侧工作台会复用当前工作区的活动终端；没有活动终端时，在工作区主目录新建一个 Shell。工具的工作目录仅作提示，不会自动 `cd`。
- **发送只把命令放进可编辑的「待输入」框，不会写入终端。** 焦点留在预览框，按 Enter 换行，按 `Esc` 丢弃。检查目标程序和内容后，点击「粘入当前终端」或按 `Cmd+Enter`（Windows `Ctrl+Enter`）。粘入成功后，焦点从预览框回到终端。
- 普通粘贴和联动都限制为 64 KiB，移除末尾换行，不附加回车。拒绝危险控制字符；多行和 Tab 需要应用启用括号粘贴，多行另需确认。备用屏幕不接受联动粘入。写失败时先检查是否已部分输入，不要盲目重试。**不追加回车不等于程序不会执行输入**，终端无法判断对面是否空闲或正在要求密码。

## 字体与配色

进入 **设置 → 通用与存储 → 外观 → 内置终端**，点击「编辑配置」。首次打开会创建带注释的 `terminal.ghostty`。保存后点击「重新加载」，现有标签会保留进程和输出。配置由本机桌面端读取，适用于本机及远程终端，其他界面的字体和颜色保持原样。

- macOS 默认路径为 `~/Library/Application Support/tuka/terminal.ghostty`。
- Windows 默认路径为 `%APPDATA%\tuka\terminal.ghostty`。
- 设置了 `TUKA_DATA_DIR` 时，文件位于该目录下。

可以直接粘贴 Ghostty 主题文件内容，也可以按名称或绝对路径引用。下面的示例需要本机有对应的两个主题文件，浅色与深色跟随 Tuka 切换。

```ini
font-family = "JetBrains Mono"
font-family = Menlo
font-size = 14.5
theme = light:Catppuccin Latte,dark:Catppuccin Mocha
```

按名称查找时，优先使用配置文件同目录下的 `themes/`，支持原文件名和附加 `.ghostty` 后缀。也会查找 Ghostty 的 `$XDG_CONFIG_HOME/ghostty/themes`（默认 `~/.config/ghostty/themes`）和 `$GHOSTTY_RESOURCES_DIR/themes`。macOS 还会查找 `~/Library/Application Support/com.mitchellh.ghostty/themes` 以及 `/Applications`、`~/Applications` 下 Ghostty.app 的随附主题。Tuka 不打包 Ghostty 主题库，也不会自动导入 Ghostty 主配置。

以下示例可以独立使用。与 `theme` 一起使用时，主文件里的颜色始终优先。颜色可写成 `#RRGGBB` 或 `RRGGBB`，注释放在单独一行。

```ini
foreground = #abb2bf
background = #282c34
cursor-color = #528bff
cursor-text = #282c34
selection-background = #3e4451
selection-foreground = #ffffff
palette = 1=#e06c75
palette = 2=#98c379
palette = 12=#61afef
```

- `font-family` 可重复，按顺序使用已安装或随 Tuka 加载的字体。建议首选等宽字体。找不到时使用 Tuka 的等宽字体。终端会自动查找已安装的 Nerd Font（如 `3270 Nerd Font Mono`）补齐 Yazi 等程序的图标，不必把它设为主字体。若图标仍显示为方框，请确认已安装 Nerd Font 并重启 Tuka。
- `font-size` 支持 6–96 的小数，单位为 GPUI 逻辑像素。显式设置后独立于界面缩放，留空时跟随全局等宽字号。
- `palette` 可设置 0–255 号索引，未指定的索引沿用 libghostty-vt 默认值。在浅色底上，Tuka 会加深使用默认 ANSI 颜色（0–15）且未指定背景的文字，让 PowerShell 命令、参数和斜体补全建议更易辨认。显式设置的调色板颜色、带背景色的文字和 RGB 真彩色保持原样。
- 支持上述 [Ghostty 外观配置项](https://ghostty.org/docs/config/reference)。其他选项会被忽略，包括命令、快捷键和 `config-file`。重新加载遇到无效颜色、字号或找不到主题时，设置页会显示原因并保留上次生效的配置。清空文件后重新加载即可恢复默认值。

## 终端展示与图片

桌面使用 libghostty-vt 1.1.0 解析本机和远端输出，GPUI 负责绘制。启动时统一设置 `TERM_PROGRAM=ghostty`、`TERM=xterm-256color`、`COLORTERM=truecolor`。直接运行 `codex` 即可使用支持 Kitty Graphics 的画面。若图片变为字符色块，先检查 Shell 配置是否改写环境变量，以及 tmux、screen、Zellij 等中间层是否透传 APC。

支持 Kitty 直传分块 PNG、多图、同图多位置、源矩形裁剪、图层、滚动、替换、删除和 Yazi 图片预览使用的 Unicode 虚拟占位符。同步输出超时 150 ms 后恢复绘制。PNG 上限 4 MiB，每边不超过 4096 像素，总计不超过 2,097,152 像素。每会话给 Ghostty 的图像存储预算为 16 MiB，每帧最多绘制 1024 个位置。禁用文件、临时文件、共享内存加载和 OSC 52 剪贴板访问。首版不保证原生动画或相对位置。

## 远程连接

远端在工作区目录启动进程。Windows 实例必须把同一发行包的 `conpty.dll` 和 `OpenConsole.exe` 放在 `tukad.exe` 旁。若组件缺失，启动远程终端会提示修复。macOS 和 Linux 远端使用系统 PTY。桌面端负责解析、协议应答和渲染，服务端只管理进程与字节流。

- 意外断线后，从服务端检测到当前连接脱离起保留运行中的进程 **30 分钟**。重新连接会取消回收。首次挂载和正常退出后的尾部读取窗口各为 90 秒。显式关闭、禁用远程终端、守护进程退出会结束会话。
- 每个会话按需分配 64 KiB 数据块，最多保留 **8 MiB** 输出。超过容量时覆盖最早的数据，进程可以继续运行。已退出会话合计最多保留 32 MiB。重连期间无法输入，恢复后先核对画面与任务进度，尤其不要直接重发未确认的命令。
- 完整续传保留原屏幕、模式和正在接收的图片。出现缺口时会提示历史省略，清空旧屏幕，从可解析的边界静默重放尾部。部分 TUI 需要应用自行重绘。再次确认括号粘贴模式前，禁止联动粘入待输入命令。

### 终端协议 V2

`capabilities` 同时检查 `features.remoteTerminalV2`、`features.remoteTerminal` 和 `permissions.useTerminal`。在原有鉴权、实例标识和启动标识检查之外，创建、流、输入、缩放与关闭请求都带 `X-Terminal-Protocol: 2`。不兼容返回 426，Windows 运行库缺失返回 424。流响应带 `X-Terminal-Replay-End` 和 `X-Terminal-Generation`，输入携带同代次及 `X-Terminal-Seq`。旧代次写入返回 412，同代次只重试相同序号的原始字节。

- 启动中的 PTY 和已注册的 PTY 共用 16 个名额。目录复核、启动进程和回滚排空不占用终端池锁。服务端在注册前再次检查请求取消和启停代次，禁用后立即重启也不会接纳旧启动结果。客户端没收到创建结果时，仍应先核对列表，不能假定服务端没有创建。
- 桌面端按批等待确认。服务端只记最近一次完整写入的带序号请求的代次、序号和内容摘要，不保存原文。新代次首个序号不必是 1；同代次可重试最后一个序号且字节必须完全相同，或提交下一个连续序号。复用序号但内容不同、跳号或重试更早的序号均返回 `409 invalid_sequence`。兼容未带序号的 V2 写入，但不提供去重保证，不要自动重试。

流仍以类型 u8、结束偏移 u64、负载长度 u32 组成 13 字节大端帧头。普通输出按绝对字节偏移续传，单帧最多 64 KiB。在首次缺口 Reset 帧中，偏移指向缓冲起点，负载是两个大端 u64，分别表示新输入代次和重放终点。跳过截断的 UTF-8、控制串或图片时，后续 Reset 用空负载推进临时偏移，单字节 `01` 表示已到安全边界。只有安全边界或完整输出帧才提交偏移。退出重放始终只读。

## 开发与验证

会话由 `MainWindowHost` 持有。`src/terminal` 负责平台 PTY、模拟器与后台线程，`src/ui/terminal` 负责可见画面和输入，`src/ui/app_shell/terminals.rs` 负责工作区和草稿路由。Windows 以随包 ConPTY 和创建时 Job 属性约束进程树；macOS 使用 portable-pty 和独立 fd，避免写端析构自动发送换行。模拟器拒绝 OSC 52。新增依赖的[许可告知](../src/terminal/LICENSES.txt)编入二进制，可用 `tuka --terminal-licenses` 输出。未引入其他 GPUI、WebView 或 Zed 实现。

Ghostty 的脏行状态只消费一次。每个模拟器保留最新的不可变行快照，每个可见视图按行复用文本分段；块光标变化时重做相应分段。颜色、字体、缩放、输入法和图片放置仍按当前窗口和当前帧绘制，辅助功能读取同一份快照。取帧失败先保留上一帧，再全量读取；不持续重试损坏的快照。

隐藏面板仅撤销绘制订阅，不暂停解析、协议应答或标题更新。最后一个视图卸载后在后台释放可重建的网格与图片副本，重挂时重建最新可见区；历史、进程和退出末屏仍在。SDK 图片借用数据在锁内复制，GPUI 像素格式在锁外转换。同图多位置只算一份，最后一个视图不再使用时才释放纹理。

每个视图最多有一次待处理的渲染通知，容量为 1 的订阅保留期间到来的最后一次唤醒。Unix 端读写线程等待 PTY 和同一条退出管道，进程对象释放时关闭管道写端，唤醒两端并排空已可读的尾部数据。代价是每个运行中的 PTY 多用两个 fd。控制线程仍检查进程退出、前台任务和同步输出截止时间；不是零唤醒。

构建依赖 Python 3 和 curl。`desktop/terminal_libs.py` 校验固定版本 SDK 的 SHA-256 后解包。离线构建可用 `TUKA_TERMINAL_ARCHIVES` 指向已缓存的归档目录。Windows 桌面应用另需同目录的 `ghostty-vt.dll`。可从仓库根目录运行 `python3 scripts/bundle-tukad-windows.py` 构建独立服务端包，产物在 `desktop/target/tukad-windows-x64.zip`。

自动化入口和范围见[桌面测试](desktop-app-testing.md)。仅在 Mac mini 上复测时，从仓库根目录执行：

```sh
python3 scripts/test-desktop.py regression --platform macos --suite unit terminal terminal-pty
```

- `unit` 中的 `macos_system_tui_and_repl` 使用临时 HOME、固定样本和系统自带的 Vim、less、bc，检查首末行跳转、备用屏幕恢复与交互计算。`close_reaps_hup_ignoring_foreground_job` 将忽略 SIGHUP 的程序设为 PTY 独立前台进程组，关闭标签后同时检查会话状态和进程是否消失。这些测试走真实 PTY 与模拟器，不验证屏幕显示。
- `terminal` 分别测试真实 PTY 的吞吐与回响、离线工作台的可见输出和交互。原生回响计时止于网格出现应答；macOS `terminal-pty` 另测按键到对应应答帧完成 canvas 绘制的耗时，两者都不是物理上屏延迟。工作台长稳测试不能替代终端反复开关的资源检查。

人工验收请使用专用账户与临时项目，不连接生产实例；分别记录真实登录配置、中文输入法候选框与取消、Emoji、明暗主题和 DPI、Vim/less/tmux/REPL 的实际键鼠操作、文件拖放、托盘销毁重挂、零窗口退出取消、多窗口状态和资源回落。不要为测试实际安装更新。
