<img src="desktop/assets/tuka.svg" width="88" alt="Tuka Logo">

# Tuka

**Tuka** 是从 `tuke` 演进而来的本地 Coding Agent（**Rust + GPUI 桌面端 + Go ADK v2 Sidecar 守护进程 + 飞书长连接**）。

## 开发工作台

- 左侧按 **Project → 开发任务** 导航；点击「+ 项目」填写名称，并通过原生文件选择器多选工作区文件夹。可追加、移除目录或更改默认目录。
- 中间展示任务指令、执行记录、文件路径与 shell 命令；右侧展示任务工作区、已加载的 AGENTS.md / TUKA.md 与本地 skill 目录。无需导入代码文件即可直接在本地仓库开发。
- 任务列表默认显示前 8 条，使用 Show more / Show less 展开或收起。可筛选未读、合并项目；任务的 `···` 菜单支持置顶、归档及恢复。输入框内可切换新任务使用的模型；已有任务保留原模型。`Ctrl+K`（macOS：`⌘K`）展开侧栏并定位到任务搜索；`Ctrl+B`（macOS：`⌘B`）切换左侧边栏，`Ctrl+Alt+B` / `Ctrl+I`（macOS：`⌘⌥B` / `⌘I`）展开或收起右侧边栏，`Ctrl+Shift+B`（macOS：`⌘⇧B`，或空闲时按 `Esc`）关闭右侧边栏。浏览执行记录时，向上翻阅会暂停跟随输出，点「回到最新」即可恢复。
- Project 保存在 SQLite。第一个目录是默认 cwd；其他目录使用绝对路径。任务创建时保存目录快照，编辑 Project 只影响新任务，运行中的任务和历史任务不会切换目录。旧会话仍位于「本地任务 / 默认工作区」。工作区是任务上下文，并非文件系统沙箱。
- 系统提示词以检查仓库、修改代码、运行验证和报告结果为主；工具继承本机 HOME、PATH、常用开发环境和系统代理，不将模型 API Key 注入 shell。
- 任务运行期间，`Enter` 或输入框发送按钮默认把消息及附件加入当前会话的队列，任务结束后依次发送；`⌘Enter`（Windows/Linux：`Ctrl+Enter`）立即发送文本作为实时引导，也可点击队列消息旁的向上箭头。实时引导在代理下一步生效，暂不支持附件。`Shift+Enter` 换行；停止任务或发送失败会暂停队列，点击发送可继续。队列保留在桌面进程内，切换会话不影响续发，退出应用后不保留。

### AGENTS.md / TUKA.md 与 skills

每次模型调用都会重新读取磁盘上下文，无需重启：

1. 用户规则：`~/.agents/AGENTS.md`、`~/.tuka/TUKA.md`（后者为 Tuka 私有规则，位于前者之后优先级更高；符号链接指向同一文件时自动去重）。
2. 项目规则：每个工作区从文件系统根到工作区目录的祖先 `AGENTS.md`、`TUKA.md` 与 `.tuka/TUKA.md`（同级目录内后者覆盖前者），自动去重并标注适用范围。更深层子目录的规则由 Agent 在修改该目录前检查、读取；不会递归加载全仓库规则。
3. 本地 skills：用户及工作区下的 `.codex/skills/*/SKILL.md`、`.agents/skills/*/SKILL.md`、`.tuka/skills/*/SKILL.md`，以及用户 skills 下的 `.system/*/SKILL.md`。统一接入 ADK `skill.Source`，仅注入名称和描述，Agent 按需通过 `load_skill` 加载正文、通过 `load_skill_resource` 加载辅助资源；加载正文时提供技能目录绝对路径。支持技能目录符号链接。
4. 同名 skill 按「项目 > 用户、`.tuka` > `.agents` > `.codex`」覆盖；多个工作区同名时，列表靠后的目录优先。本地 skill 优先于同名内置 skill；列表、正文和资源加载遵循同一覆盖规则，按当前任务的工作区解析。

用户级技能可放在 `~/.agents/skills/<name>/` 等上述目录，项目专用技能放在对应工作区的技能目录。旧版通过设置导入的技能，可将整个 `<data_dir>/skills/user/<name>/` 目录复制到上述任一位置，保留 `SKILL.md` 和同目录的资源。

指导文件单文件上限 64 KiB、总规则上限 256 KiB；skill 只解析前 64 KiB 内的 YAML 头部（不限制正文大小），元数据上限 256 项；格式错误、不可读或超限会显示警告，不会悄悄截断正文。受保护的应用数据目录不能作为项目目录或规则文件来源。

## 核心特性

- **零 MySQL 依赖**：所有会话（ADK SessionService）、会话索引、飞书配对绑定、定时任务、本地媒体索引与偏好配置统一存储在本地 SQLite（WAL 模式 `tuka.db`）。
- **零对象存储 / media-gateway 依赖**：
  - 图片与文档附件采用本地 SHA-256 内容寻址存储（`<data_dir>/media/blobs/`），会话中只保存 `tuka-media://<sha256>`，请求大模型时按需编码为 Base64 Data URI。
- **Rust + GPUI (`gpui-component`) 原生桌面端**：
  - 自动拉起并托管 `tukad` Sidecar 进程（随机空闲 loopback 端口 + stdin 随机 32 字节 Bearer Token 握手）。
  - 块级增量 GFM Markdown 渲染（原生表格、代码块复制）、独立折叠的 Thinking / Tool Call / Hosted Tool 组件。
  - 关闭主窗口默认最小化到 **Windows / macOS 系统托盘**，保持飞书长连接与定时任务持续后台运行；支持在「设置 → 工作区与存储」或系统托盘菜单中一键开关**开机自启动**（Windows 使用当前用户注册表 `HKCU\...\Run`，macOS 使用用户 LaunchAgent `~/Library/LaunchAgents/com.arloor.tuka.plist`，开机以 `--autostart` 静默启动到托盘）。
- **基于子代理的浏览器控制（`browser_agent` + `agent-browser`）**：
  - 浏览器交互运行在独立 worker 进程（持久化会话、上下文隔离）中，网页快照、DOM 细节与多步点击不污染主代理上下文，仅向主代理返回精炼摘要与当前页面元数据。
  - 浏览器与 computer use 子代理复用主代理的 SQLite `SessionService`，分别使用 `tuka_browser_subagent` / `tuka_computer_subagent` 作为 `app_name`，每次调用的 `session_id = run_id`。保存原生 ADK 会话事件（任务、模型回复、工具参数与结果、用量、提前结束时的交接总结）；中途引导和临时注入图片的路径、尺寸、坐标映射另存为无正文元数据。图片仍仅注入下一轮模型请求，持久化不会让历史图片反复进入上下文。
  - 主会话在执行前保存无正文的 `subagent_run` 关联事件；子会话的 `state.subagent_run` 保存父会话、invocation、tool call、运行状态和产物路径。工具返回 `run_id`、`subagent_app_name`、`subagent_session_id` 和 `trace_path`。正常结束、步数上限、超时与用户取消均落盘；取消不触发额外模型操作，未返回的工具调用补记中断结果。进程硬退出时保留 `running` 状态及已有事件，不能视为已完成。
  - 外部 Agent 可通过 `tukad browser run --task <任务> --url <起始 URL> --tab-group <标签组>` 调用同一个浏览器 worker，默认要求连接正在运行的 Edge。先启动 Tuka，再把 [Tuka Browser Skill](browser-use/SKILL.md) 放到 Antigravity 的 `~/.gemini/config/skills/tuka-browser/SKILL.md`。命令输出 JSON，任务部分完成时保留结果并以非零状态退出。
  - 每次调用独立保存截图与操作日志：`<data_dir>/browser-runs/<用户与会话哈希>/<run_id>/events.jsonl`，截图及局部放大图位于同目录的 `screenshots/`。返回结果包含 `run_id`、`trace_path`；重复调用、重复指定截图文件名以及关闭浏览器均不会覆盖或清理已保存的证据。默认保留，可按运行目录手动删除。
  - 日志逐条写入并同步磁盘，包含任务/模型/父会话关联、`tool_start/tool_end/tool_error`（含裁图与看图）、`command_start/command_end`（含宿主自动探测和每次 CLI 重试）、模型调用与用量、用户中途引导、最终状态与耗时。`run_end.status=completed` 仅表示执行正常结束，是否达成任务仍以结果与截图核验为准；只有开始而无结束的记录表示异常中断。`steps` 是浏览器工具次数，`tool_calls` 包括辅助工具，`command_attempts` 还包括宿主探测与自动重试，比较时不要混用。
  - JSONL 是补充执行日志，完整会话以 SQLite 中的 SessionService 为准，后者保留模型/工具原始内容，不做日志式截断或脱敏。日志不保存模型思考、图片 Base64、进程环境或 CDP 连接信息；输入文字、脚本/stdin、Cookie/Storage 等敏感命令内容做脱敏，脚本保留指纹用于识别重复尝试，普通页面文本每字段最多保留 16 KiB。截图和页面文本仍可能包含当前登录用户可见的业务信息，运行目录权限为 `0700`、日志为 `0600`。日志写入失败会在返回值 `trace_error` 及 daemon 日志中明确提示记录不完整；会话写入失败会终止对应流程并报告错误，不回退为内存会话。
  - 默认自动识别并复用用户档案下的 **Microsoft Edge**，未安装 Edge 时自动回退到用户档案下的 **Google Chrome**（优先通过内置的 **Tuka Browser Bridge** MV3 扩展 + 本地 loopback CDP Relay 零弹窗直连当前浏览器；若未安装扩展但开启了 `edge://inspect/#remote-debugging` / `chrome://inspect/#remote-debugging`，则以持久共享的 WebSocket CDP `--pin-tab` 复用已有窗口；均未开启时回退为可见新窗口并以轻量只读档案快照启动）。首次启动 `tukad` 后会自动在 `<data_dir>/browser-extension/` 生成含本地令牌的扩展目录，在 `edge://extensions` 开启开发者模式并“加载解压缩的扩展”即可零弹窗免确认使用。
- **基于子代理的桌面电脑操控（`computer_agent` + `win-ctl` / `mac-ctl`）**：
  - 桌面应用交互运行在独立 worker 进程（持久化会话、上下文隔离）中，底层调用仓库内置的原生控制器 `computer-use/`（Windows 为 Rust + Win32 / UI Automation / PrintWindow `win-ctl.exe`，macOS 为 Swift + AXUIElement / ScreenCaptureKit / CGEvent `mac-ctl`）。
  - 使用同样的持久化会话与 `run_id` 关联；执行日志及截图位于 `<data_dir>/computer-runs/<用户与会话哈希>/<run_id>/`。显式指定的截图文件名也会重定向到当次运行目录并添加步骤序号，避免跨次或同次覆盖。
  - 电脑和浏览器子代理按用户目标收尾，保留超时、总调用上限与用户接管机制；主代理收到部分结果时先核对已确认的信息，仅为尚未完成的必要步骤继续委派。
  - 采用**后台优先三层策略**：优先 L1 UIA / AX 语义动作与 L2 窗口后台事件（`PostMessageW` / `CGEvent.postToPid`），不抢前台、不移鼠标；仅在必要时使用 L3 短时激活并自动恢复焦点。
  - **兼容外部 Coding Agent 独立复用**：`computer-use/` 提供独立 Skill 和 `tukad computer-use run` / `tukad computer-use mcp`，外部 Antigravity、Claude Code、Codex 通过本机 daemon 调用同一独立 worker，复用模型配置、会话持久化、取消和人工接管。`install.ps1` / `install.sh` 同时构建 daemon/client 与原生控制器；底层 `win-ctl mcp` / `mac-ctl mcp` 保留用于调试。
- **操控任务生命周期与手动接管**：
  - 每次操作启动 `tukad --automation-worker`，子进程执行 ADK 子代理循环、维护独立上下文；主进程通过私有 stdio 通道提供模型访问、已登记的工具、设备连接和 SQLite 会话持久化。模型密钥与 daemon token 不传入 worker。worker 退出、超时、用户取消都会清理本次控制权；`events.jsonl` 的 `worker_start` 记录 PID。
  - 桌面全局状态条显示目标应用/窗口或浏览器分组、准备/运行/停止状态及操作步数，切换聊天仍可看到；原生控制器在模型思考期间也持续显示后台操作提示。当前浏览器与桌面共用本机执行队列，避免原生输入与浏览器操作互相干扰。
  - 在 Tuka 顶部或浏览器扩展弹窗点击「我要接管」，先撤销新指令、取消 worker 和原生命令，再等待扩展清空在途操作并确认调试连接释放。只有确认后才显示「已交给你」；超时或失败显示未确认停止，并阻止自动恢复。已提交的操作不会回滚。
  - 点击「交回 Agent」仅恢复操作许可；随后发送继续任务的消息，会启动新 worker 并重新获取页面/窗口状态，不复用接管前的控件引用。主代理仍可等待工具结果，后台执行不代表自动并行推进依赖该结果的任务。
  - 桌面通过 `GET /api/chat/control-runs` 获取权威快照（包含 worker PID、最近 100 条结束记录及活动任务），接管/交回接口为 `POST /api/chat/control-runs/{id}/takeover` 和 `POST /api/chat/control-runs/resume`。连接中断时不会显示交接成功。运行快照为进程内状态，历史证据仍以 SQLite 与 JSONL 为准。
  - 更新应用后，需要在 Edge/Chrome 的扩展管理页重新加载 Tuka Browser Bridge，使 `control_leases` 协议生效；旧扩展不会被当成已完成安全交接。
- **飞书长连接（WebSocket）+ 桌面安全边界**：
  - 无需公网域名与 Webhook，内网/家庭网络直连。
  - 未配对飞书私聊默认拦截（仅响应 `/bind` 返回 6 位配对码），在桌面端「设置 → 飞书长连接」确认配对后共享本地会话、技能与长期记忆。

## 目录结构

- `daemon/`：Go Google ADK Go v2 本地引擎（`tukad`，含 `browseragent`、`computeragent`、飞书长连接、定时任务等）
- `desktop/`：Rust GPUI + `gpui-component` 桌面应用（`tuka`）
- `computer-use/`：跨平台原生桌面操控引擎（`windows/` Rust `win-ctl`、`macos/` Swift `mac-ctl`，支持独立 CLI / Skill / MCP Server）
- `builtin-skills/`：内置技能（`agent-browser`、`computer-use`）
- `scripts/`：开发启动脚本与 Windows / macOS 打包脚本

## 快速开始

```bash
chmod +x scripts/dev.sh scripts/bundle-macos.sh
./scripts/dev.sh
```

打包自包含 macOS 应用：

打包脚本会构建并内置 ripgrep，文件搜索优先使用 `tukad` 同目录下的 `rg`，因此从 Finder 启动时无需 Homebrew PATH。脚本默认在用户登录钥匙串中自动创建并复用本地持久化签名证书（`Tuka Local Code Signing`，也可通过 `TUKA_CODESIGN_IDENTITY` 指定），避免 ad-hoc 重编译导致 macOS 辅助功能/屏幕录制等 TCC 权限每次失效。

```bash
./scripts/bundle-macos.sh            # 生成 dist/Tuka.app
./scripts/bundle-macos.sh --install  # 生成并安装到 /Applications/Tuka.app
open /Applications/Tuka.app
```

Windows 打包与覆盖安装（在 Windows PowerShell 中运行）：

```powershell
.\scripts\bundle-windows.ps1          # 生成 dist\Tuka
.\scripts\bundle-windows.ps1 -Install # 同时安装并创建开始菜单快捷方式
```

Windows 安装包同样内置固定版本的 `rg.exe`，与 `tukad.exe` 放在同一目录。打包时会运行无 ripgrep PATH 的文件搜索回归测试，并检查 `rg.exe` 在仅含 Windows 系统目录的 PATH 下能否执行；构建或检查失败会终止打包，不会继续覆盖安装。

## 验证

```bash
cd daemon
go test -gcflags="all=-N -l" ./...
cd ../desktop
cargo test --offline
```

macOS 如果临时目录经由 `/var` 符号链接导致已有路径断言失败，可使用 `TMPDIR=/private/tmp` 运行 Go 测试。

### macOS 签名与辅助功能权限

`./scripts/bundle-macos.sh` 使用持久的 `Tuka Local Code Signing` 证书，或显式指定的 `TUKA_CODESIGN_IDENTITY`。首次解析后将证书指纹固定在 `~/Library/Application Support/Tuka/codesign-identity`；证书/私钥缺失或身份变化时直接失败，不自动生成替代证书，也不降级为 ad-hoc 签名。

App、`tukad`（含 worker）和 `mac-ctl` 保持固定标识符，打包时逐一检查 designated requirement 不依赖构建产物的 cdhash。重装应沿用同一证书和私钥、安装位置；更换机器需保留并恢复原签名身份。系统权限仍由 macOS 管理，签名检查不能代替实机授权验证。

操控回归测试：

```bash
cd daemon
go test -race -gcflags="all=-N -l" ./internal/agentworker ./internal/controlrun ./internal/browseragent ./internal/computeragent ./internal/api ./internal/harness
node --test internal/browseragent/tests/control.test.cjs
```
