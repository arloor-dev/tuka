<img src="desktop/assets/tuka.svg" width="88" alt="Tuka Logo">

# Tuka

**Tuka** 是从 `tuke` 演进而来的本地 Coding Agent（**Rust + GPUI 桌面端 + Go ADK v2 Sidecar 守护进程 + 飞书长连接**）。

## 开发工作台

- 左侧按 **Project → 开发任务** 导航；点击「+ 项目」填写名称，并通过原生文件选择器多选工作区文件夹。可追加、移除目录或更改默认目录。
- 中间展示任务指令、执行记录、文件路径与 shell 命令；右侧展示任务工作区、已加载的 AGENTS.md / TUKA.md 与本地 skill 目录。无需导入代码文件即可直接在本地仓库开发。
- 任务列表默认显示前 8 条，使用 Show more / Show less 展开或收起。可筛选未读、合并项目；任务的 `···` 菜单支持置顶、归档及恢复。输入框内可切换新任务使用的模型；已有任务保留原模型。`Ctrl+K`（macOS：`⌘K`）展开侧栏并定位到任务搜索。浏览执行记录时，向上翻阅会暂停跟随输出，点「回到最新」即可恢复。
- Project 保存在 SQLite。第一个目录是默认 cwd；其他目录使用绝对路径。任务创建时保存目录快照，编辑 Project 只影响新任务，运行中的任务和历史任务不会切换目录。旧会话仍位于「本地任务 / 默认工作区」。工作区是任务上下文，并非文件系统沙箱。
- 系统提示词以检查仓库、修改代码、运行验证和报告结果为主；工具继承本机 HOME、PATH、常用开发环境和系统代理，不将模型 API Key 注入 shell。

### AGENTS.md / TUKA.md 与 skills

每次模型调用都会重新读取磁盘上下文，无需重启：

1. 用户规则：`~/.agents/AGENTS.md`、`~/.tuka/TUKA.md`（后者为 Tuka 私有规则，位于前者之后优先级更高；符号链接指向同一文件时自动去重）。
2. 项目规则：每个工作区从文件系统根到工作区目录的祖先 `AGENTS.md`、`TUKA.md` 与 `.tuka/TUKA.md`（同级目录内后者覆盖前者），自动去重并标注适用范围。更深层子目录的规则由 Agent 在修改该目录前检查、读取；不会递归加载全仓库规则。
3. 本地 skills：用户及工作区下的 `.codex/skills/*/SKILL.md`、`.agents/skills/*/SKILL.md`、`.tuka/skills/*/SKILL.md`，以及用户 skills 下的 `.system/*/SKILL.md`。仅注入名称、描述与绝对路径，Agent 按需使用 `Read` 加载正文及辅助资源。支持技能目录符号链接。
4. 同名 skill 按「项目 > 用户、`.tuka` > `.agents` > `.codex`」覆盖；多个工作区同名时，列表靠后的目录优先。本地 skill 优先于内置或手动导入的同名 skill；内置/导入技能仍可通过现有 skill 工具使用。

指导文件单文件上限 64 KiB、总规则上限 256 KiB；skill 只解析前 64 KiB 内的 YAML 头部（不限制正文大小），元数据上限 256 项；格式错误、不可读或超限会显示警告，不会悄悄截断正文。受保护的应用数据目录不能作为项目目录或规则文件来源。

## 核心特性

- **零 MySQL 依赖**：所有会话（ADK SessionService）、会话索引、飞书配对绑定、定时任务、本地媒体索引与偏好配置统一存储在本地 SQLite（WAL 模式 `tuka.db`）。
- **零对象存储 / media-gateway 依赖**：
  - 图片与文档附件采用本地 SHA-256 内容寻址存储（`<data_dir>/media/blobs/`），会话中只保存 `tuka-media://<sha256>`，请求大模型时按需编码为 Base64 Data URI。
  - 自定义 Skill 直接以本地目录存储于 `<data_dir>/skills/user/<name>/`（含 `SKILL.md`、`scripts/`、`references/`、`assets/`），支持从桌面端一键导入文件夹或在 Finder 中直接编辑。
- **Rust + GPUI (`gpui-component`) 原生桌面端**：
  - 自动拉起并托管 `tukad` Sidecar 进程（随机空闲 loopback 端口 + stdin 随机 32 字节 Bearer Token 握手）。
  - 块级增量 GFM Markdown 渲染（原生表格、代码块复制）、独立折叠的 Thinking / Tool Call / Hosted Tool 组件。
  - 关闭主窗口默认最小化到 **macOS 菜单栏托盘**，保持飞书长连接与定时任务持续后台运行。
- **基于子代理的浏览器控制（`browser_agent` + `agent-browser`）**：
  - 浏览器交互运行在独立子代理（内存会话上下文隔离）中，网页快照、DOM 细节与多步点击不污染主代理上下文，仅向主代理返回精炼摘要与当前页面元数据。
  - 默认自动识别并复用用户档案下的 **Microsoft Edge**，未安装 Edge 时自动回退到用户档案下的 **Google Chrome**（优先通过内置的 **Tuka Browser Bridge** MV3 扩展 + 本地 loopback CDP Relay 零弹窗直连当前浏览器；若未安装扩展但开启了 `edge://inspect/#remote-debugging` / `chrome://inspect/#remote-debugging`，则以持久共享的 WebSocket CDP `--pin-tab` 复用已有窗口；均未开启时回退为可见新窗口并以轻量只读档案快照启动）。首次启动 `tukad` 后会自动在 `<data_dir>/browser-extension/` 生成含本地令牌的扩展目录，在 `edge://extensions` 开启开发者模式并“加载解压缩的扩展”即可零弹窗免确认使用。
- **基于子代理的桌面电脑操控（`computer_agent` + `win-ctl` / `mac-ctl`）**：
  - 桌面应用交互运行在独立子代理（内存会话隔离）中，底层调用仓库内置的原生控制器 `computer-use/`（Windows 为 Rust + Win32 / UI Automation / PrintWindow `win-ctl.exe`，macOS 为 Swift + AXUIElement / ScreenCaptureKit / CGEvent `mac-ctl`）。
  - 采用**后台优先三层策略**：优先 L1 UIA / AX 语义动作与 L2 窗口后台事件（`PostMessageW` / `CGEvent.postToPid`），不抢前台、不移鼠标；仅在必要时使用 L3 短时激活并自动恢复焦点。
  - **兼容外部 Coding Agent 独立复用**：`computer-use/` 保留完整的独立二进制（CLI + 内置 stdio MCP Server `win-ctl mcp` / `mac-ctl mcp`）与独立 `computer-use/SKILL.md`、`install.ps1` / `install.sh`，可直接供 Antigravity、Claude Code、Codex 等其他 Coding Agent 使用。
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
