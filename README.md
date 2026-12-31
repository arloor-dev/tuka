<p align="center">
  <img src="desktop/assets/tuka.svg" width="96" alt="Tuka Logo">
</p>

<h1 align="center">Tuka</h1>

<p align="center">
  <strong>面向本地代码仓库、个人电脑自动化与股票行情 / 移动随身协作的多端 AI Agent Monorepo</strong><br>
  Rust tuka-harness 执行内核 · Rust tukad 守护进程 · Rust + GPUI 原生桌面端 · Kotlin Compose Android 端 · Rust Android BFF
</p>

<p align="center">
  <img src="https://img.shields.io/badge/Desktop-Rust%20%2B%20GPUI-orange?style=flat-square" alt="Rust + GPUI">
  <img src="https://img.shields.io/badge/Engine-tuka--harness-B7410E?style=flat-square" alt="Rust tuka-harness">
  <img src="https://img.shields.io/badge/Android-Kotlin%20%2B%20Compose-3DDC84?style=flat-square" alt="Kotlin + Compose">
  <img src="https://img.shields.io/badge/BFF-Rust%20Axum-DEA584?style=flat-square" alt="Rust Axum">
  <img src="https://img.shields.io/badge/Storage-SQLite%20WAL-2E7D32?style=flat-square" alt="SQLite WAL">
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-blue?style=flat-square" alt="MIT License"></a>
</p>

<p align="center">
  <a href="#核心功能">核心功能</a> ·
  <a href="#界面预览">界面预览</a> ·
  <a href="#系统架构">系统架构</a> ·
  <a href="#快速开始">快速开始</a> ·
  <a href="#外部-agent-复用">外部 Agent 复用</a> ·
  <a href="#专题文档">专题文档</a>
</p>

---

**Tuka** 是一套本地优先的多端 AI 工作台。守护进程 `tukad` 在工作区所在的机器上运行，负责调用模型、修改代码、执行命令和操控应用。

- **桌面端**默认托管本机引擎，也可以为其他机器分别打开工作台窗口。
- **Android** 可以直连或经公网中继接入同一实例，接着查看进度、管理待发消息或回答 Agent 的提问。账号、自选股和实时行情另走独立链路。
- **飞书、微信与定时任务**让你不打开工作台也能发起任务、收到结果。引擎需保持运行。

![Tuka 开发工作台（浅色主题）](docs/images/workbench-light.png)

---

## 核心功能

### 1. Rust + GPUI 原生桌面工作台（`desktop/`）
- **macOS 界面字体**：默认使用系统字体。在「设置 → 通用与存储 → 外观 → 界面字体」还可选择「荣耀黑体」（HONOR Sans CN，中英文正文均为 Light 300）。该方案的西文与数字均用 Inter，代码块用 JetBrains Mono。切换立即生效，无需安装字体或重启应用。
- **多项目、多目录工作区**：左侧按 **Project → 开发任务** 导航，单个项目支持多选 1～32 个本地文件夹（首目录为默认 `cwd`），任务创建时固化目录快照，编辑项目不影响历史或运行中任务；支持未读筛选、合并项目、全局搜索（`Ctrl+K` / `⌘K`）、置顶与归档。
- **富文本与执行过程可视化**：块级增量 GFM Markdown 渲染（原生表格、一键复制的代码高亮块），折叠式「执行过程」完整记录模型 Thinking 思考链、文件搜索/读写、Shell 命令、托管搜索及子代理截图内联预览，实时展示 Token 与缓存命中统计。
- **右侧上下文与 Git 检视器**：随时查看当前仓库的 **Git 变更与 Diff**、已加载的 **AGENTS.md / TUKA.md 与本地 Skills**，以及 **本轮改动文件**。
- **跨端排队与侧聊**：桌面端与 Android 可查看同一会话的待发消息。运行中按 `Enter` 排到下一轮，`Ctrl+Enter`（macOS：`⌘Enter`）引导当前轮。需要另开思路时可从主聊分出侧聊，两边独立排队。
- **人机协同**：需要权衡方案或手动登录时，`ask_user` 会弹出结构化交互面板，可从另一端回答。支持对话**回滚到此轮**、会话导出与剪贴板图片粘贴。
- **远程配对、系统托盘与开机自启**：可在「设置 → 远程访问」开启远程监听并生成 `tuka://connect?...` 二维码，供 Android 端一键接入本机 `tukad`；关闭窗口默认最小化到 Windows / macOS 系统托盘，保持飞书长连接与定时任务持续运行，支持一键开启开机静默自启（`--autostart`）。

### 2. Kotlin + Compose 原生 Android 客户端与 BFF（`android/` + `android-bff/`）
- **多端切换与 `tuka://connect` 深链配对**：目标支持系统级 `tuka://connect` 深链唤起及手动导入配置，一键切到桌面端本机 `tukad`，手机端即可随时指挥本机电脑上的 Coding Agent、浏览器与桌面操控任务。
- **移动优先的流式保活与断线续传**：内置前台保活服务（`AgentStreamService`）与 WakeLock 防止长任务切后台断流；SSE 断连或杀进程后自动通过 `run_events` 增量续传并与持久会话对账；支持 GFM Markdown、表格与 Mermaid 图表渲染、应用内大图相册选图上传、排队续发、`ask_user` 交互与对话回滚。
- **子代理侧滑抽屉与截图预览**：点击 `browser_agent` / `computer_agent` 任务项即可展开右侧详情抽屉（支持右滑手势关闭），实时追踪子代理步骤并全屏浏览操作截图。
- **自选行情与无感应用更新**：底部四栏导航（人气榜、实时行情、AI 助手、设置）；实时行情内置在客户端直连东方财富/腾讯/新浪公开接口，不经过后端，自选股支持拖拽排序；配套 Rust Axum 实现的 `android-bff` 提供登录鉴权（30 天滑动续期）、自选同步、人气榜以及基于 GitHub Releases 的应用内 APK 自动检查与覆盖安装。

### 3. 多模型引擎与规则/技能体系（`crates/`）
- **编码子代理**：明确要求使用 `coding_agent` 或用 `/coding` 发起时，可将编码工作交给独立子会话。启用后台任务后默认并行执行；多个任务共享工作区文件，分工时应避免同时修改同一文件。
- **多模型提供商**：支持 **DeepSeek**（文字与图片统一使用 `deepseek-flash`）、**[OpenCode Go](docs/local-development.md#opencode-go)**（默认 `deepseek-v4.1-flash`）、**OpenAI（Responses API）**、**Grok（xAI）** 与 **Google Gemini（Vertex AI / Google AI Studio）**。也可同时保存多套[三方 Responses API 连接](docs/local-development.md#三方-responses-api)，按连接独立选择模型与思考强度，和 DeepSeek、OpenCode Go 共用可排序的联网搜索来源。内置瞬态故障与限流自动指数退避重试、上下文自动压缩、联网搜索及新建任务级模型切换。
- **工作区规则快照**：首轮加载用户级和项目祖先目录的指导文件与本地 Skill 元数据。后续运行复用快照，检测到绑定目录或上下文压缩标记变化时才重新扫描。修改规则后，可新建会话或让 Agent 按需读取文件。
- **渐进式本地与内置 Skills**：自动发现用户与工作区下的 `.tuka/skills`、`.agents/skills`、`.codex/skills`（支持符号链接，遵循「项目 > 用户、`.tuka` > `.agents` > `.codex`」覆盖），仅注入名称与描述，按需加载正文与辅助资源。

### 4. 上下文隔离的浏览器操控子代理（`browser_agent`）
- **零弹窗复用现有已登录浏览器**：默认自动识别并连接正在运行的 **Microsoft Edge**（未安装时回退 **Google Chrome**），桌面发行版已内置原生 `agent-browser` 二进制。首次启动自动生成 **Tuka Browser Bridge** MV3 扩展，可在桌面端首页引导、左下角「插件」状态入口或 **设置 → 浏览器插件** 一键打开扩展目录并按步骤加载，之后通过本地 Loopback CDP Relay 零弹窗直连现有登录态；亦支持远程调试端口 `--pin-tab` 与只读档案快照兜底。
- **页内「我要接管」与标签页分组**：按任务意图划分语义化标签页组；扩展操控标签页时展示高亮边框与底部 **「我要接管」** 按钮，点击后立刻恢复手动输入并释放调试连接，父对话无缝保留上下文。
- **完整可审计证据**：每次调用在 `tukad` 进程内使用独立的 Rust Agent 和子会话，沿用原有子会话格式写入 SQLite，运行日志与截图保存在 `<data_dir>/browser-runs/.../events.jsonl` 与 `screenshots/`；桌面端与 Android 端均可实时查看执行步骤与截图。

### 5. 后台优先的原生桌面电脑操控（`computer_agent`）
- **跨平台原生控制器**：内置 Windows Rust 控制器 `win-ctl.exe`（Win32 / UI Automation / `PrintWindow` / Per-Monitor DPI v2）与 macOS Swift 控制器 `mac-ctl`（`AXUIElement` / `ScreenCaptureKit`）。
- **后台策略**：macOS 优先 AX，[部分点击和滚动](docs/background-automation.md)可使用 PID 定向事件，最后才临时激活；`--mode background` 禁止激活。Windows 保留 UIA、窗口事件及显式短时激活。
- **安全护栏**：强制显式指定目标窗口/应用，默认拦截 `1Password`、`Keychain Access`、`System Settings` 等敏感凭证应用，密码字段自动脱敏为 `<redacted>`。

### 6. 飞书、微信、定时任务与本地长期记忆
- **飞书 WebSocket 长连接**：无需公网域名与 Webhook，内网/家庭网络直连；未配对私聊默认拦截，在桌面端输入 **6 位配对码** 确认绑定后，即可通过飞书流式交互卡片与 `/new`、`/sessions`、`/model`、`/memory`、`/stop`、`/menu` 指令远程协作。
- **个人微信**：桌面引擎通过 iLink 长轮询接收消息。绑定到同一用户后，可用 `/sessions` 在微信、飞书和定时任务会话间切换。
- **本地定时任务**：支持每天、工作日与每周定时触发，每次执行创建独立会话。可向已绑定的飞书私聊和有可用对话上下文的微信推送结果；桌面端与 Android 均可管理与立即触发。
- **可读可编辑的长期记忆**：默认关闭。启用后，助手可在会话中主动调用 `memory_write` 和 `memory_delete` 维护偏好与项目约定，你也可以在各端手动管理。笔记保存在本地 Markdown 文件中，与已绑定的飞书私聊共享。会话结束后不会自动从历史对话生成笔记。

---

## 用桌面端连接另一台机器

每个 `tukad` 是一个独立工作台。你可以同时打开本机和多个远程窗口，项目、会话、模型、Git 和工具都在窗口所指的机器上运行。不会挂载目录、同步仓库或自动安装远端服务。

**升级前请检查已配对设备和实例 Token。** 直接持有实例 Token 的人和所有通过公网中继 V2 配对的设备（包括已配对的桌面端、Android 和旧版 Web）都可以管理目标实例，例如更改模型供应商、渠道、监听或申请重启受管引擎。

只给可信设备扫码。在目标机器「设置 → 远程访问」撤销不再信任的设备；如果实例 Token 曾外借，请重置并重新配对。中继设备不能查看或重置共享 Token、生成新配对码、查看或撤销其他设备。

1. 直连时，在目标桌面「设置 → 远程访问」开启监听，或准备已运行的独立 `tukad`。公网中继需自行部署 [`relay/`](relay/README.md)，再使用目标桌面或[无头服务](docs/deployment.md#headless-relay)生成的 V2 一次性配对链接，无需开启局域网监听。
2. 在当前桌面点击标题栏实例名或「设置 → 实例管理」，选择连接方式：
   - **HTTP(S) / Relay**：填写服务地址和 Token，或粘贴 `tuka://connect` 后点「预填」。保留反向代理前缀，例如 `https://host.example.org/workbench`。请先核实地址。非回环 HTTP 会明文传输 Token、设置和会话，建议使用 HTTPS 或 SSH。
   - **SSH**：目标监听可只绑定 `127.0.0.1:18789`。先用系统终端核对主机指纹，配置好免交互的密钥或 Agent。填 SSH Host 别名或 `user@host`，按需填 SSH 端口、远端服务端口和实例 Token。客户端只建立转发，不在目标上执行安装或启动命令。
3. 测试连接，核对目标后「保存并打开」。Token 可交给 macOS 钥匙串或 Windows 凭据管理器，也可只用一次。点击已打开的实例会激活原窗口。关闭远端窗口不会停止目标任务；已受理的共享队列由目标继续管理。目标引擎重启后，普通待发会暂停，需核对后恢复。
4. 在远程窗口添加项目时，目录选择器从目标用户主目录开始，也可输入目标上的其他绝对路径。附件上传的是所选文件的内容。保存设置前检查窗口里的实例名；主题、缩放和更新仍属于当前客户端。

桌面托管引擎和显式声明外部托管的无头服务支持远程重启，运行中或等待答复时不会强制退出。其他服务请用目标机器的服务管理器重启。旧版目标可能只支持对话和手填路径。连接中断、Token 失效、重启结果未确认时，见[连接与恢复](docs/local-development.md#远程实例联调与恢复)。

### 从命令行生成公网中继 V2 配对链接

在目标机器上以启动 Tuka 的用户执行 `tukad pair`，也可以通过 SSH 登录后执行。桌面版先在「设置 → 远程访问」启用公网中继 V2。无头版用以下命令，数据目录须与正在运行的 `tukad --headless` 一致：

```sh
export TUKA_DATA_DIR=/srv/tuka/data
tukad relay status   # 先将 remote.tunnel.instanceId 加入自建中继白名单
tukad relay enable --url https://relay.example.com
tukad relay status   # 等待 remote.tunnel.state 为 connected
tukad pair --ttl 30m
```

```sh
# macOS
/Applications/Tuka.app/Contents/MacOS/tukad pair
# 需要较长有效期时显式指定时长（1m 到 720h，默认 4h）
/Applications/Tuka.app/Contents/MacOS/tukad pair --ttl 24h
```

```powershell
# Windows PowerShell
& "$env:LOCALAPPDATA\Programs\Tuka\tukad.exe" pair
```

命令通过本机管理接口生成链接，标准输出仅包含一行 `tuka://connect?...`，可在 macOS 上接 `| pbcopy`。命令行默认 4 小时有效，桌面端仍为 5 分钟。`--ttl` 可指定 1 分钟到 30 天（720h）的有效期，例如 `--ttl 24h`。每次生成都会让上一张未使用的配对码失效，配对码仅保存在守护进程内存中，重启桌面端或 `tukad` 后失效。请勿把链接写入日志。使用自定义数据目录时，传入 `--data-dir <目录>` 或设置 `TUKA_DATA_DIR`。命令不会启动新实例。

## 界面预览

### 桌面端（Desktop · Rust + GPUI）

<table>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/images/workbench-dark.png" alt="桌面端深色主题工作台">
      <p align="center"><sub>深色主题工作台：一体化深色标题栏、浏览器子代理执行卡片与 Token / 缓存统计</sub></p>
    </td>
    <td width="50%" valign="top">
      <img src="docs/images/welcome-home.png" alt="桌面端新建任务首页">
      <p align="center"><sub>新建任务首页：彩色品牌 Logo、快捷入口、右侧检视器与工作区上下文条</sub></p>
    </td>
  </tr>
</table>

<details>
<summary>展开更多桌面端截图（模型配置 · 外观与工作区 · 飞书长连接 · 本地定时任务）</summary>

<table>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/images/settings-models.png" alt="多模型与密钥配置">
      <p align="center"><sub>多模型与密钥管理：新版七页签设置栏、本机脱敏存储与默认模型切换</sub></p>
    </td>
    <td width="50%" valign="top">
      <img src="docs/images/settings-workspace.png" alt="外观与工作区设置">
      <p align="center"><sub>外观与工作区设置：浅色/深色主题、界面字体、缩放比例、文字平滑与开机自启</sub></p>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/images/settings-feishu.png" alt="飞书长连接与 6 位配对码">
      <p align="center"><sub>飞书长连接：无需公网域名，6 位配对码保护本机安全边界</sub></p>
    </td>
    <td width="50%" valign="top">
      <img src="docs/images/settings-schedules.png" alt="本地定时任务管理">
      <p align="center"><sub>本地定时任务：每天 / 工作日 / 每周调度与飞书推送</sub></p>
    </td>
  </tr>
</table>

</details>

### Android 端（Kotlin + Jetpack Compose）

<table>
  <tr>
    <td width="33%" valign="top">
      <img src="docs/images/android-agent.png" alt="Android 端 AI 助手与子代理卡片">
      <p align="center"><sub>AI 助手：远程直连桌面 <code>tukad</code>、飞书会话同步与浏览器子代理卡片</sub></p>
    </td>
    <td width="33%" valign="top">
      <img src="docs/images/android-subagent.png" alt="Android 端浏览器子代理详情抽屉">
      <p align="center"><sub>子代理详情抽屉：Edge 扩展接管状态、18 步轨迹与截图预览</sub></p>
    </td>
    <td width="33%" valign="top">
      <img src="docs/images/android-stock-rank.png" alt="Android 端人气股票看板">
      <p align="center"><sub>人气股票看板：热度日变排行、公告热帖与「问 AI」一键分析</sub></p>
    </td>
  </tr>
</table>

---

## 系统架构

**一个 `tukad` 实例就是一个工作台。** 例如手机连到家里的电脑后，修改的是那台电脑的文件。桌面和手机打开同一实例的同一会话，就能看到同一份历史和待发队列。切换实例不会同步仓库或迁移任务。

```mermaid
flowchart LR
    Desktop["桌面端"] -->|"本机或远程"| D["目标实例 tukad"]
    IM["飞书 / 微信"] --> D
    Timer["定时任务"] --> D
    Android["Android"] -->|"直连或中继"| D
    D --> Models["模型与联网搜索"]
    D --> Tools["工作区工具与子代理"]
    D --> Data[("会话、队列与文件")]
    Android -->|"账号、股票与更新"| BFF["Android BFF"]
    Android -->|"实时行情"| Quotes["行情源"]
```

图中箭头表示调用关系。**AI 会话和附件不经过 Android BFF**；公网中继只转发加密流量，不运行 Agent。只用本机工作台无需部署中继、BFF 或 MySQL。

| 想了解什么 | 设计与实现 |
| :--- | :--- |
| `tukad` 怎样调用模型和执行工具？ | [Rust 执行时序与模块分工](docs/architecture.md#一轮对话如何执行) · [模型回放](docs/model-provider-replay.md) · [上下文压缩](docs/context-compaction.md) |
| 客户端怎样连到目标机器？ | [本机托管、直连、SSH 与中继](docs/architecture.md#实例连接) · [Relay V2 配对与授权](relay/README.md) |
| 两端同时发送，谁决定下一轮？ | [共享队列、侧聊与断线恢复](docs/session-run-controller.md) · [跨端回答与续跑](docs/hitl-question-recovery.md) |
| 子代理在哪里运行？能否并行？ | [工具与子代理](docs/architecture.md#工具与子代理) · [后台任务](docs/async-tasks.md) · [外部 Agent 复用](#外部-agent-复用) |
| 哪些数据在本机，哪些经过服务端？ | [实例存储与加密](docs/architecture.md#数据归属与加密) · [Android 请求分流](android-bff/README.md#android-请求分流) · [部署拓扑](docs/deployment.md) |

---

## 桌面端快捷键一览

| 功能 | Windows / Linux | macOS |
| :--- | :--- | :--- |
| 新建任务 | `Ctrl+N` | `⌘N` |
| 搜索任务（展开侧栏） | `Ctrl+K` | `⌘K` |
| 切换左侧项目栏 | `Ctrl+B` | `⌘B` |
| 展开 / 收起右侧检视器 | `Ctrl+Alt+B` | `⌘⌥B` |
| 关闭右侧检视器 | `Ctrl+Shift+B` / 空闲 `Esc` | `⌘⇧B` / 空闲 `Esc` |
| 后退 / 前进 | `Alt+Left` / `Alt+Right` | `⌘←` / `⌘→` |
| 打开偏好设置 | `Ctrl+,` | `⌘,` |
| 运行中排队 / 实时引导 / 换行 | `Enter` / `Ctrl+Enter` / `Shift+Enter` | `Enter` / `⌘Enter` / `Shift+Enter` |
| 停止当前运行 | `Esc` | `Esc` |

---

## 快速开始

完整环境依赖与多端联调说明见 [docs/local-development.md](docs/local-development.md)。

### 1. 桌面端与本地守护进程（`desktop/` + `crates/tukad-rs/`）

#### 开发模式运行

桌面端和无头服务使用同一个 [Rust `tukad`](docs/architecture.md#执行内核)，无需 Go 或 Google ADK。联调请使用独立的 `TUKA_DATA_DIR` 和 `TUKA_WORKSPACE_DIR`。

```bash
# macOS / Linux
chmod +x scripts/dev.sh scripts/bundle-macos.sh
./scripts/dev.sh
```

```powershell
# Windows (PowerShell)
.\scripts\dev.ps1
```

#### 更新通道（macOS / Windows / Android）

桌面端在「设置 → 通用与存储 → 应用更新」、Android 在「设置 → 应用 → 更新通道」选择：

- **稳定版**：只接收正式版，原有稳定版用户无需操作。
- **尝鲜版 Alpha**：同时接收 `X.Y.Z-alpha.N` 和正式版，更新更频繁，可能不稳定。

选择只保存在本机，切换会重新检查更新。切回稳定版不会降级或清除数据，等新版稳定版发布后即可更新。版本号、分平台标签和发布命令见[更新通道与发版](docs/deployment.md#33-android-与桌面端的更新通道)。

#### 桌面端更新下载线路

在「设置 → 通用与存储 → 应用更新」中选择下载线路，后台和手动下载共用该设置。默认「自动加速」依次尝试 `gh-proxy.org`、`ghfast.top`，均失败后直连 GitHub。也可固定单条代理或选择「直连」跳过公共代理。选择会保存，从下次下载生效；所有线路都沿用系统网络代理设置。

只有官方公开 Release 安装包会经第三方代理下载，代理可看到请求来源和安装包路径。版本检查和 SHA-256 校验信息仍来自 GitHub，检查更新需要能访问 GitHub API。自定义 `TUKA_UPDATE_RELEASES_URL` 不使用公共代理。安装包校验成功后仍需手动确认安装。

#### 打包自包含应用

- **macOS**：客户端与原生桌面操控（`mac-ctl`）最低支持 macOS 14.0。打包会自动内置 `rg` 与经 SHA-256 校验的原生 `agent-browser`，并在登录钥匙串创建/复用持久化签名证书 `Tuka Local Code Signing`（指纹固定在 `~/Library/Application Support/Tuka/codesign-identity`，也可通过 `TUKA_CODESIGN_IDENTITY` 指定），避免重编译后辅助功能/屏幕录制等 TCC 权限失效：

  ```bash
  ./scripts/bundle-macos.sh            # 生成 dist/Tuka.app
  ./scripts/bundle-macos.sh --install  # 生成并安装到 /Applications/Tuka.app
  open /Applications/Tuka.app
  ```

  从 [GitHub Releases](https://github.com/arloor-dev/tuka/releases) 下载对应架构的 `.dmg`，打开后将 `Tuka.app` 拖入 `/Applications`。只识别 ZIP 的旧版无法发现仅含 DMG 的更新；退出 Tuka 并用新版 DMG 覆盖安装一次，之后即可继续使用应用内更新。

  当前构建使用本地自签证书、未经 Apple 公证：首次打开若被 Gatekeeper 拦截，请在弹窗点「完成」后前往「系统设置 → 隐私与安全性」点「仍要打开」（旧版 macOS 也可在访达中右键 `Tuka.app` 选择「打开」）。成功启动后 Tuka 会自动清除隔离属性，之后可直接双击；应用内点击「立即重启并安装」时也会自动清理，失败则回滚。若仍无法打开，再在终端执行：

  ```bash
  xattr -dr com.apple.quarantine /Applications/Tuka.app
  ```

- **Windows**：自动内置固定版本 `rg.exe`、经 SHA-256 校验的原生 `agent-browser.exe`、`tukad.exe` 与 `win-ctl.exe`，并在打包前执行无外部 PATH 的回归检查：

  ```powershell
  .\scripts\bundle-windows.ps1          # 生成 dist\Tuka
  .\scripts\bundle-windows.ps1 -Install # 安装到本机并创建开始菜单快捷方式
  npm run release:windows               # 按 desktop/Cargo.toml 当前版本发布 Inno Setup 安装包
  ```

### 2. Android 原生客户端（`android/`）

在已被 `.gitignore` 忽略的 `android/local.properties` 中仅需配置 Android SDK 路径（AI 目标在 App 内添加后直连，**严禁**配置任何 `tukad` Token；发版脚本会解压扫描 APK 内所有 `classes*.dex` 并拦截残留密钥配置）：

```properties
sdk.dir=C\:\\Users\\<user>\\AppData\\Local\\Android\\Sdk
```

在仓库根目录执行构建、真机调试或正式发版：

```bash
npm run android:build:prod:debug   # 构建 prod debug APK
npm run android:debug:device       # 自动安装到已连接真机/模拟器并拉起（多设备可用 ANDROID_SERIAL 指定）
npm run release:apk                # 递增 versionCode、构建 release APK 并发布 GitHub Release
```

签名与发版细节见 [android/README.md](android/README.md)。

### 3. Android BFF（`android-bff/`）

`android-bff` 不会自动读取 `.env`，将 `.env.example` 拷贝为 `.env` 并导入当前 Shell 后运行：

```bash
cd android-bff
cp .env.example .env
# 编辑并导出环境变量（不设 DATABASE_URL 时为内存模式，不再内置默认 demo 账号，需通过 MOBILE_API_SEED_USERS 显式配置本地账号）
set -a && source .env && set +a
cargo run
```

默认按 `.env.example` 监听 `0.0.0.0:4560`（探活 `GET /healthz`）。完整接口清单与环境变量见 [android-bff/README.md](android-bff/README.md)。

### 4. 全平台品牌图标同步

Desktop / Android 图标均由单一数据源 [desktop/assets/tuka.svg](desktop/assets/tuka.svg) 派生（需 Python `Pillow` 与 `resvg-py`）：

```bash
python scripts/generate-icons.py
```

---

## 外部 Agent 复用

启动 Tuka 后，外部 Coding Agent（Antigravity、Claude Code、Codex 等）可直接复用本机 `tukad` 的浏览器与桌面操控子代理（共享模型配置、操控调度与中断机制）：

### 1. 复用已登录浏览器（CLI & Skill）

```powershell
# Windows（macOS 请使用 /Applications/Tuka.app/Contents/MacOS/tukad）
$tukad = Join-Path $env:LOCALAPPDATA 'Programs/Tuka/tukad.exe'
& $tukad browser run --url 'https://example.com' --tab-group '页面核验' --task '读取页面标题并确认后停止'
```

将 [browser-use/SKILL.md](browser-use/SKILL.md) 放入 `~/.gemini/config/skills/tuka-browser/SKILL.md` 即可在 Antigravity 中直接调用。

### 2. 复用原生桌面操控（CLI & MCP Server）

```bash
tukad computer-use status
tukad computer-use run --app Calculator --task '读取当前显示结果，不要点击或输入'
```

MCP 配置示例（`~/.gemini/config/mcp_config.json`，暴露 `computer_agent` 与 `computer_status`）：

```json
{
  "mcpServers": {
    "computer-use": {
      "command": "/Applications/Tuka.app/Contents/MacOS/tukad",
      "args": ["computer-use", "mcp"]
    }
  }
}
```

Windows 下将 `command` 替换为本机 `tukad.exe` 的绝对路径，或运行 `computer-use/install.ps1` 一键安装独立 Skill。详见 [docs/automation.md](docs/automation.md) 与 [computer-use/README.md](computer-use/README.md)。

---

## 专题文档

| 文档 | 内容概览 |
| :--- | :--- |
| [本地开发与多端联调指南](docs/local-development.md) | `daemon` / `desktop` / `android` / `android-bff` 全模块环境搭建、本地联调、全仓测试矩阵与图标生成 |
| [部署、发版与运维指南](docs/deployment.md) | 生产路由拓扑、WSL Buildx 规范、股票站 / Android BFF 部署、Android APK 发版与 Argo CD 同步 |
| [工作台、规则体系与技能指南](docs/workbench-and-context.md) | 三栏工作台操作、Project 快照、排队与实时引导、`ask_user`、`AGENTS.md`/`TUKA.md` 与 Skills 覆盖规则、托盘与自启 |
| [会话工作产物](docs/work-artifacts.md) | Plan 模式、方案修订与跨会话复用、Todo 进度条 |
| [三方模型 Provider 多厂商回放指南与接入规范](docs/model-provider-replay.md) | Responses 网关和原生 Gemini 的推理项、工具签名、参数兼容与回归验证 |
| [上下文压缩机制与配置](docs/context-compaction.md) | 压缩触发条件、缓存前缀、前台与闲时压缩 |
| [桌面时间线性能](docs/desktop-timeline-performance.md) | 长会话渲染、滚动行为与性能验证 |
| [后台桌面自动化](docs/background-automation.md) | macOS 后台操作的能力边界、回读与失败处理 |
| [浏览器与桌面操控自动化指南](docs/automation.md) | `browser_agent`（Browser Bridge 安装、页内接管、证据日志）与 `computer_agent`（三层后台策略、安全护栏、外部 CLI/MCP） |
| [飞书、微信、定时任务与长期记忆](docs/feishu-and-schedules.md) | 飞书机器人配对、跨渠道会话切换、定时任务调度与结果推送、Markdown 长期记忆 |
| [系统架构、存储模型与打包签名](docs/architecture.md) | 实例连接、会话运行、子代理与模型调用、数据目录、平台打包签名和两端时间线 |
| [独立股票站](https://github.com/arloor/stock-vite) | 人气排行、实时行情、自选股与独立部署 |
| [Android 端说明](android/README.md) & [Agent 客户端设计](android/docs/android-agent-client.md) | Android 构建、真机调试、签名发版、SSE 断线恢复与附件上传机制 |
| [Android BFF 接口参考](android-bff/README.md) | `/api/mobile/*` 路由清单、环境变量、鉴权续期与应用更新 |
| [原生桌面控制器参考](computer-use/README.md) | `win-ctl`（Windows Rust）与 `mac-ctl`（macOS Swift）独立安装、CLI 命令与安全护栏 |
| [Tuka Browser Skill](browser-use/SKILL.md) | 供外部 Agent 复用本机已登录 Edge 的 Skill 定义 |

---

## 目录结构

本仓库为不使用 Git Submodule 的统一 Monorepo：

- [`crates/tuka-harness/`](crates/tuka-harness/) 提供 Rust 执行内核，管理模型循环、提交确认、工具批次和恢复决策
- [`crates/tuka-runtime/`](crates/tuka-runtime/) 驱动内核，负责历史投影、模型请求、工具执行和恢复；[`tuka-agent`](crates/tuka-agent/) 组装主代理和子代理
- [`crates/tukad-rs/`](crates/tukad-rs/) 是守护进程入口，负责 HTTP/SSE 和会话调度，集成[模型适配](crates/tuka-provider/)、[工具](crates/tuka-tools/)、[存储](crates/tuka-store/)与[渠道](crates/tuka-channels/)
- `relay/`：可选的 Go 公网中继（`tuka-relay`，转发客户端与目标引擎之间的加密流量）
- `desktop/`：Rust GPUI + `gpui-component` 跨平台原生桌面应用（`tuka`）
- `android/`：Kotlin + Jetpack Compose 原生 Android 客户端（`tuka-android`）
- `android-bff/`：Rust Axum Android 移动端 BFF（`android-bff`，提供登录、自选股、人气榜、版本更新等接口）
- `computer-use/`：跨平台原生桌面操控引擎（`windows/` Rust `win-ctl`、`macos/` Swift `mac-ctl`，支持独立 CLI / Skill / MCP Server）
- `browser-use/`：面向外部 Agent 的 Tuka 浏览器操控 Skill（`SKILL.md`）
- `builtin-skills/`：内置技能（`agent-browser`、`computer-use`）
- `deploy/`：独立股票站、Android BFF 与公网中继的编排模板（`deploy/stack/`）
- `docs/`：专题文档与实机界面截图（`docs/images/`）
- `scripts/`：开发启动脚本、全平台品牌图标生成脚本（`generate-icons.py`）与 Windows / macOS 自包含打包脚本

---

## 验证与测试

新安装的桌面端默认加密会话库。已有数据库可从工作区设置启用加密，换机前请单独导出恢复密钥。详见[数据库加密、恢复和原生构建](docs/database-encryption.md)。

```bash
# 1. Rust 内核和守护进程
cargo test --manifest-path crates/tuka-harness/Cargo.toml --locked -p tuka-harness
python3 scripts/build-tukad.py test -- -p tukad-rs --test http

# 2. 浏览器扩展测试
node --test crates/tuka-tools/tests/control.test.cjs

# 3. 桌面端原生测试使用隔离的测试机
python3 scripts/test-desktop.py regression --suite unit

# 4. Rust Android BFF 单元测试（内置 SQLX_OFFLINE=true；如设置了 HTTP_PROXY 请先清空以避免拦截本地 TLS 测试）
cd android-bff
cargo test --locked

cd ..

# 5. Android 端单元测试与构建
cd android && ./gradlew testProdDebugUnitTest   # Windows 请使用 .\gradlew.bat testProdDebugUnitTest
cd ..
npm run android:build:prod:debug
```

---

## 许可证

[MIT](LICENSE)。Windows 版随附的 `vcruntime140.dll` 归 Microsoft 所有，不适用 MIT 许可，详见[运行库许可说明](desktop/third_party/msvc-runtime/LICENSE.txt)。
