# 桌面端测试规范

从仓库根目录运行 [`scripts/test-desktop.py`](../../scripts/test-desktop.py)。默认控制端只打包、编排、收报告，不启动桌面程序，同时发给 `ssh macmini` 和 `ssh windows`，**同一台测试机内串行**。任何 macOS UI、桌面回归或性能测试都只在 macmini 运行。不得为通过测试而改断言、降门槛、混入失焦样本或连接真实用户工作台。

## 先选测试范围

```sh
# 不联网、不开窗：检查 Python 测试框架和实际矩阵
python3 -m unittest discover -s scripts/desktop_tests -v
python3 scripts/test-desktop.py full --dry-run

# 快速检查 / 定向重测 / 完整功能回归
python3 scripts/test-desktop.py smoke
python3 scripts/test-desktop.py regression --suite selection table quote
python3 scripts/test-desktop.py regression --platform windows --suite driver gallery accessibility
python3 scripts/test-desktop.py regression --platform macos --suite accessibility
python3 scripts/test-desktop.py regression

# 快速检查采样链路，不能据此给性能结论
python3 scripts/test-desktop.py performance --quick --scenes S3 idle
# 正式比较工作区和本地已提交版本；HEAD 可替换成受信任的 tag 或 commit
python3 scripts/test-desktop.py performance --baseline HEAD
python3 scripts/test-desktop.py soak
python3 scripts/test-desktop.py full --platform all --baseline HEAD
```

- 日常改动先跑 `smoke`（Debug 交互含负例 + Release 工作台含最终锚点），再按下表重测受影响模块。`--platform macos|windows|all` 适用于所有级别。单平台或选跑只代表所选范围。
- GPUI、Kit、字体、布局或渲染器升级至少跑 `regression`；涉及滚动、输入延迟或重绘再跑 `performance`，涉及图片缓存、窗口生命周期再跑 `soak`。`full` 包含全部回归、正式性能和两版长稳，不允许缩时或裁剪。为完整双端矩阵预留约两小时，首次编译和环境重试另计。
- `performance`、`full` 默认基线为 `HEAD`。如果桌面构建输入没有未提交变化，这相当于 **A/A 自检**，不是升级前后比较；验证已提交改动须显式指定旧提交。`soak` 默认只测工作区，加 `--baseline REF` 测两版。

### Mac mini 本机直跑与真实终端

仅在已获准使用前台和测试剪贴板、控制端本身就是测试用 Mac mini 时，显式指定 `--platform macos --local-macmini` 跳过 SSH。实际执行会检查机型，仍走独立的归档、工作目录、测试锁和 `caffeinate -diu` worker。以下命令串行执行：

```sh
python3 scripts/test-desktop.py regression --platform macos --local-macmini --suite unit terminal terminal-pty --dry-run
python3 scripts/test-desktop.py regression --platform macos --local-macmini --suite unit terminal terminal-pty
python3 scripts/test-desktop.py regression --platform macos --local-macmini --suite accessibility --baseline defb10b
```

`terminal-pty` 是 macOS 候选版显式选跑项，不改变默认回归或 `full`。`pty-input` 在离线工作台用 GPUI 事件和固定原始字节记录器检查真实 PTY；`pty-window`、`pty-tray` 分别从有窗口和零窗口状态退出。夹具使用临时 HOME、独立数据目录和状态栏项，覆盖测试剪贴板，不加载用户 Shell 配置。多行粘贴和退出确认结果受控注入，不代替原生弹窗、托盘菜单、系统拼音候选窗和人工视觉检查。`terminal` 的双渲染器模拟回放、终端 AX、独立 `accessibility` 的全局 AX 分开判定；后者可单独指定基线。以上均不测终端长稳或端到端显示延迟。

### 终端专项的计量边界

以下数据保留在 `results/` 下对应的日志和 `report.json` 中，各项分位数均按 P50/P95/P99 的顺序输出：

- `terminal-native`：100 次真实 PTY 创建/关闭，前 30 次沿用原来的网格应答统计。`terminal-profile` 在 96×20 和 200×60 下分别预热 50 次，再取 1000 次快照，报告纳秒和转换格数总和。固定光标单行更新平均只允许转换 1–2 行，无变化必须为 0 格。`terminal-contention` 是工作线程模拟竞争，不是 UI 等锁。
- `terminal-virtual`、`terminal-legacy`：`terminal-hidden` 验证切走工作区后输出未驱动网格刷新，返回后检查最新标记。`TUKA_BENCH_TERMINAL_IMAGES=1` 注入 1000 次固定 PNG 替换；`terminal-ui` 统计每次 GPUI 按键派发期间读取模式、编码、回底的累计等锁微秒数，另核对实际入队字节。之后独立统计 10 万行彩色输出的耗时、网格/工作台/时间线渲染数、重建的文本段总数和 canvas 绘制纳秒数；不是逐张图片都要绘制。
- `pty-input`：200 个 `Ctrl+G` 逐个等唯一 ACK，原始模式禁止本地回显。`terminal-input-paint` 从 GPUI 派发到应答对应的 canvas 绘制完成，单位微秒。失焦、不可见或标记缺失不计成功。没有测操作系统接收按键前的时间，也没有测 GPU 提交后的物理上屏。
- 独立运行 Release 测试二进制的 `terminal_idle_population --ignored --nocapture`，按 `terminal-idle` 标记分别采样 1/4/16 个无订阅的静置 PTY 及全部关闭后的进程。macOS 可按测试 PID 采集 `proc_pid_rusage` 的 CPU、`ri_interrupt_wkups` 增量及 `proc_pidinfo` 的线程数和 fd 数；不把 footprint 当作 GPU 或 Dirty 内存。
- 远程专项不纳入默认离线回放。仅在隔离 Unix 测试机上使用临时 HOME、绝对路径 `TUKA_DAEMON_BIN` 和配套的 Release 测试二进制，分别执行 `real_remote_terminal_round_trip --nocapture` 和 `real_remote_terminal_latency --ignored --nocapture`。后者经回环代理对两个方向的每次读取各注入半程延迟，设定 RTT 为 0/80/150 ms，记录 8 个独立提交的队列采样峰值、各自入队到确认及到网格回显的微秒数，并检查顺序和重复。它不是公网、普通按键合批或物理上屏测量。未提供守护进程时普通往返用例会跳过，不能算通过。

`terminal` 只测候选版。专项 A/B 应单独保存只有仪表的旧版本及候选版，先做 A/A，再在同一台机器、相同显示和辅助功能条件下交替运行至少 5 对；记录每轮和中位数。缺少探针的数据不可比较，不补零。不要混入失焦样本，也不要把 `performance --baseline` 的通用工作台结果当成终端专项结果。

## 环境与隔离

1. 控制端需要 Python 3.9+、Git 和可免交互连接指定测试机的 OpenSSH（含 SCP）。远端需有 `tar`、原生 Rust/Cargo、平台编译工具链和已缓存的依赖。在测试机可信的 `desktop/` 目录预先执行 `cargo fetch --locked`，基线也必须可离线构建。脚本不自动安装软件、改系统设置、切 Git 分支或发布构建。
2. macmini 使用 `python3`、`~/.cargo/bin/cargo`、Swift、`caffeinate` 和已登录解锁的图形会话。Windows 使用 PowerShell 7 作为 SSH shell，`python.exe`、用户 Cargo、MSVC、Windows PowerShell 和任务计划服务。SSH 的 Session 0 不能代表交互桌面；入口用当前账号注册 `Interactive`、`Limited` 的一次性任务，结束后注销。不要保持远程桌面锁屏、切换显示器或抢占焦点；先停止其他构建、性能跟踪和 UI 测试。合成复制操作可能改变测试机剪贴板。
3. 工作区快照来自 Git 列出的桌面构建输入（含未忽略、未跟踪的 Rust 源码和指定图标资源）；基线用本地 Git commit 的 `git archive`。仅传源码、清单、锁文件、资源和测试脚本，不传 `.git`、本机 `target`、凭据、真实会话或附件。只运行信任的代码：Cargo 构建脚本和测试具有测试机当前用户权限，目录隔离不是安全沙箱。
4. 远端 `tuka-desktop-tests/<run-id>/` 中分开解包，按机加锁，共用该测试工具专属 Cargo 依赖缓存。每个构建都使用 `--locked --offline`；切换版本前刷新源文件时间，切换特性前复制产物并记录 SHA-256。每个回放使用独立临时目录，清除继承的测试开关，未开启的存在型开关不能写成 `0`。不启动 `tukad`，不安装或覆盖应用，不给正式窗口启用 Driver。

### macOS 全程保持唤醒

统一入口在 **macmini 上**使用 `/usr/bin/caffeinate -diu` 启动整个 Python 测试进程。构建、回放间隔、性能采样和长稳测试都在同一段防休眠期间，随进程退出自动释放，不设固定超时或常驻后台任务。它防止系统和显示器因空闲休眠，不能解锁已锁定的会话，也不替代焦点检查。

手工排障也要在 macmini 上保持唤醒。单条命令加 `caffeinate -diu` 前缀；连续执行多条命令时，在 `ssh macmini` 会话内运行 `caffeinate -diu /bin/zsh -l`，完成后用 `exit` 退出该子 Shell。可从另一条 SSH 连接执行 `pmset -g assertions`，按测试进程 PID 核对 `PreventUserIdleSystemSleep` 和 `PreventUserIdleDisplaySleep`，不要误把其他任务的防休眠状态算作本次测试。

## 功能矩阵

`regression --suite` 后可写多个模块，不传时执行默认离线用例。场景和成功标记统一维护在 [`suites.py`](../../scripts/desktop_tests/suites.py)。

显式指定 `--suite session-runs async-client` 时，控制机启动[临时 Rust 服务](../../scripts/desktop_tests/session_runs.py)，通过隔离的端口和授权文件交接给原生客户端。Windows 在测试机分配独立的回环端口，避开系统保留范围，Android 继续使用原端口。两个用例分别检查队列编辑和后台任务卡片的输出、停止与终态。单跑可以只指定其中一个。相关流程见[共享队列](../../docs/session-run-controller.md)和[后台任务](../../docs/async-tasks.md)。

| 模块 | 构建及关键断言 |
|---|---|
| `build` | `check --all-targets --features timeline-bench`、普通/无默认特性 Release、拒绝 `--ui-driver`、单独执行离线 `streaming_cpu_probe`。不执行依赖配对服务的 ignored 测试。 |
| `unit` | 默认、`timeline-bench`、`--no-default-features` 三组 Rust 单测，记录通过和忽略数量。 |
| `driver` | Debug `ui-driver` + `--ui-driver` + `GPUI_KIT_DRIVER=stdin`。按窗口 ID 和夹具内容绑定两窗；搜索、键盘/鼠标提问、中文补充、校验、复制、主题、灯箱、跨窗隔离，以及未启用、错误命令、超时负例。 |
| `selection` | S6 `panes`、`1`、`edges`：主/子区域隔离、跨屏 300 块、边缘拖选及释放停滚。 |
| `table` / `highlight` | S11 表格命中、换行、选择、复制、引用；S7 两千行异步高亮、锚点及原文复制。 |
| `quote` / `stream` | S6 工作台：引用、草稿、焦点、撤销；离屏追加、历史锚点、尾部跟随。 |
| `workspace` | S6 滚动、滚动条、跳转、输入框、缩放、会话，必须同时验证 `follow=true` 和 `follow=false`。 |
| `logs` | S6 离线打开前台命令，向长命令、标准输出和标准错误派发滚动事件，再切换到短命令与单行标准错误。检查三块内容随窗口高度和内容长度调整且无外层滚动、上下边界不带动其他卡片、连续触控板手势无点击切换日志、日志跟随暂停与恢复，以及鼠标滚轮滚动。前台和后台命令共用日志视图。 |
| `terminal` | 仅候选版。S6 工作台的 `TUKA_BENCH_VERIFY=terminal` 分别覆盖 virtual 和 legacy，校验预览、目标切换拒绝、焦点与控制键、引用、粘入字节和清理。macOS 另断言面板、网格与按钮 AX 节点，Windows 在夹具 PID 下通过 UIA 检查前台、网格焦点和控件。另跑 Release `terminal_native_stress`、隐藏输出、图片和 10 万行彩色输出，见上方专项计量边界与[本机终端](native-terminal.md)。 |
| `gallery` | Debug 合成小图开关、翻页、关闭 30 次，在 0/5/15/30 次及静置后抓取进程内存。不是大图下载或解码压力测试。 |
| `accessibility` | macOS 验证 S6 Release 工作台自身 AX 树、挂载节点和三类复制回调。Windows 从夹具 PID 的两个窗口中定位实际前台窗口，用 UIA 聚焦“提问”，确认键盘焦点后执行 Invoke，验证 Alpha、Beta 两个选项。 |
| `isolation` | 三次在独立临时目录预置同 PID 的 `tuka-replay-<PID>/settings.json`，验证工作台通过、标记未被改写且未创建额外回放目录。 |

Release 功能回放必须**退出码为 0 且命中场景专属成功标记**。AX 因失焦退出 2 属环境无效，最多尝试三次；节点缺失、panic、超时等按失败处理。Driver 的合成选择器不等于平台辅助功能 ID。S10 读取本地事件，不纳入远程框架；S11 只用于表格断言。

## 性能与长稳判定

- 两版均为 `timeline-bench` Release、`virtual`、完整离线工作台、各自独立进程。不是 [`bench-timeline.py --renderer both`](../../scripts/bench-timeline.py) 的单版本渲染器对照。macOS 性能采样经临时 `.app` 和 LaunchServices 启动，按唯一可执行路径查实际 PID；验收依赖回放输出和采样，不以 `open` 退出码代表应用通过。记录实际 AX 状态，不能和 AX 关闭的历史结果直接合并。
- 正式场景 `S1 S3 S5 S6 S7 S8 idle`，可用 `performance --scenes S3 idle` 定向测。每场 5 对，按轮 AB/BA 交替，预热和静置各 5 秒、滚动 40 秒、停滚 5 秒。`idle` 单独用聚焦输入框的 S3，停滚观察 15 秒；`idle` 数值是 2–5 秒过渡期，`cpu_5_15` 是稳态。`--quick` 只有 1 对，滚动 4 秒，报告标注 `diagnostic`，不做正式预算判定。
- 同场景所有有效样本的逻辑尺寸、turns、显示模式和 AX 状态必须一致。隐藏、失焦超过 50 ms、停滚焦点异常或显示条件不一致时整对作废，保留原始记录，最多尝试三对补足该轮。缺数、崩溃、超时、真卡顿和超预算不能靠重试洗掉。Windows 显示模式读取主屏，测试窗口应留在主屏。
- 正式门禁用中位数：距离偏差 ≤2%；绘制 P95 ≤8.33 ms、P99 ≤16.67 ms；长滚 S3/S5（含 `idle` 的 S3）CPU ≤30% 单核；稳态 CPU ≤0.5% 且较基线增加 ≤0.2 个百分点。滚动 CPU、首帧、绘制 P95/P99、输入 P95 任一恶化超过 10% 也失败。任一有效轮绘制间隔 ≥500 ms 失败，包括短测和长稳。绘制 FPS 不是显示器呈现 FPS，首帧不含守护进程启动。
- `soak` 每版一次 600 秒，每 10 秒切换 S4/S8，要求 60 个缓存检查点和逐分钟数据。macOS 看 `phys_footprint`，Windows 分开记录 RSS、私有工作集和 GPU 专用/共享字节；另看图片缓存和累计加载次数。按分钟检查平台值、持续增长和切换后能否回落。**没有设未经校准的泄漏阈值**；通过表示回放完整、计量有效且未触发停顿门禁，不等于排除泄漏。详细场景和历史结果见[性能记录](../../docs/desktop-timeline-performance.md)。

## 证据与故障定位

本机生成 `desktop/target/desktop-tests/<UTC 时间戳-随机串>/`，无需提交。`config.json` 为快照信息和执行矩阵，`index.json` 列平台状态。每个平台下有传输日志 `transport.log` 和 `results/`：先看 `summary.md`、`report.json`，再查 `worker.log`、构建与回放日志。性能 `<场景>-<轮次>-<尝试>-<版本>.json` 保存原始样本，`<场景>-attempts.json` 记录顺序和排除原因。用测试机、提交、脏状态、二进制哈希、显示条件、有效轮数、中位和最差值描述结论；不要只摘最佳轮。

命令失败返回非零，包括传输/构建错误、环境无效、断言和门禁失败。已回收完整报告后仅清理本次远端目录，保留 Cargo 缓存。Ctrl-C 请求停止本次进程树；断网或强杀时检查报告中的远端路径和 Windows `TukaDesktopTest-<run-id>`，按本次 ID 核对，禁止按名称批量结束其他 Tuka 实例。锁屏先人工解锁，不得绕过登录；依赖缺失在测试机补齐，不静默改用联网构建。

## 必须单独验收的项目

- 固定显示器、缩放、主题和窗口大小，人工对照浅/深色、中文字体、代码/表格、选区、灯箱及高 DPI 截图；当前没有自动像素基线。
- 验证真实 IME 候选/组合输入、剪贴板、系统读屏器、托盘销毁与恢复、外接屏睡眠唤醒、多实例通知。使用专门测试数据，避免截入个人信息。
- macOS 菜单栏：用隔离实例分别覆盖普通桌面、自身全屏、另一个应用原生全屏（测试实例在后台或已收起）。展开菜单栏后，左击和右击图标都应在当前空间显示菜单；用实际点击或 AX 命中验证「显示 Tuka 主窗口」和「打开实例 → 本机」。仅收到 `NSMenuDidBeginTrackingNotification` 不算通过，菜单窗口可能仍在另一个空间。取消菜单不应切换空间，关闭后不应残留悬浮面板。
- 真实服务、安装更新与回滚另行授权、独立记录。上述人工项未执行时明确标为未覆盖，不能从 `full` 推断整机体验通过。

### Windows 原生通知

普通 `cargo test --locked --bin tuka` 不发系统通知。`notifications::windows::tests` 有两项仅限交互桌面的 ignored 验证，需在 `ssh windows` 的已登录桌面串行运行。只使用独立测试用户、临时 `TUKA_DATA_DIR` 和离线夹具，不能向日常工作台发送测试数据。

1. 在隔离目录用 `cargo test --locked --bin tuka --no-run --message-format=json` 找到测试二进制，复制为 `tuka.exe`，旁置 `desktop/assets/notification.png` 的副本 `notification.png`。用临时 Inno 配置注册 **`Arloor.Tuka.Test`**，另设安装 GUID、安装目录、开始菜单组和卸载名称。不要用生产安装器覆盖真实客户端。检查新装、覆盖安装和最后卸载后的快捷方式、HKCU 注册项与图标。正式版为 `Arloor.Tuka`，调试版为 `Arloor.Tuka.Dev`。
2. 在交互桌面执行 `tuka.exe --ignored interactive_zero_window_toast_click --nocapture`，18 秒内点击测试横幅。只有 GPUI 收到目标才通过。另起进程运行 `tuka.exe --ignored interactive_toast_history --nocapture`，保持不点击，分别记录提交后约 1 秒、13 秒与主动撤回后的 `history`。测试退出码不是历史留存断言；系统 API 返回、通知中心可见、历史点击有效是三件事。
3. 在有受控服务的完整安装版中，分别验证当前会话、别的会话、设置页、遮挡聊天的弹窗、最小化、托盘零窗口。仅正在阅读时抑制成功，失败与提问仍通知。前台抑制、禁用结果、回答及删除都不能留下失效问题。测试默认声音、静音、系统禁用和勿扰模式；隐藏预览后检查标题、正文与历史无敏感内容。
4. 对同名会话的两个实例分别检查点击导航、草稿附件恢复与旧通知失效。重复关窗、点击和重开 20 次，服务端每个远端最多一个 SSE；禁用两类提醒不改变连接策略。验证断开后不删除配置、不复用本次凭据、重新启用不自动连接。完全退出后不要求冷启动。只循环订阅/释放事件接收器不能代替这个用例。

双端远端实例关窗策略（Windows / macOS）：在实例管理新增/编辑直连、SSH、中继实例，确认旧配置默认为「智能保持」，修改策略不变更凭据。立即断开不取消远端任务；始终保持即使关闭通知也应继续接收事件，手动断开或退出才释放，不在冷启动自动拨号。智能保持关窗时以 `/api/chat/questions?includeRunning=1` 核对当前用户跨渠道任务和待答问题；旧服务端退回会话摘要。验证无任务关窗立即断开、两个并发任务只结束一个不掉线、等待回复不断开、最后一个结束 60 秒后断开。宽限期内有新任务应重新计时；重开窗口、修改策略或手动断开再连接后，旧计时器不得断开新连接。断线期间任务结束，重连后应重新核对状态。

### 2026-12-19 直连驻留诊断（非渲染测试）

基于 `7bf41bb5` 的通知开发工作区，用隔离 Rust 测试进程执行 `Profile::connect` 和 `watch_remote_events`，外部回环 HTTP 夹具按实例提供能力、模型与 SSE，每 25 秒发一次心跳。每个实例先收到 `global_connected`，再释放窗口监听器并重复订阅/释放 20 次，最后调用 `close_remote` 并检查任务退出、`Weak<Remote>` 失效。没有创建 GPUI 窗口、加载实际会话或连接用户设备。每档预热 60 秒后每 30 秒采样，目标 5 分钟、11 个点。只统计首轮；不是三轮正式验收。

| 顺序 | 活跃 SSE / 已建立 TCP | Mac mini arm64 物理占用中位数 | Windows 11 x64 私有工作集中位数 / Commit 中位数 | Windows 句柄中位数 |
| --- | --- | ---: | ---: | ---: |
| 初始 | 0 / 0 | 4,720 KiB | 1,508 / 2,772 KiB | 147 |
| 1 个直连 | 1 / 1 | 5,120 KiB | 1,460 / 3,152 KiB | 159 |
| 3 个直连 | 3 / 3 | 5,440 KiB | 1,128 / 3,328 KiB | 161 |
| 全部断开 | 0 / 0 | 5,456 KiB | 744 / 3,018 KiB | 156 |

macOS 首轮 44 个样本，各档 `vmmap` 的物理占用在采样精度内不变。增加首个连接后比初始高 400 KiB，再增两个合计高 320 KiB；三连接的 5 分钟内收到 36 次服务端心跳，进程累计 CPU 时间增加约 0.01 秒。断开后不再有心跳，但物理占用没有立即回落。Windows 采集任务提前结束，只有 41 个样本，断开后仅覆盖 210 秒；私有工作集有明显波动，不能从其下降推断驻留节省内存。两端均为诊断数据，不推断每个连接的固定成本、真实流量、续航或是否泄漏。未覆盖 TLS、SSH 子进程、中继、睡眠唤醒或实际开窗的差值。
