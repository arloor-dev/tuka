# 本地开发与多端联调指南

本文档说明如何在本机搭建和联调 `tuka` Monorepo 内的四个核心模块：`daemon`、`desktop`、`android` 与 `android-bff`。

## 共享队列联调

daemon 默认启用共享队列；测试回退时在启动前设置 `TUKA_SESSION_RUNS_V1=0`，以 `/api/chat/capabilities` 的 `features.sessionRunsV1` 为准。只需要跑离线回归时不必启动日常工作台或修改其数据目录。`python3 scripts/test-desktop.py regression --suite session-runs stream terminal` 走原生测试机；`python3 scripts/test-session-runs.py --serial emulator-5576 --process --desktop macos` 使用已经启动的**专用空白模拟器**（替换 serial），会安装、强停和卸载 debug 测试包。测试自动创建独立数据库和临时凭据，勿在个人设备上运行或分享交接文件。详见[协议、混合版本和验收矩阵](session-run-controller.md)。

联调时在一个本机会话复制指定版本路径，到同一目标的新会话按路径读取；确认退出 Plan 不触发模型、旧路径不随修订改变。详见[会话工作产物](work-artifacts.md)。

---

## 1. 环境准备

| 模块 | 必备工具 | 说明 |
| --- | --- | --- |
| [`crates/tuka-harness/`](../crates/tuka-harness/) | Rust stable（2024 edition）与 Cargo | 独立工作区和锁文件，提供静态库与离线测试 |
| `daemon/` | [Go 1.26.12+](../daemon/go.mod)、Rust 和 CGO | 本地和无头引擎均链接 Rust。首次构建及每次修改内核后，手工运行 Go 命令前先执行 `python3 scripts/build-tukad.py prepare`，参见[目标工具链](database-encryption.md#原生依赖和构建) |
| `desktop/` | Rust stable + Cargo | Windows 需 MSVC 工具链；macOS 需 Xcode Command Line Tools |
| `android-bff/` | Rust stable + Cargo | `.cargo/config.toml` 默认开启 `SQLX_OFFLINE=true`，无 MySQL 也可编译测试 |
| `android/` | JDK 17 + Android SDK (API 36) + adb | 在 `android/local.properties` 配置 `sdk.dir` |
| 图标生成 | Python 3 + `Pillow` + `resvg-py` | 运行 `python scripts/generate-icons.py` 同步全平台图标 |

---

## 2. 桌面端与本地守护进程（`desktop/` + `daemon/`）

一行命令同时编译 `tukad` 并启动原生桌面端：

```powershell
# Windows (PowerShell)
.\scripts\dev.ps1
```

```bash
# macOS / Linux
chmod +x scripts/dev.sh
./scripts/dev.sh
```

- 桌面端自动通过随机空闲 Loopback 端口 + stdin 32 字节 Bearer Token 托管 `tukad`。
- 并行调试多实例时，可设置 `TUKA_DATA_DIR` 指向临时目录（或 `TUKA_ALLOW_MULTI_INSTANCE=1`）。
- 桌面端可在「设置 → 远程访问」开启远程监听并展示 `tuka://connect?...` 二维码，供 Android 端扫码直连本机 `tukad`。

### macOS 预编译依赖

`desktop/macos/credentials/prebuilt/` 随 Git 分发 `arm64` 和 `x86_64` 的未签名 XPC helper。打包时，`scripts/build-credential-helper.sh` 先校验源码和产物的 `SHA256SUMS`，再复用本机签名缓存或使用固定证书签名。主程序内的 XPC 客户端 `client.m` 仍从源码构建。

仅在修改 XPC 服务、共享协议或 plist 时从仓库根目录重建。核对差异后将源码、清单与产物一并提交。重新编译可能让旧钥匙串条目重新要求授权。

```bash
bash scripts/rebuild-macos-prebuilts.sh credentials
caffeinate -diu bash scripts/test-credential-helper.sh
```

XPC 只入库未签名的 Mach-O，签名私钥和缓存留在构建机。首份 arm64 基线来自已核验签名的 `fab389b` 构建（SDK 15.5），在副本上去掉签名以保留原始机器码；不要为了换机或升级 SDK 重建它。换机仍需迁移原签名身份，详见[架构说明](architecture.md)。

### macOS 可选界面字体

`scripts/bundle-macos.sh` 在签名前将 13 个静态 TTF 和三份许可文件放入 `Tuka.app/Contents/Resources/fonts/`。默认使用系统字体，不注册随包字体。首次在「设置 → 通用与存储 → 外观 → 界面字体」选择「荣耀黑体」时，Tuka 通过 CoreText 为当前进程注册 Inter、JetBrains Mono 和 HONOR Sans CN。切回系统字体立即生效，注册随进程退出而释放。

「荣耀黑体」使用 HONOR Sans CN。中英文正文均为 Light 300，普通界面 400，正文强调 500，标题和表头 600，标题和表头内的粗体 700。

开发态在仓库根目录运行一次 `python3 scripts/bundle-macos-fonts.py`，再运行 `./scripts/dev.sh`。脚本将校验过 SHA-256 的官方压缩包缓存到 `desktop/target/bundle-tools/`，并将字体和许可提取到其 `fonts/` 子目录。自定义 Cargo 输出目录时，传入对应的目标路径，例如 `python3 scripts/bundle-macos-fonts.py "$CARGO_TARGET_DIR/bundle-tools/fonts"`。缺少字体时，未匹配的部分回退到系统字体。

### GPUI 依赖与离线 UI 回归

从仓库根目录运行 `python3 scripts/test-desktop.py smoke`；按模块重测如 `python3 scripts/test-desktop.py regression --suite selection table quote`。环境、全部套件和验收标准见[桌面端测试规范](../desktop/references/desktop-app-testing.md)。macOS 只在 `ssh macmini` 执行，Windows 通过 `ssh windows` 进入交互用户会话。

`desktop/Cargo.lock` 锁定官方 `gpui` / `gpui_platform` 0.3.0 和 `gpui-base`、`gpui-component`、`gpui-kit-assets`、可选的 `gpui-kit` 1.1.0。生产窗口仍由 `window_host` 管理，不通过 Kit Driver 开窗。Kit 的 `gpui-pre` 兼容特性和传递的宏包不代表进程中存在两个运行时。升级时检查 `cargo tree --locked -d` 和 `cargo tree --locked -e features -i gpui`，不要删除锁文件重新解析全部依赖。

首次在各原生平台执行 `cargo fetch --locked` 后，以下是测试机 `desktop/` 目录中的底层命令，供定位问题时单独使用：

```sh
cargo check --locked --offline --all-targets --features timeline-bench
cargo test --locked --offline
cargo test --locked --offline --features timeline-bench
cargo test --locked --offline --no-default-features
cargo build --locked --offline --features ui-driver
# macmini 手工运行；统一入口已自动保持唤醒
caffeinate -diu python3 ../scripts/test-desktop-ui.py --binary target/debug/tuka
```

Windows 使用交互式用户会话和 `python ../scripts/test-desktop-ui.py --binary target/debug/tuka.exe`，不能在 SSH 服务的 Session 0 直接做前台验收。macOS 需要已解锁的图形会话。脚本只用 Python 标准库，向子进程传入 `--ui-driver` 和 `GPUI_KIT_DRIVER=stdin`，按窗口 ID 区分两个合成工作台。缺少显式启用、未编译 `ui-driver` 或非 Debug 时，传入该参数应退出 2，不回退到正常启动。不要给真实工作台启用调试通道。

Driver 不启动守护进程、不读取真实会话；搜索、提问、字段校验、代码复制、主题和灯箱使用离线数据。脚本检查窗口隔离、命令错误和超时，正常场景必须退出 0。`id:` 匹配元素路径末段，不等同于 `accessibility_id`；Driver 不能替代系统辅助功能、真实 IME 或 Release 性能回放。回放命令与验收限制见[时间线性能文档](desktop-timeline-performance.md)。

默认 `code-highlighting` 为已稳定的 Rust、Go、Python、JavaScript、TypeScript、Bash、JSON 代码块异步着色；流式尾部、未知语言、超预算或解析失败保留原词法着色。`cargo build --locked --offline --release --no-default-features` 可独立对照旧着色路径。`TUKA_TIMELINE_RENDERER=legacy` 则只切换时间线渲染器，不关闭高亮。两种开关都不需要修改守护进程。普通 Release、`timeline-bench` 与 `ui-driver` 分别构建并留存，不把回放产物用于发布。

### 设置保存与热更新

`PUT /api/chat/settings` 与 `PUT /api/chat/settings/model-choice` 在保存前准备新的运行时，持久化成功后发布。后者只允许改模型、思考强度和默认提供商，不会顺带加载手改的连接或目录。SQLite 中的模型选择按鉴权配置分别保留，优先于启动时从文件和环境变量解析出的模型。桌面端以服务端 `restartRequired` 为准。

- **下一轮生效**：模型与思考强度、供应商增删、密钥与地址、OpenAI 鉴权与账号、Gemini Vertex / AI Studio、搜索方式及其借用的连接、输入输出预算和压缩策略。正在运行的请求继续使用原来的模型栈；退出 OAuth 会撤销账号，旧请求之后再取凭据会失败，不会改用其他账号。
- **新会话生效**：默认工作目录与默认供应商。已绑定的目录、项目、提供商和显式会话模型不会被改写。移除已有会话的提供商后，续聊会报不可用，不会静默改投其他提供商。
- **渠道**：飞书私聊权限和群白名单不需要重连；更换应用凭据、清空凭据或模型从无到有、从有到无会异步调整连接。保存成功只说明本地配置已应用，不保证上游鉴权成功；连接状态以飞书状态接口为准。微信、定时任务与独立自动化任务也读取当前运行时。
- **仍需重启**：长期记忆总开关、进程级启动参数及环境变量。`config.json` 没有文件监听；手工编辑后请重启，避免与客户端保存并发操作。环境变量覆盖项仍按启动时的优先级解析。

### 远程实例联调与恢复

- 给测试客户端和各个引擎设置**不同的** `TUKA_DATA_DIR`，监听只用独立的回环端口。测试可设 `TUKA_BROWSER_RELAY_ADDR=127.0.0.1:0` 避免占用日常实例的浏览器桥接端口。`TUKA_DAEMON_URL` / `TUKA_DAEMON_TOKEN` 仍是兼容的外部启动模式，非托管，不是添加多个远程窗口的入口。
- 目标 Desktop 开启「远程访问」后，在客户端「实例管理」填地址或导入配对串。SSH 需要系统 `ssh`、已信任的主机和免交互认证，服务端须允许 TCP 转发；可先用 `ssh -o BatchMode=yes -o StrictHostKeyChecking=yes <别名> true` 检查支持该命令的测试主机。SSH 端口不是服务端口；默认服务端口是 `18789`。无需把远端监听暴露到公网。不要使用内部 Sidecar 的随机端口。
- `GET /healthz` 只能判断服务可达。连接成功需通过带凭据的能力探测和模型读取，模型列表可为空。直连或 SSH 检查 `instanceManagementV1`、`permissions` 和代理的 Authorization 转发。实例 Token 外借后务必轮换。
- 公网中继 V2 的所有已配对设备均可管理实例，无须重新配对。若桌面端仍只读，更新目标 `tukad` 和连接端桌面程序后重新连接，检查设备 Bearer 返回的 `permissions`。中继不使用 `Tuka-Instance`，不按客户端名称授权。请在目标本机生成新配对码、撤销不可信设备或重置共享 Token。
- **401 / 身份变更**：先打开本机窗口，关闭对应远端窗口后编辑连接、重填 Token。若地址已被另一台实例复用，请新增连接而非恢复旧会话。凭据库不可用时只用一次，不在 JSON 或日志中保存 Token。TLS 和主机密钥错误应先核对证书、域名或主机指纹，不要关闭校验。
- **设置冲突或未生效**：409 时保留草稿，核对并刷新目标配置后再提交。环境变量优先项需在目标环境调整。OAuth 回传只允许 HTTPS、SSH 或回环；登录需在发起桌面的浏览器完成。更改监听、Relay 或轮换前保留目标本机访问途径，若断连或回执丢失，从目标本机恢复监听并重新配对。
- **忙碌或重启结果不明**：完成运行和待答问题后再确认重启。60 秒内未验证新代次，先重连、检查目标服务日志、配置和监听状态，不要连续发重启请求。独立服务、无头容器或旧版宿主用原服务管理器重启。消息提交中断也先核对会话，避免重复执行。

从仓库根目录在隔离的 macOS 测试环境验证真实引擎（Windows 请相应改用 `.exe`）：

```bash
mkdir -p desktop/target/debug
python3 scripts/build-tukad.py build --debug --output desktop/target/debug/tukad
(cd desktop && TMPDIR=/private/tmp TUKA_BROWSER_RELAY_ADDR=127.0.0.1:0 \
  TUKA_DAEMON_BIN="$PWD/target/debug/tukad" cargo test --locked --offline api::client::connection)
```

上述测试覆盖受管重启、无头权限与双目标同名会话。默认不连接真实 SSH 主机，系统凭据库、跨机转发及各平台原生窗口需另行验收。

### 桌面端模型列表与思考等级

桌面端启动或保存模型配置后，自动加载已启用的 OpenAI、Grok、DeepSeek、OpenCode Go、Gemini 和三方 Responses API 模型目录。「设置 → 模型」仍可手动刷新或使用临时 Key 测试。拉取不修改配置，也可以继续手填模型名。修改 OpenAI、Grok Base URL 或 Vertex AI 连接参数时先保存，再拉取。旧配置未指定 `thinkingLevel` 时，OpenCode Go 和三方连接使用模型默认，其他内置提供商沿用 `high`；“模型默认”表示不指定思考等级。

- DeepSeek 固定 `deepseek-flash`，使用已配置的连接读取 `/models` 的 `context_window`、`max_output_tokens` 和 `effort`。没有配置密钥时只提供本地思考等级。
- OpenAI API Key 使用配置的 Base URL；ChatGPT 登录模式只请求 OpenAI 官方接口。Gemini 按当前选择的 Google AI Studio 或 Vertex AI 身份分页查询。
- **Grok 密钥去向**：只请求当前生效的 Base URL 下的 `/models`（`GROK_BASE_URL` 优先于保存的设置，均为空时默认 `https://api.x.ai/v1`）。不跟随重定向，不跨地址回退。
- 优先使用上游声明的思考等级。Grok 优先读取 xAI 的 `capabilities.reasoning_effort` 和 `capabilities.default_reasoning_effort`，兼容旧网关的 `reasoning_efforts`。部分内置接口只提供模型 ID 或思考能力标记时按模型系列推断，界面标注“推断”；Gemini 2.5 的低、中、高分别对应 1024、4096、16384 个思考 token 的预算。

管理接口 `POST /api/chat/settings/models` 接收 `provider`（`deepseek`、`opencode-go`、`openai`、`openaiOAuth`、`grok`、`gemini`、`googleAiStudio`、已保存的连接 ID 或草稿类型 `third-party-responses`）和可选的临时 `apiKey`。本机管理员和直接持有实例 Token 的管理请求可调用；普通远程 Bearer 不能提交临时凭据。`GET /api/chat/models` 仍返回已配置的运行时列表。

桌面端自动请求带 `preferCache: true`，优先读取 `config.json` 同级 `model-catalogs/` 中的目录。每个认证来源保留一份，按连接和凭据指纹校验，不保存密钥或上游原始响应。缓存 6 小时后先展示旧目录，再后台刷新（`refreshAfterSeconds` 为剩余秒数）。失败保留上次成功结果，60 秒后重试。临时 Key 不读写缓存。运行时同连接的并发查询合并，冷启动最多等待 5 秒，过期时先用旧数据并异步刷新，失败后 30 秒内不重复探测。

目录项 `tokenLimits` 可包含共享窗口 `contextWindow`、独立输入上限 `inputTokenLimit` 和输出上限 `outputTokenLimit`。OAuth 使用 `context_window` 而非 `max_context_window`；Grok 使用 `context_length`，不能把长上下文计价分界当作上限。共享窗口扣除实际设置的最大输出，独立输入额度不重复扣减；两者并存取更小值。可用 `model_budget_resolved` 和 `worker_budget_resolved` 日志核对实际预算；`source` 区分 remote、cached、builtin、configured 和 fallback。

在桌面端输入框下方点击模型名，直接在当前提供商内切换，不触发网络请求。旁边的「思考」菜单可单独调整强度；「模型默认」让上游决定强度，「跟随设置」则恢复该提供商在设置中的模型和强度。切换随下次发送保存到当前会话，不影响全局设置、其他会话、正在执行的回复或实时引导。排队消息保留入队时的选择。

本机 `POST /api/chat/run_sse` 的 `model` 仍表示会话创建后不可更改的提供商，另可传 `chatModel: {"id":"模型 ID","thinkingLevel":"low"}`。省略时沿用会话选择，传空对象恢复跟随设置。本机 `GET /api/chat/models` 的各条目提供 `chatModel` 运行时默认值，`GET /api/chat/sessions/{id}` 顶层仅在会话有覆盖时返回 `chatModel`。旧客户端无需改动。

### OpenCode Go

1. 在桌面端「设置 → 模型 → OpenCode Go」填写已开通 Go 的工作区 API Key，保存后在新对话选择 OpenCode Go。无需修改 OpenAI 或 DeepSeek 的模型配置。使用 DeepSeek 时，在 [OpenCode 工作区隐私设置](https://opencode.ai/docs/console/go/) 的「地区」中开启 **允许使用托管在中国的模型**（该页面没有单独的 Global 选项）。
2. 模型留空默认使用 `deepseek-v4.1-flash`，也可从目录选择其他支持工具的 Go 对话模型。图片支持以具体模型的目录声明为准；未取得目录时仅默认 Flash 可用图片。切换模型时也会检查实际回放的历史图片，目标模型不支持时保留原模型和对话记录。目录不代表当前工作区一定有权调用。命令行可通过 `OPENCODE_API_KEY`、`OPENCODE_MODEL` 配置；提供商 ID 和 `config.json` 配置节均为 `opencode-go`，网关地址固定。
3. 思考强度按目录声明校验。目录提供默认等级时，选择该模型会使用该等级。未指定等级或旧配置的等级不再受支持时，由模型自行决定。
4. 与 DeepSeek、三方连接共用[联网搜索设置](#统一联网搜索)。
5. 配置密钥后，打开「设置 → 模型」或恢复窗口时自动查询套餐用量（30 秒内重复打开不重复查询）。模型页可见时约每 5 分钟更新一次，离开页面或隐藏窗口后暂停。点击「刷新套餐用量」可立即查询；刷新失败时保留上次成功的数值并标注失败。模型页同时以相对倒计时显示 5 小时、周、月三个时间段距重置还需等待的时间（如「2 小时 15 分钟后」「3 天 4 小时后」，不足 1 分钟显示「即将重置」）。管理接口 `GET /api/chat/settings/opencode-go/usage` 只返回 5 小时、周、月三个已用百分比和上游的 `resetsAt` 重置时间，不转发现有其他上游响应字段，仅限本机管理员和已授权的实例管理请求。是否允许额度用尽后使用余额，取决于 OpenCode 工作区设置。

### 三方 Responses API

在桌面端「设置 → 模型 → 三方 Responses API」点击「＋ 添加连接」，无需选择供应商类型。填写含版本路径的 HTTPS 根地址（仅回环允许 HTTP），不要附加 `/models`、`/responses`、查询参数、片段或账号信息。**回环地址指运行 `tukad` 的主机**，不是打开设置的设备。

1. 填写唯一名称和该端点自己的 Bearer API Key。点击「拉取模型」默认只请求 `GET {根地址}/models`（填了「模型目录 URL」则请求该自定义地址），不会保存草稿或测试推理。按名称或 ID 筛选模型；目录不可用时可手填完整 ID，按纯文本、自动强度和配置预算使用。目录可见不代表账户有权限调用流式 `POST {根地址}/responses` 或工具；不降级为 Chat Completions。
   选中模型后自动显示目录声明的共享上下文、最大输入和最大输出。共享上下文由输入与输出共用，不等同于独立输入上限。显示值不会写入连接配置，也不代表单次请求的实际预算。如需限制该连接的用量，点击「设置本地上限」；本地限制不能放宽模型上限，点击「恢复自动」并保存即可清除。
   - **自定义模型目录 URL（`catalogUrl`，可选）**：用于根地址下没有可用 `/models`、或模型目录托管在其他接口/静态 JSON 地址的服务（例如火山方舟 Agent Plan 的 `https://ark.cn-beijing.volces.com/api/plan/v3` 不接受用套餐专属 Key 查询 `{根地址}/models`）。填写完整的 HTTPS URL（仅回环允许 HTTP；可带查询参数；不允许账号信息、片段或反斜杠）。拉取时发送 `GET {catalogUrl}`，不跟随重定向。目录格式按 `baseUrl` 判断（通用 / Kimi Code / OpenCode Go）。查询参数不会写入目录诊断日志，但完整地址会保存到配置并显示给管理端，请勿在 URL 中嵌入长期密钥。
   - **目录鉴权**：同源（协议、主机、有效端口相同）使用连接的 Bearer Key；跨源默认匿名，包括未设置授权的历史连接。仅对可信目录开启「向此跨源目录发送连接的 API Key」（`catalogSendKey: true`）。通过设置更换目录地址时不会继承旧授权；手动编辑配置文件时请同时检查该字段。切换授权或目录会使旧缓存失效，清空地址恢复默认目录。推理仍发往 `{baseUrl}/responses`。
   - **草稿和远程管理**：匿名目录可直接预览；鉴权草稿预览需手动填写 Key，不读取已保存的密钥。远程管理已有密钥的连接时，新增鉴权目录（包括给原匿名目录开启授权）须同时换用不同的新密钥或清空旧密钥；关闭授权、换成匿名目录或恢复默认目录不要求换钥。
2. 「自动」不发送 `reasoning`，服务端默认提示不是显式选择。「关闭」发送 `none`。只有目录声明了推理参数但缺少档位枚举时才推断低、中、高；部分模型可能不支持，遇参数错误可改回自动。显式空枚举、无声明时只提供自动；仅明确声明 `image` 才允许图片。
3. 如上游网关原生支持服务端联网搜索（如 Kimi Code Responses API），可在该连接中开启「服务端工具：`web_search`」（对应 `config.json` 中连接的 `hostedTools: ["web_search"]`），开启后直接发送托管 `{"type":"web_search"}` 并跳过本地统一搜索函数，避免同名工具冲突。
   - **按模型合并服务端工具**：仅自定义 `catalogUrl` 中每个模型的 `hosted_tools` 数组生效。例如 `{"id":"example","hosted_tools":[{"type":"web_search","sources":["doubao"]},{"type":"code_interpreter","container":{"type":"auto"}}]}`。各对象按目录顺序进入主对话的 Responses `tools`，参数由客户端随请求发送，不需要模型填写。请只使用可信目录；参数会保存在本地目录缓存并传给推理服务，不要写入密钥。
   - 模型声明了 `web_search` 时，使用该完整对象，不受连接开关影响。字段缺失、空数组、仅声明其他工具时，连接开关开启则追加默认 `{"type":"web_search"}`，关闭则保留本地统一搜索。不会同时声明同名本地和服务端搜索。不会改动其他模型或子代理的工具权限。
   - `type` 不可重复。仅用于服务端工具，不支持添加本地函数、客户端执行工具或远程 MCP。除已支持的搜索外，其他类型按上游协议透传声明并识别标准 `<type>_call` 状态；不自动实现特定工具的文件下载、产物展示或私有回放协议。模型目录内容更改后，手动「拉取模型」可刷新缓存。
4. 保存后可设为默认，桌面和 Android 按连接名称选择。管理界面只显示是否有密钥，留空保留原值；Android 不管理密钥。改名或同地址换钥保留会话绑定。更换地址须新建并重新填密钥，旧会话不会迁移。停用或删除后旧会话可查看、不能续聊；若还有其他可用连接，请先或同时指定另一默认。删除最后一个连接后仍可打开设置。

### OpenCode Go 与三方连接的思考展示

展开「执行过程」可查看网关返回的思考文字或摘要。选择「高」等明确的思考强度时，主对话会主动请求摘要。如果网关明确拒绝摘要参数，Tuka 会保留思考强度并移除摘要参数重试。「自动」和「关闭」不主动请求摘要。

如果只看到「思考 201」这类数字，说明上游报告了思考 Token 用量。网关只返回用量或密文时没有文字可展示。排查时请对照[思考展示与用量统计](model-provider-replay.md#思考展示与用量统计)。若工具执行后报缺少签名，参阅[多厂商回放指南](model-provider-replay.md)中的第二轮请求示例。

### 统一联网搜索

DeepSeek、OpenCode Go 和合并后未启用服务端 `web_search` 的三方模型共用「设置 → 模型 → 联网搜索」。新配置按 **DeepSeek 独立搜索 → Grok → OpenAI → Gemini** 依次选择首个启用且已配置的来源。可调整顺序或逐项禁用；全部禁用或未配置时仍能聊天。查询由选中服务处理，可能消耗该账户额度；单次调用失败不会把查询再发给下一家。DeepSeek 独立搜索用 DeepSeek 自己的地址和密钥请求 `/v1/tools/search`，其余使用对应内置连接（包括当前 OpenAI 登录或 Gemini 模式）。内置 Grok、OpenAI、Gemini 以及开启了服务端 `web_search` 的三方连接不受此顺序影响。

`config.json` 的 `webSearch.sources` 按优先级包含 `deepseek_native`、`openai`、`gemini`、`grok` 各一次，每项为 `{"id":"openai","enabled":true}` 这样的对象。未保存统一设置时，单份或一致的旧偏好会沿用：`deepseek_native` 仅启用独立搜索，`hosted_model` 仅启用原顺序的三项托管搜索。若两份偏好冲突，原连接各自沿用旧策略，三方连接用新默认；可在设置中采用任一旧方案或新顺序。首次显式保存统一策略后，旧 `webSearchMode`、`webSearchPriority` 及 `DEEPSEEK_WEB_SEARCH_MODE`、`DEEPSEEK_WEB_SEARCH_PRIORITY` 环境变量不再生效，旧客户端写旧策略会收到冲突提示。

### 在本机设置 MCP 服务

打开托管本机守护进程的桌面端，进入「设置 → MCP 服务」。可以用「添加服务」输入 ID 和启动命令或地址，也可以选择「导入 JSON」。下面的路径和地址都是示例，使用前换成已核实的服务。

```json
{
  "mcpServers": {
    "docs": {
      "command": "/absolute/path/to/docs-server",
      "args": ["--stdio"],
      "env": {"DOCS_KEY": "${env:DOCS_KEY}"}
    },
    "issues": {
      "type": "streamable-http",
      "url": "https://mcp.example.com/mcp",
      "headers": {"Authorization": "Bearer ${env:ISSUES_TOKEN}"},
      "disabledTools": ["delete_issue"]
    }
  }
}
```

1. 预览、保存。新配置默认禁用。ID 是固定路由键，同名服务要单独编辑或更换 ID。编辑时保留 `keepArgs` 和 `keepEnv`、`keepHeaders` 中的键可沿用已存值。替换参数时设置 `keepArgs: false` 并完整填写 `args`，更换凭据时从保留清单移除该键并在对应对象中赋值。
2. 选择「管理」，核对命令、参数、目录和目标地址。不确定被隐藏的参数时先完整重填。**仅测试一次也会运行程序或连接目标**，测试完成即断开。只有信任来源后才点击「信任并启用」。该服务已有和以后新增的工具默认都可被普通会话使用，列表中可以逐项禁用。
3. 在连接同一实例的桌面或 Android 会话询问「列出 issues 服务的工具」。展开执行记录查看详情。若显示「结果未知」，先向目标服务核实执行状态，避免重复写入。禁用无法撤销已派发的操作，也不会清除历史。
4. 启动失败时优先使用可执行文件绝对路径，Windows 可显式指定 node.exe 和脚本参数。HTTP 仅允许 HTTPS 或回环 HTTP，不能包含用户信息、查询参数或重定向。暂不提供 OAuth 登录和独立 SSE 传输。初始化默认 15 秒，调用默认 60 秒，可用 `startupTimeoutSeconds` 和 `timeoutSeconds` 调整。
5. 变量引用仅支持在 env 和 headers 值内使用。GUI 进程不一定能读取登录 shell 的变量，守护进程和模型的内部凭据不可引用。认证失败时检查启动环境及授权范围。静态值会写入本机受限文件，避免在命令、参数、URL、会话或仓库里填写密钥。
6. 若配置损坏，请先停止桌面守护进程并备份 `<data_dir>/mcp.json`，修复后重启。Unix 数据目录应为 0700，文件为 0600。目录缓存 `mcp-catalog.json` 可丢弃。

新会话首次加载 MCP 目录时会看到已发现服务的完整描述、指导和所有未禁用工具的说明。工具参数定义在查询时提供。长说明会增加上下文用量。升级前的截断缓存无法恢复原文，使用环境变量引用的服务也不会把目录写入磁盘。如果没有完整缓存，在「管理」中点击「刷新工具」后新建会话即可。普通续聊保留原目录，压缩后会重新注入。

### 已修复问题与诊断：macOS 外接屏唤醒后界面不重绘 / 会话加载排查

**已确认根因与修复（2026-12-08）**

- **现象**：macOS 外接显示器休眠唤醒后，切换会话、滚动等操作界面不刷新（画面停在旧会话或「正在恢复任务上下文…」），只有按键（`draw_after_input`）、切窗口再切回（`windowDidBecomeKey:`）或缩放窗口（`display_layer`）才会同步强刷一帧。实测期间 `tukad` 返回 `session_detail` 仅 8–50ms，桌面主线程 97% 空闲，但 `CADisplayLink` 回调次数为 0。
- **根因**：`gpui-pre 0.3.15` 在 macOS 14+ 改用 `NSView.displayLinkWithTarget:selector:`（Zed PR #67486）且整个窗口生命周期只创建一次；外接显示器深睡唤醒时 macOS 重建内部显示对象但沿用同一个 `CGDirectDisplayID`，导致原 `CADisplayLink` 永久绑定到失效对象不再触发。同时，[`app_shell.rs`](../desktop/src/ui/app_shell.rs) 此前将所有 `session_loading`（包括已完成会话切换和任务结束后的自动重载）统一显示为「正在恢复任务上下文…」并附带运行态排队/引导提示。
- **修复**：
  1. 将 `desktop/` 依赖升级至 `gpui-pre 0.3.16`（包含 Zed PR #67878：窗口从遮挡恢复可见时重建 `CADisplayLink`）与 `gpui-component 0.13.0` 套件。
  2. 在 `app_shell.rs` 中区分「加载会话」与「运行中任务」：已完成会话的同会话静默重载不展示状态条，切换非运行会话仅提示「正在加载会话…」且隐藏运行态快捷键提示。

**双端会话加载与首屏诊断日志**

数据目录（macOS 默认 `~/Library/Application Support/tuka`，可通过 `TUKA_DATA_DIR` 覆盖）下内置了关联诊断日志，即使控制台设了 `RUST_LOG=warn`，macOS 独立文件日志层仍会记录以下 `INFO`/`WARN` 事件（超过 200ms 升级为 `WARN`）：

- **会话切换耗时**：在 `logs/desktop.log` 中查找 `tuka::session_load`（含 `total_ms`、`http_ms`、`json_decode_ms`、`replay_ms`、`seed_images_ms`、`gpui_queue_ms`、`gpui_update_ms`、`trigger=navigation|reload`、`outcome`），并用 `request_id` 关联 `logs/tukad.log` 的 `session_detail`（含 `total_ms`、`stored_session_ms`、`session_lock_wait_ms`、`sqlite_pool_wait_ms_delta`、`projection_ms`、`response_write_ms`）。
- **窗口首屏初始化耗时**：在 `logs/desktop.log` 中按同一 `window_id` 查看 `tuka::bootstrap`（`operation=models` / `session_list`）。
- 若两端日志均显示快速提交但屏幕仍未刷新，可使用 `sample <tuka_pid> 10 1` 检查主线程是否缺少 `display_link_frame` 回调或阻塞在 `-[CAMetalLayer nextDrawable]`（参见上游 Zed Issue #67699）。

---

## 3. Android BFF 本地开发（`android-bff/`）

`android-bff` 不会自动读取 `.env` 文件，需先导入到当前 Shell：

```powershell
cd android-bff
Copy-Item .env.example .env
# 编辑 .env：设置独立的 MOBILE_API_SECRET；使用内存仓库时按需配置 MOBILE_API_SEED_USERS
Get-Content .env | ForEach-Object {
  if ($_ -match '^\s*#' -or $_ -notmatch '=') { return }
  $k, $v = $_.Split('=', 2)
  Set-Item -Path "Env:$($k.Trim())" -Value $v.Trim()
}
cargo run
```

- 不设 `DATABASE_URL` 时使用内存仓库（运行时不内置默认 `demo` 账号，需通过 `MOBILE_API_SEED_USERS` 配置本地账号）。
- 设了 `DATABASE_URL` 时连接 MySQL，与独立股票站共用 `users` / `user_stock` 表。
- 默认监听 `HOST=0.0.0.0`、`PORT=4560`（`.env.example`），方便 Android 模拟器经 `http://10.0.2.2:4560` 访问；探活：`GET http://127.0.0.1:4560/healthz`。
- 修改 SQLx 编译期校验查询后，需连真库执行 `SQLX_OFFLINE=false cargo sqlx prepare -- --all-targets` 刷新 `.sqlx/` 缓存。

---

## 4. Android 端本地开发（`android/`）

### 配置本地 SDK

编辑已被 `.gitignore` 忽略的 `android/local.properties`：

```properties
sdk.dir=C\:\\Users\\<user>\\AppData\\Local\\Android\\Sdk
```

> Tuka AI 连接目标在 App 内手动添加或通过 `tuka://connect` 配对后直连，切勿在 `local.properties` 或 `gradle.properties` 中注入任何 `tukad` Token。

### 构建与安装调试

默认配置指向线上 BFF（`API_BASE_URL=https://tuka.arloor.com/mobile-api`）。在仓库根目录执行：

```bash
# 构建 prod debug APK
npm run android:build:prod:debug

# 构建并安装到已连接真机（或模拟器），自动拉起 com.arloor.tuka.debug
npm run android:debug:device
```

多台设备同时连接时，通过 `ANDROID_SERIAL=<serial>` 指定设备。

### 指向本机 `android-bff` 联调

`android/app/build.gradle.kts` 中 Gradle 工程属性优先于 `gradle.properties`，可通过环境变量临时覆盖（不要加 `/mobile-api` 前缀）：

```powershell
$env:ORG_GRADLE_PROJECT_API_BASE_URL = "http://10.0.2.2:4560"
npm run android:debug:device
```

---

## 5. 全仓测试与校验矩阵

[执行内核](../crates/tuka-harness/README.md)包含旧版配对、模拟服务、只读会话回放和发布前检查的独立入口。`build-tukad.py` 的 `prepare`、`test` 和 `build` 均会编译目标静态库，并刷新 Go 链接缓存。

```powershell
# 1. 独立内核与 Go 宿主
cargo test --locked --workspace --manifest-path crates/tuka-harness/Cargo.toml
python scripts/build-tukad.py prepare
cd daemon
# adkcontextcompact 是独立模块，父模块 ./... 不覆盖它
go -C adkcontextcompact test -gcflags="all=-N -l" ./...
go test -gcflags="all=-N -l" ./...
go test -gcflags="all=-N -l" -race ./internal/work ./internal/runtime ./internal/model/adkbridge ./internal/telemetry
go test -race -gcflags="all=-N -l" ./internal/subagentrun ./internal/controlrun ./internal/browseragent ./internal/computeragent ./internal/api ./internal/harness
node --test internal/browseragent/tests/control.test.cjs

# 2. 桌面端
cd ..
python scripts/test-desktop.py regression --suite unit

# 3. Rust Android BFF（若本机配置了 HTTP_PROXY，先清空以避免拦截本地 TLS 回环测试）
cd android-bff
$env:HTTP_PROXY=""; $env:HTTPS_PROXY=""; $env:http_proxy=""; $env:https_proxy=""
cargo test --locked

cd ..

# 4. Android 单元测试与资源打包校验
cd android
.\gradlew.bat testProdDebugUnitTest
```

### SQLite 会话性能与并发回归

在 `daemon/` 执行。只用测试临时目录的合成文件库，不要把个人聊天库用于压测。macOS 可先 `export TMPDIR=/private/tmp`。

```bash
go test -gcflags="all=-N -l" -count=1 ./...
go test -race -gcflags="all=-N -l" -count=3 ./internal/runtime ./internal/sessioncatalog ./internal/subagentrun ./internal/contextcompact ./internal/api
go test -gcflags="all=-N -l" -run TestCatalogProductionQueryPlans -v ./internal/sessioncatalog
go test -gcflags="all=-N -l" -run '^$' -bench 'BenchmarkSession' -benchtime=5x -benchmem -count=5 ./internal/runtime ./internal/api
out=$(mktemp -d)
go test -gcflags="all=-N -l" -run '^$' -bench 'BenchmarkSessionMixedDetail/events2000$' -benchtime=35x -o "$out/api.test" -cpuprofile="$out/cpu" -memprofile="$out/mem" ./internal/api
go tool pprof -top -cum -alloc_space "$out/api.test" "$out/mem"
go tool pprof -top -cum "$out/api.test" "$out/cpu"
```

`TestReadSnapshotDoesNotBlockWriter` 在读到 sessions 后暂停查询，验证同会话及异会话写入、运行登记与取消、共享状态一致性和读者释放后的 checkpoint。`TestConcurrentSessionSequence` 检查并发可见版本。`TestSessionServiceContract` 对照原生 ADK、单池和双池读取；契约测试用官方追加，避免产品额外注入的毫秒时间戳在 JSON 往返中从 int64 变成 float64 造成类型差异。产品追加另测。`TestRollbackSameTimestampAcrossBatches` 模拟第三批漏删并在重开后检查外键与完整性。

2026-12-13，macOS arm64、Go 1.27.5，本机合成样本，基线 `d4f886c`。下表为上述禁用优化基准的五组中位数，`tail0` 代表全量。目录 5,000 条，空闲查询均实际返回 32 条。B/op 为累计分配，不是 RSS。

| 操作 | 基线 | 优化后 |
| --- | ---: | ---: |
| 2,000 条摘要，倒序无命中 | 6.170 ms / 32,849,030 B | 0.038 ms / 16,600 B |
| 目录前 20 条，非置顶 / 稀疏置顶 | 12.882 / 12.222 ms | 0.549 / 2.904 ms |
| 空闲候选，宽 / 窄窗口 | 22.172 / 7.308 ms | 0.481 / 0.473 ms |
| 2,000 条纯文本完整 Get | 42.495 ms | 43.236 ms |
| 追加小事件，额外 State 0 / 64 KiB | 0.233 / 0.695 ms | 0.246 / 0.769 ms |

另用正常优化构建、2,000 条约 2 KiB 文本，预热后每组 101 次，前后交替三组，取各分位数的中位数。跨会话样本在读池出现占用后发起另一个会话的追加；是否真正并行由上述屏障测试另行验证。不能与禁用优化基准混比。

| 操作 | 基线 p50 / p95 / p99 | 优化后 p50 / p95 / p99 |
| --- | ---: | ---: |
| 跨会话追加（ms） | 13.804 / 14.389 / 16.089 | 0.381 / 0.518 / 0.589 |
| 无竞争追加（µs） | 95.7 / 121.8 / 135.4 | 107.9 / 131.3 / 151.6 |
| 完整 Get（ms） | 13.533 / 13.891 / 14.568 | 13.725 / 14.195 / 14.341 |

写入代价：合成库清空 WAL 并仅在实验中关闭自动 checkpoint 后，500 次小追加的 WAL 从 13,843,232 增至 15,960,912 字节（约 +15%）。保留空闲索引以换取范围查询收益；生产不修改 checkpoint 或同步策略。跟踪详情时，`stored_events`、`visible_events`、`projected_events` 分别表示存储条数、全部可见条数、响应窗口条数。连接池等待增量是池级竞争，不等于单请求等待时长；读路径无写锁等待。

**仍需评估的瓶颈**：混合 2,000 条详情的累计分配采样中，ADK Get 约 36%（含 GORM Scan 28%、事件转换 8%），投影约 33%，JSON 编码约 21%。混合 10,000 条时 `tail=80` 将响应从约 6.9 MB 降至 64 KB，但耗时仅从 210 降到 190 ms，仍分配约 145 MB。若真实桌面首屏也受此限制，优先评估按可见事件分页。64 KiB 额外 State 使追加分配从约 44 KB 增至 506 KB，是否外置需核实真实 State 分布和备份需求。这些测量不支持直接裁剪模型历史。

---

## 6. 品牌图标更新

所有端（Desktop / Android）的品牌图标均源自 [`desktop/assets/tuka.svg`](../desktop/assets/tuka.svg)。修改 SVG 后执行：

```bash
python scripts/generate-icons.py
```

若改动了 Android 矢量前景轮廓，同步检查 [`android/app/src/main/res/drawable/ic_launcher_foreground.xml`](../android/app/src/main/res/drawable/ic_launcher_foreground.xml)。
