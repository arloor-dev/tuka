# 系统架构、存储模型与打包签名指南

[README 总览](../README.md#系统架构)按用户入口展示系统。本文以**一个目标实例**为单位，说明请求怎样抵达、谁决定下一轮、工具在哪里执行，以及哪些数据会留下。生产域名和反向代理见[部署拓扑](deployment.md)，Android 的非 AI 请求见[移动业务分流](../android-bff/README.md#android-请求分流)。

## 1. 整体架构

### 执行内核

当前源码构建的 `tukad` 通过 CGO 静态链接 [tuka-harness](../crates/tuka-harness/)。一个进程只运行一套执行循环。桌面托管与无头模式共用入口，HTTP、SSE、认证、磁盘目录与会话格式不变。

1. [Tuka Runner](../daemon/adkcontextcompact/runner/runner.go)取得原会话，校验用户输入、确认锚点与回调结果，向 SessionService 写入事件。
2. [Rust Engine](../crates/tuka-harness/src/engine.rs)按执行段决定生成、工具批次、等待和结束。只有完整模型事件写入成功并返回确认，才允许派发工具。工具按原调用顺序记账，结果提交后才能继续生成。预览、失败重试和断开不能冒充写入成功。
3. [Go 驱动](../daemon/adkcontextcompact/continuation/)依照这些决定组装请求、调用原有 Provider 与工具、处理取消并返回回执。Rust 还负责历史调用与回执的位置修复、缓存身份、预算边界、压缩窗口的复核和问答恢复判定。媒体、签名和工具内容由宿主保留。
4. ADK Go v2.11.0 提供会话和事件类型、请求投影、上下文、回调及工具兼容接口。`daemon/adkcontextcompact` 沿用原模块路径访问锁定的 SDK 内部实现，未链接上游 Runner。升级 SDK 时须重新检查请求处理器清单与顺序，并重跑[差分和回退验证](../crates/tuka-harness/docs/STATUS.md)。

### 实例连接

下图以一台运行桌面版 Tuka 的电脑为例。跨进程的箭头表示**谁发起连接**，框内的箭头表示请求交给谁处理。三个入口可以同时存在，远程访问不使用本机 Sidecar 的随机端口。

```mermaid
flowchart LR
    Local["本机桌面端"] -->|"回环 HTTP / SSE"| Private
    Peer["另一台桌面端或 Android"] -->|"HTTP 或 HTTPS"| Listen
    Peer -->|"WSS"| Relay["tuka-relay"]
    subgraph Host["目标机器上的 tukad"]
        Private["本机管理入口"]
        Listen["远程监听"] --> Remote["RemoteHandler"]
        Tunnel["出站隧道"] --> Remote
        Private --> API["同一实例的 API"]
        Remote --> API
    end
    Tunnel -->|"WSS + yamux"| Relay
```

- **本机**：[桌面端](../desktop/src/sidecar.rs)托管引擎进程，连接本机管理入口。远端窗口只持有连接，不管理目标进程的生命周期。
- **直连与 SSH**：客户端访问目标的远程监听。桌面端还可通过 [SSH 本地端口转发](../desktop/src/ssh_tunnel.rs)抵达同一监听，即使它只绑定目标回环地址。SSH 不替代实例认证。
- **公网中继 V2**：目标 [tukad](../daemon/internal/tunnel/tunnel.go) 主动连接 [Relay](../relay/README.md)，无需开启远程 TCP 监听。客户端校验配对指纹，内层 TLS 1.3 在目标引擎终止。Relay 能看到连接元数据，但不解密业务请求，也不决定设备的实例权限。

[远程入口管理器](../daemon/internal/harness/remote_listener.go)把监听和隧道接到同一个 `RemoteHandler()`。独立运行的 `tukad` 不一定具备桌面版的全部入口；客户端应读取目标的 `GET /api/chat/capabilities`，区分服务能力 `features` 与当前身份的 `permissions`。

### Sidecar 安全握手与单实例保护

- **单实例文件锁**：桌面端通过 `<data_dir>/desktop.lock` 持有 OS 级独占锁（并写入 `desktop.pid`），重复启动会自动激活已有窗口；开发调试时可通过指定独立 `TUKA_DATA_DIR` 或 `TUKA_ALLOW_MULTI_INSTANCE=1` 并行运行。
- **随机端口与 stdin Token 握手**：桌面端拉起 `tukad` 时传入 `--addr 127.0.0.1:0 --token-stdin --watch-stdin --db-key-stdin`，通过匿名管道依次传入由 32 字节随机数编码的 Bearer Token 和数据库密钥信息（与 Token 独立），由 `tukad` 在 stdout 返回实际监听地址；当桌面端退出导致 stdin 关闭时，`tukad` 自动优雅退出。
- **子进程凭据隔离**：本地 Shell 工具不会接收模型 API Key 或 Daemon Bearer Token。

### 桌面多实例与信任边界

`desktop/src/window_host.rs` 在 GPUI 线程登记窗口、打开中的目标和内存恢复快照。每个工作台固定绑定自己的 `ApiClient`。只有本机托管端点受 Sidecar 看门狗管理，远端断开不回落到本机。SSH 只把临时回环端口转发到目标回环服务；它不决定权限，也不是缓存键。新端按持久化的 `instanceId` 去重，旧端退化为按连接地址识别，无法判定不同入口是否指向同一引擎。SSH 与直连故意不自动换路。

| 请求 | 服务端处理 |
| --- | --- |
| 业务 Bearer | 先读取 `GET /api/chat/capabilities`，普通会话、媒体及 SSE 保持原权限。 |
| `Authorization: Tuka-Instance <同一个普通实例 Token>` | 直连和 SSH 在引擎声明 `features.instanceManagementV1` 后二次探测 `permissions`。持有实例凭据的管理连接可重置共享 Token。 |
| 公网中继 V2 设备 Bearer | 所有有效配对（含存量）均可管理实例，`X-Tuka-Client` 仅用于展示。桌面端保留首次能力探测的 `permissions`，不发 `Tuka-Instance`。设备不能读取或重置共享 Token。 |
| 本机内部管理员 | 仍与远程身份分离；原始密钥显示、私有事件和本机专属 Artifact 路径恢复不因可编辑设置而开放。 |

两类远程管理请求均拒绝代理用户头、重复鉴权及查询串 `token` / `ticket`，权限按实际加载的服务裁剪。中继配对码生成、设备列表和单设备撤销仅限目标本机。`PUT /api/chat/settings` 的远程管理请求携带 `If-Match`，在设置写锁内核对 `revision`；缺失或过期返回 409。为兼容 Android，中继 Bearer 仅提交 `defaultModel` 且未带 `If-Match` 时沿用普通模型切换路径；带版本的请求不降级。

密钥只支持替换或显式清空，切换服务来源不能直接沿用旧密钥。`instance_settings_changed` 只通知失效，接收方按权限重读。远程 OAuth 在发起桌面绑定一次性回环回调，目标持有 PKCE、校验状态并通过 `POST /api/chat/auth/openai/complete` 完成交换。账号操作不触发宿主本机的自动重启流程。

`GET /api/chat/workspace/directories` 由目标解析绝对路径和链接，仅分页返回本层目录。项目落库再次校验根目录。预览仍走限定会话或项目的 `workspace/file`；远端媒体使用实例域内的逻辑地址，由专用下载器附加 Bearer，不在图片地址中放置实例 Token。上传本机附件走 multipart。

`POST /api/chat/instance/restart` 校验 `expectedBootId`，拒绝并发写、运行中会话及独立自动化任务。冻结后先返回 202，再由目标引擎退出、目标桌面的看门狗恢复。请求方只探测、不重放 POST；必须核对原 `instanceId`、新的 `bootId` 以及配置和模型可读性。`TUKA_MANAGED_RESTART_V1` 是父进程协议标记，不是访问凭证。

[远程终端](../daemon/internal/api/terminals.go)走独立的 `/api/chat/terminals` 接口，要求管理权限且目标允许终端（`permissions.useTerminal`）。交互式 PTY 的输入不进入对话队列，也不是 Agent 的 `shell` 工具调用。

### 会话运行与恢复

从 0.1.50 起，`tukad` 默认启用 `sessionRunsV1`。[启动代码](../daemon/internal/harness/bootstrap.go)取得数据库的 `.runner.lock` 后恢复队列，再开放入口。同一实例按 `(app, user, sessionId)` 串行处理普通输入，不同会话独立调度。侧聊从主聊分叉，有自己的历史和队列，不继承主聊的执行权。

| 入口 | 如何执行 | 结果回到哪里 |
| --- | --- | --- |
| 桌面端、Android | 提交普通消息，独立读取运行快照与增量 | 有权访问该会话的客户端可重新连接，断开流不取消运行 |
| 飞书 WebSocket、微信 iLink 长轮询 | 渠道在进程内提交，调度器领取后交回原渠道执行；无头模式不加载微信 | 按原聊天及线程或联系人投递，跨端答题不会更换目标 |
| 定时任务 | 每次触发绑定独立会话，由调度执行器处理 | 结果保存在该会话，按绑定状态推送到渠道 |

[`sessionrun`](../daemon/internal/sessionrun/) 管理持久待发、领取、版本与回执；[`api`](../daemon/internal/api/session_runs.go) 调度执行器；[`runtime`](../daemon/internal/runtime/services.go) 负责会话写入互斥。一次业务运行可跨多次 Runner 调用。实时引导更新当前轮，`ask_user` 由问题恢复逻辑接续，模型内部续答不会领取下一条普通消息。

详见[一次提交的时序、断线与重启恢复](session-run-controller.md#一次普通提交)、[持久化提问](hitl-question-recovery.md)和[渠道与定时任务](feishu-and-schedules.md)。

### 工具与子代理

[运行时](../daemon/internal/harness/runtime_builder.go)为三种子代理配置独立的 Tuka Runner、子会话和模型缓存身份。**子会话隔离的是模型上下文，不是进程或文件系统。** 主代理和子代理都在 `tukad` 进程内运行；`agent-browser`、`win-ctl` 和 `mac-ctl` 是目标机器上的外部程序。

```mermaid
flowchart LR
    Main["主 Agent"] --> Coding["coding_agent"]
    Main --> Browser["browser_agent"]
    Main --> Computer["computer_agent"]
    Main --> Tools["文件与 Shell 工具"]
    Coding --> Tools
    Tools --> Workspace["目标工作区"]
    Browser --> CLI["agent-browser"] --> Web["Edge / Chrome"]
    Computer --> Native["win-ctl / mac-ctl"] --> Apps["原生应用"]
```

这里有三种不同的调度，排查“任务还在等什么”时要分别看：

| 机制 | 决定什么 | 边界 |
| --- | --- | --- |
| [会话队列](session-run-controller.md) | 下一条用户输入何时开始 | 只管本会话；子代理不是侧聊，也不占下一条消息的位置 |
| [后台任务](async-tasks.md) | 主 Agent 是否等待工具返回 | 启用 `asyncTasksV1` 时，[编码子代理](../daemon/internal/codingagent/README.md)默认后台运行；Shell、浏览器和电脑操控默认同步。后台完成不会自行唤醒空闲会话 |
| [设备控制权](../daemon/internal/controlrun/registry.go) | 哪个任务可以操控目标设备 | 电脑操控之间串行；支持并行的 Browser Bridge 可让不同标签页组并行。编码任务不受该锁保护，并行修改同一文件可能冲突 |

[外部 Agent](../README.md#外部-agent-复用) 可经本机 CLI 或电脑操控 MCP 调用独立自动化任务，复用设备控制权管理，不向用户会话排队。浏览器的本地 CDP Relay 用于连接扩展，与跨机器的 `tuka-relay` 无关。详见[自动化指南](automation.md)。

#### macOS 原生电脑操控

`computer_agent` 隔离快照与视觉回读，`tukad` 串行调用 `mac-ctl` 并在写前校验能力版本。CLI 与原生 MCP 共用 Swift `Engine`；只读使用 AX / ScreenCaptureKit，写入按动作选择 AX、定向进程事件或临时激活。详见[分层架构与失败语义](background-automation.md)。

## 2. 多模型引擎与弹性上下文

Tuka 在 [harness/models.go](../daemon/internal/harness/models.go) 中构建统一模型栈。新增厂商、排查工具续接或核对签名字段时，参阅[多厂商回放指南与接入规范](model-provider-replay.md)。

### 模型连接与路由

| Provider | 协议 / 接入方式 | 特色能力 |
| :--- | :--- | :--- |
| **OpenAI** | Responses API（API Key 或 Sign in with ChatGPT OAuth） | 支持自定义 `BaseURL`（OAuth 锁定官方端点）、高思考级别、上下文自动压缩、Prompt Cache 诊断 |
| **DeepSeek** | Responses 兼容接口 | 固定使用 `deepseek-flash` 处理文字和图片，联网搜索默认使用 DeepSeek 原生独立 Search API（`/v1/tools/search`），也支持按自定义优先级桥接其他模型（Grok / OpenAI / Gemini）内置搜索能力 |
| **OpenCode Go** | 固定网关 `https://opencode.ai/inference/go/openai/v1/responses` | 独立的 `opencode-go` 配置与目录缓存，默认 `deepseek-v4.1-flash`；搜索复用已有提供商，详见[配置说明](local-development.md#opencode-go) |
| **三方 Responses API** | 独立 Bearer Key、默认 `GET /models`（可配置自定义模型目录 URL `catalogUrl`）、流式 `POST /responses` | 多套命名连接共存，按目录声明投影模型、图片、预算与强度；不读取其他客户端凭据 |
| **Grok (xAI)** | Responses API | 内置原生 Hosted Web Search，支持高上下文预算 |
| **Google Gemini** | Vertex AI（API Key / GCP ADC / 服务账号 JSON）或 Google AI Studio | 支持 Thought Signatures 保留、原生 Web Search、超大上下文窗口 |

- **三方连接身份**：所有连接共用 `third-party-responses` 类型，不按名称或地址划分供应商。`tukad` 逐个模型解析上游目录的扩展字段，只向客户端返回统一的模型能力。`responses-` 加 32 位随机小写十六进制是持久连接 ID。配置文件保存连接，SQLite 以 ID 保存选择覆盖。会话、运行栈、目录、工具续轮均绑定 ID，不按显示名或模型名重绑。`GET /api/chat/models` 的 `name` 仍为路由键，`displayName` 和 `providerType` 用于展示。同源目录携带连接密钥，跨源目录默认匿名，仅在显式设置 `catalogSendKey` 后发送密钥。目录缓存按 ID、地址、`catalogUrl`、目录授权状态和凭据指纹隔离；草稿不写缓存，发布新配置时使已删除、换地址或换钥的旧缓存失效。
- **三方请求**：`store:false`，在 `input` 中发送 developer 指令和完整历史，不发送 `previous_response_id`，拒绝跨连接回放。默认、标题、摘要和辅助任务使用自动强度；显式选择才发 `reasoning.effort`。`advertisedDefaultThinking` 仅作提示；空档位只允许自动。仅明确支持图片时才放行附件和含图片的历史。
- **OpenCode Go 和三方 Responses 的工具续接**按上游顺序回放推理项、正文与工具调用，保留明文推理、摘要和 `encrypted_content`，去掉推理项的输出态 `status`。工具签名支持 `thought_signature`、`thoughtSignature` 和 `extra_content.google.thought_signature`，仅按 `call_id` 恢复到仍在历史中的调用。主会话和多步子代理请求 `include: ["reasoning.encrypted_content"]`。主会话显式启用思考时还会请求 `reasoning.summary: "auto"`。这两个可选参数可以独立降级，当前连接的运行实例按模型记住结果，已有历史照常回放。
- **网关思考展示**使用明文或摘要增量，也支持仅在终态返回的摘要。同一输出项只展示一次。思考 Token 数与正文分开传输，密文和工具签名只用于续接。详见[思考展示与用量统计](model-provider-replay.md#思考展示与用量统计)。
- **统一搜索**：DeepSeek、OpenCode Go 和未启用服务端搜索的三方连接按[统一策略与旧配置过渡规则](local-development.md#统一联网搜索)绑定一个 `web_search` 实现。只将搜索参数交给选定来源，使用其自己的凭据，失败不串发。全关时保留工具声明并报告不可用。配置更新后重建受影响的借用者，运行中的轮次沿用原快照。启用了连接级 `hostedTools: ["web_search"]` 的三方连接直接向该服务注册托管 `web_search` 并跳过本地函数工具；内置 OpenAI、Grok、Gemini 保留各自实现。
- **OpenCode Go 路由**：复用 Responses 适配器，设置 `store=false`。`x-opencode-session` 复用按会话、模型和 Agent 隔离的匿名缓存键；无会话的辅助请求在重试前生成一次随机键。标题生成不指定思考等级。浏览器和电脑子代理仅在当前会话模型的目录条目明确支持 `low` 时使用该档位，否则沿用模型默认。Go 请求省略 `temperature`。输入预算取目录中 `limit.input` 与 `limit.context` 已声明正值的较小者。`web_search` 是本地函数，不给 Go 网关发送托管搜索工具；搜索后端缺失时保留相同的输入声明，在调用时报告配置错误。
- **DeepSeek 配置**：仍可设置 API Key 和 Base URL；旧的 `DEEPSEEK_MODEL`、`DEEPSEEK_VISION_MODEL`、`deepseek.model`、`deepseek.visionModel` 不再生效。
- **专用桥接通道**（三方和 OpenCode Go 的强度例外见上文）包括主对话（`ThinkingHigh`）、上下文压缩、辅助任务、联网搜索（`ThinkingLow` + `HostedToolWebSearch`）与自动化子代理（`ThinkingLow`）。所有提供商的浏览器和电脑子代理都使用主对话本轮选中的模型及其目录额度，独立估算各自历史的用量。主代理与子代理的上下文压缩都使用本轮模型和主对话的思考强度。前台压缩时继承发起方的 `HostedTools` 以保住缓存前缀，超时为 8 分钟。`AuxiliaryLLM`（`ThinkingOff`）用于标题生成；`inspect_image` 将图片排入下一次模型请求，不调用独立视觉模型。

### 记忆、重试与上下文压缩

- **长期记忆**由 `memory.enabled` 控制，默认关闭。启用后，[记忆服务](../daemon/internal/usermemory/service.go)独立于模型提供商运行。助手可在会话内主动调用 `memory_write` 和 `memory_delete`，用户可通过各端界面手动管理笔记。会话结束后不再触发模型调用来生成记忆。[记忆插件](../daemon/internal/usermemory/plugin.go)只在符合条件的会话首轮和压缩后的下一轮追加快照。编辑笔记不会改写历史快照、系统指令或工具声明。
- **执行预算**：`tukad` 启动时将未设置或为空的 `ADK_MAX_LLM_CALLS` 设为 `-1`，主对话（含飞书、微信和定时任务）与 Browser、Computer、Coding 子代理默认不限模型调用次数。如需限制，可在启动前设置正整数，每次 invocation 由执行内核独立计数。子代理不设置整轮执行期限，仍响应调用方取消、控制权接管和单次请求或工具的超时。
- **单次输出**：主对话和标题保留各自的输出预算。子代理、压缩摘要和独立模型联网搜索不指定最大输出 Token，由服务商决定；不改变输入预算检查。
- **弹性重试与退避**：普通瞬态故障最多尝试 3 次（含首次，1s–4s 退避）；遇到可重试的限流错误时最多尝试 6 次（含首次，2s–30s 退避）。
- **本地上下文压缩（Compaction）**统一使用同上下文全量压缩（Cache-Safe Fork）。默认触发阈值为输入预算的 95%（`0 < context.triggerRatio <= 0.95`）。
  - **工作区快照**：前台压缩发生在 `BeforeModel` 之后。摘要分支仍使用压缩前的前缀；压缩成功后，主对话在重新估算预算、发送首个续写请求前刷新并持久化工作区规则和技能目录。后续工具调用和下一轮沿用同一快照，避免下一轮才读入文件变化而再次打穿缓存。手动和闲时压缩仍由下一次 `BeforeRun` 刷新，压缩失败或摘要被丢弃不触发刷新。
  - 模型适配器沿用 ADK v2.10 起的续写约定。`Bridge.prepare` 只在规范化后的有效尾项为 model 时，在请求副本末尾追加一次官方 user 续写，不落库、不进入压缩前缀比较。若下一次调用带工具结果，两次请求可共享到摘要末尾；实际缓存命中量由提供商决定。`adkcontextcompact` 仍是独立的版本锁定模块，保留组装后预算检查和零尾部保留。
  - 前台压缩复用 `SystemInstruction`、`Tools`、`HostedTools` 和 `PromptCacheKey`。同分支、同隔离域时复用完整 `original.Contents`，末尾追加压缩指令并禁用函数调用。子代理通过自身的 Session 和 Agent 身份保持缓存键稳定。所有入口均全量重写可压缩历史，前台仍保护当前轮首条用户消息 `liveHead`。详见[上下文压缩机制与配置](context-compaction.md)。
  - **会话模型额度**：HTTP/SSE 对话和空闲压缩按会话选中的模型查目录。独立输入额度和共享上下文窗口均已知时取较小值，不再减去最大输出预算（ChatGPT OAuth 不发送 `max_output_tokens`）。显式配置的 `maxInputTokens` 仍是上限；同连接刷新失败保留上次成功的额度；缺少数据时仅对已核实的官方端点和精确模型 ID 使用内置规格，再回退到用户配置或 Provider 默认输入预算。设置页与运行时仅复用相同连接的目录，草稿结果不缓存。切到较小窗口时先用已组装的首个请求检查能否放下；预计超限时提示切回刚才的模型，不先压缩历史、不保存切换。ADK 首条用户事件仅在当前调用中预览，检查通过后与会话选模一起落库；拒绝时 SSE 返回 `model_switch_context_exceeded`，桌面端恢复输入和附件，不自动重发。
  - 摘要请求跟随被压缩的实际模型。前台压缩失败或摘要被丢弃后，同一代理、分支和隔离域在本次 invocation 中不再发起压缩；请求层重试不变。飞书、定时任务在调用前绑定默认模型预算。
  - **闲时自动压缩（Idle Compaction）**：可通过桌面端「设置 → 模型与密钥 → 闲时自动压缩上下文」开关实时启停（无需重启引擎），或通过 `config.json` 的 `context.idleCompactionEnabled` / `context.idleCompactionMinutes`（默认 `20` 分钟）/ `context.idleCompactionMinTokens`（默认 `85000`）及环境变量 `TUKA_IDLE_COMPACTION_ENABLED` / `TUKA_IDLE_COMPACTION_MINUTES` / `TUKA_IDLE_COMPACTION_MIN_TOKENS` 配置。开启后，后台调度器仅扫描近期静置超过空闲时长、未归档、非运行且无挂起人工确认的本地压缩会话。闲时压缩按选窗恢复原生多轮内容，在不持锁的情况下生成交接摘要。提交前原子复核会话未发生并发变化，并校验压缩后 Token 显著下降，以减少 Prompt Cache 过期后的重算量。写入的压缩事件不刷新会话活跃时间与未读状态，并在两端时间线展示「空闲时已压缩上下文 · 压缩前 → 压缩后」。单会话空闲压缩一旦发生错误，会将其加入黑名单并跳过该会话的后续空闲压缩，不影响其他会话。
    - 空闲扫描取 `idleCompactionMinTokens` 与当前模型前台压缩阈值的 **80%** 中较小者作为起点，仍要求有足够多的新历史且压缩后明显缩小。
  - 本地阈值以**本次真实候选请求**为准：对系统指令、摘要、保留历史、工具声明、实际工具回填和明文回放离线分词；图片和不透明回放项估算余量，不把 URL 或密文当作提示词。本地 PDF 按可读取的页数估算，无法读页数则使用固定预留，不为估算下载外链。摘要期间到达的实时引导在发送主模型请求前合并，并计入最终估算。近期开销修正来自同后端、同模型版本、同工具配置下的可信首步输入；没有足够样本则使用本地估算，不另外请求远程分词。托管搜索与工具循环的累计用量不参与本地触发。
  - 「预计输入」和「服务端末步占用」是单次请求的读数，不跨工具步骤相加，也不是运行时上下文峰值。桌面端将末次读数放在整轮用量明细中，Android 仍在原有用量栏展示。

### 提示词与缓存

- **OpenAI Prompt Cache 与 Sign in with ChatGPT（SIWC）路由约定**：
  - **系统提示词位置（GPT-6.2 差异）**：GPT-6.1 及以前版本将 Responses API 顶层 `instructions` 拼在前缀，可正常参与 Prompt Cache；但从 **GPT-6.2（如 `gpt-6.2-sol`）** 起，顶层 `instructions` 被服务端追加到 `input` 尾部且**永远不进缓存**，每轮均按全价未缓存输入计费。因此 `OpenAIOAuthProfile`（`daemon/internal/model/provider/openairesponses/backend.go`）统一将所有 `system` 消息（含开头与轮中）映射为 `input` 中的 `role: "developer"` 消息，不再抽到顶层 `instructions`。
  - **缓存路由粘性（`prompt_cache_key` vs `session_id` 请求头）**：标准 OpenAI API Key 通道通过请求体 `prompt_cache_key` 做缓存亲和路由与隔离统计；而 Sign in with ChatGPT（`chatgpt.tokens.use.direct`）虽然同样请求 `https://api.openai.com/v1/responses`，底层实际经 Codex 后端调度（响应头返回 `x-codex-*`），其节点亲和路由依赖 **HTTP 请求头 `session_id`**。若仅传请求体 `prompt_cache_key` 而不带 `session_id` 头，多轮请求会被打散到不同推理节点导致缓存命中率退化（实测对照组 0% vs 带 `session_id` + `developer` 达 97%+）。因此 `OpenAIOAuthProfile` 会将稳定的 `PromptCacheKey` 同步写入 `session_id` HTTP 请求头（DeepSeek / Grok 不发送该头）。
  - `adkbridge` 对相同缓存键、模型和工具范围的相邻请求做**缓存停滞检测**。若相邻调用间隔均不超过 2 分钟，输入持续增长、连续至少三次命中同一非零 token 数，且上轮输入比命中数多至少 4096 token，会记录一次 `cache_read_stalled`。压缩、系统指令或历史前缀变化会重置检测。上轮末条消息是否原样保留单独记录，临时尾注本身不会触发告警。该诊断只保留指纹和计数，不能据此判断服务端的具体缓存策略。
  - **Prompt Cache 诊断开关**：可通过环境变量 `OPENAI_PROMPT_CACHE_DIAGNOSTICS=true` 开启自动对比诊断；`openairesponses.Backend` 会按 `PromptCacheKey` 追踪上一轮 `response_id`，并在后续请求中仅发送 `prompt_cache_options.comparison_response_id`（刻意省略 `mode`/`ttl`，因 `gpt-6.2-sol` 会以 HTTP 400 拒绝这两个字段）。服务端返回的 `prompt_cache_diagnostics` 会输出结构化日志（`cache_miss` 打 `Warn`）并持久化到事件 `custom_metadata["tuka.prompt_cache.diagnostics"]`。注：SIWC 路径强制 `store=false`，服务端当前返回 `unavailable`；标准 API Key 且 `store=true` 时可返回具体的 `cache_hit` / `cache_miss` 及 `reason`。
- **系统提示词设计原则（面向现代推理 / 编码模型）**：
  - **留边界、砍微操（Less is More）**：现代 GPT（GPT-5+/Codex）与 Gemini 推理模型会高度字面化地遵循指令。主系统提示词（`daemon/internal/agentapp/agent.go`）只写清不可违背的**硬红线**（安全、权限边界、事实性、停止条件）与高层次目标，不编写过程级微操（如“修改前核对 git 状态”、“每步如何切片读文件”），避免字面严格遵循叠加自回归惯性诱发机械重复调用（历史上曾因“修改前核对 git 状态”在并行改动场景下触发上百次重复 `git status --short` 前缀）。
  - **优先做减法而非“补丁叠补丁”**：排查 Agent 异常行为时，优先删减冲突或过细的旧规则、审视工具描述与思考强度配置，而非针对个案继续堆叠反面禁令，防止过度提示（over-prompting）稀释注意力或制造新的死板行为。
  - **压缩提示词**按主代理和子代理分别使用六节模板。仅本次响应生成交接摘要，避免将压缩请求误记为用户暂停任务，并为检查点添加续跑提示。

### 运行遥测

可通过环境变量或 `config.json` 的 `telemetry` 字段开启 OpenTelemetry / APMPlus OTLP 上报，记录 LLM Span 与 Token 指标。

遥测的 `tuka.turn` 汇总一整轮输入、输出、用量与错误；同轮实时引导可触发多次 `Runner.Run`，每次由 Tuka Runner 与驱动复用 SDK 遥测接口创建独立的 `invocation → invoke_agent → generate_content / execute_tool`。ADK 原生推理指标和 Tuka 上报系列不叠加。`OBSERVABILITY_OPENTELEMETRY_TRACE_CONTENT=false` 时 OTLP 导出仅保留统计与必要标识，即使 ADK 的 `OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT` 打开，也不导出正文、工具参数、异常事件和状态描述。

### 临时视觉输入与截图复核

浏览器和电脑子代理主动截图或裁剪后，下一次推理可直接查看。子代理可在最终汇报末行写 `<selected_screenshots>["shot-1.png","crop-2.png"]</selected_screenshots>`，按优先级选择最多两张本次任务的截图。Go 按本次截图清单匹配文件名、相对路径或绝对路径，移除有效尾行，并在主代理首次接收结果时临时附图，覆盖同步返回、`await_task` 和后台通知。普通正文引用和截图列表不会触发传图。主代理仍可按路径复核其他截图，推荐和交付截图的数量不受查看额度限制。

`inspect_image` 读取工作区图片、Run 截图、本地媒体 URI 或公网图片，返回 `queued` 元数据而非视觉结论，不调用独立模型。图片来源统一使用 `source`，由 Go 自动识别。单图可用 `{"source":"shot.png"}`，对比可用 `{"images":[{"source":"before.png","label":"修改前"},{"source":"after.png","label":"修改后"}],"question":"比较顶部留白"}`。GIF 只取首帧。调用方下一次模型请求在历史末尾附加图片和可选关注点，临时图片合计最多两张，显式查看优先于自动截图，普通用户附件不受影响。需要查看更多时可分批调用。

工具和模型回调在宿主按调用方会话及 invocation 隔离。易失图片不写回会话历史，压缩保留请求尾部，后续推理不会因历史回执重新读图。不支持视觉的模型退回文字提示，不再尝试通过同一工具间接看图。

### MCP 客户端的权限、缓存与连接

主 Agent 在各 Provider 上固定声明 `mcp_search` 和 `mcp_call`。本机配置增删、权限变化和工具变更均不会改写声明或系统指令。首次有已启用服务时以及压缩后，BeforeRun 从内存追加一条标记为 `[MCP server catalog · external data]` 的内部目录事件。已发现的服务同时保留 `description`、`instructions` 和每个允许使用的工具的名称、`description`。除凭据脱敏外，换行、空白、Markdown、URL 和多语言文本原样保留。未提供的服务描述或指导留空，不从工具描述拼接摘要。目录按服务 ID 和工具名排序，长度随服务说明和工具数量增长。外部数据不改变系统指令或调用权限，旧事件不回写。常规对话不会因此启动程序或联网。

MCP 的 `tools/list` 会随工具定义一起返回 `inputSchema`。守护进程将它保留在内存中，首次目录和磁盘缓存均不包含 Schema。模型用 `mcp_search` 按服务或工具查询时才会收到对应定义。无参查询按页列出服务信息。实际执行时仍会用当前连接的 Schema 校验参数。

桌面托管的 App 在模型切换时保留同一个 Manager。本机管理接口位于 `/api/chat/mcp/servers`，要求本机管理员、默认用户、无委托身份。远程管理权限不包含 `manageMcp`。仅通过认证且获得执行资格的默认用户普通会话可以调用；共享队列按提交时的权限重新校验，不能因改由后台派发而提升权限。未传入资格的调用、headless、飞书、微信、定时任务和独立自动化任务不能使用这些服务。

导入原子保存并默认禁用。启用、编辑、删除和黑名单变更均校验 revision。信任绑定命令、参数、工作目录、目标和凭据配置。管理探测使用独立短连接，聊天连接按服务代际、用户与会话隔离，空闲 10 分钟回收。每服务串行调用，同时最多发现 3 个服务。显式环境变量引用的目录不落盘，其他服务缓存脱敏后完整的描述与指导。旧版截断缓存会失效，等待下一次显式刷新或发现。服务返回失败和传输结果未知分别标记为 `tool_error` 与 `outcome_unknown`，后者不会自动重试。

模型调用传入 `server`、`name` 和 `arguments_json`。最后一项是单个 JSON 对象的字符串，空参数传 `"{}"`。这样可以避免 ADK 在校验前把大整数舍入。数字绝对值达到 2^53 时拒绝调用。SDK 收到的是经过本地 Schema 校验的原始对象。搜索和调用各有 48 KiB 回包预算。结果进入模型和会话，已知凭据与常见敏感键会被遮盖，不能保证识别任意业务秘密。服务程序以本机用户权限运行，用户仍需确认具体业务操作的授权。

### 按需后台工具

每个持有 `.runner.lock` 的 daemon 实例管理一套 `asynctask.Manager`。同步工具不会因耗时自动转后台。后台执行不持有会话运行预约，不自行追加父历史，也不唤醒空闲会话。主 Agent 可用 `await_task` 等待结果；未取走的终态结果在后续主模型请求前投递。SQLite 记录任务与通知，但不保存可重放的执行队列。详见[后台任务协议与恢复边界](async-tasks.md)。

## 3. 本地数据目录结构（`<data_dir>`）

### 数据归属与加密

引擎不依赖 MySQL 或对象存储。连接远程实例时，下表的“目标”是运行 `tukad` 的机器，未必是你手里的设备。

| 位置 | 数据 | 断开或重启后 |
| --- | --- | --- |
| 客户端 | 窗口偏好、连接信息、未提交草稿 | 草稿不是已受理的消息，不能据此判断任务是否执行 |
| 目标 SQLite WAL | 会话与事件、项目、共享待发及回执、挂起问题、定时任务、媒体索引 | 客户端重连可重新读取；引擎重启后普通待发暂停，结果不明的执行需核对 |
| 目标库外文件 | 媒体、Markdown 记忆、方案、截图、日志与配置 | 备份或加密会话库不会自动包含这些文件 |
| 目标进程内存 | 运行事件缓冲、工具执行句柄、未使用的中继配对码 | 重启失效；按快照和持久历史恢复显示，不自动重放工具 |

macOS / Windows 桌面版新建会话库默认加密，既有明文库需显式转换。无头部署未配置密钥时仍创建普通库。密钥保管、WAL 与换机步骤见[数据库加密与恢复](database-encryption.md)。

### 数据目录

以下是桌面与引擎同机时的数据目录示例（优先级：`TUKA_DATA_DIR` > 系统配置目录 `tuka` > `~/.tuka`）：

```text
<data_dir>/
├── instance-id                  # 当前引擎的持久随机标识；bootId 只在进程内
├── desktop-targets.json         # 本机连接元数据，不含 Token
├── instances/<id>/ui.json       # 分实例窗口和导航偏好，不保存共享队列
├── config.json                  # 本地配置与密钥（Unix 0600，界面返回脱敏视图）
├── desktop-ui.json              # 桌面端主题、侧栏/检视器开关与窗口位置记忆
├── desktop.lock / desktop.pid   # 单实例进程锁
├── relay-devices.json           # 已配对设备授权摘要，不含一次性配对码
├── computer-endpoint.json       # Loopback 地址与令牌（供外部 CLI/MCP 动态发现，0600）
├── browser-extension/           # 自动生成的 Tuka Browser Bridge MV3 扩展（含本地令牌）
├── sessions/
│   ├── tuka.db                  # SQLite WAL 主数据库（会话、队列、项目、定时任务、媒体索引）
│   └── memory/<app-hash>/<user-hash>/  # MEMORY.md、notes/ 和 .state/
├── media/
│   └── blobs/<前两位>/<sha256>  # SHA-256 内容寻址附件存储
├── artifacts/v1/<owner-key>/    # 版本化实施方案及发布标记
├── task-logs/                   # 后台 Shell 输出日志
├── coding-runs/                 # 编码子代理运行日志
├── browser-runs/                # 浏览器子代理独立运行证据（events.jsonl + screenshots/）
├── computer-runs/               # 桌面操控子代理独立运行证据（events.jsonl + screenshots/）
└── logs/                        # tukad.log 与崩溃日志
```

> 图片与文档附件按哈希前两位分目录，[落盘路径](../daemon/internal/localmedia/store.go)为 `media/blobs/<sha256 前两位>/<sha256>`，SQLite 会话中仅引用 `tuka-media://<sha256>`，仅在发送给大模型时按需实时编码为 Base64 Data URI，避免数据库体积膨胀。

### 方案版本与会话可见性

ADK Go 的 `artifact.Service` 由 `internal/work.ArtifactService` 实现。启动时在 `harness` 创建一次，Runner 和 API 共用同一文件根与 SQLite 索引。`tuka-plan-<UUID>.md` 由本地服务分配唯一递增版本，其他命名交原内存服务。工具上下文自动记录 `ArtifactDelta`；会话可见性依据保留事件，不依据存储层最新版本。主 Agent 不启用 `OutputArtifact` 或 `load_artifacts`，不替换最终回答、不在系统指令注入目录。卡片回放仍保留调用参数中的正文。详见[会话工作产物](work-artifacts.md)。

### SQLite 会话：单写、多读与一致性

`daemon/internal/runtime/services.go` 仍以同一份 WAL 文件和官方 ADK 表为准。启动先迁移，再验证 WAL、打开独立只读池；启动失败关闭已打开的句柄。停止 API 和后台使用方后，先关读池，再关写池。

| 入口 | 连接上限 / 空闲 | 职责 |
| --- | --- | --- |
| `Services.DB()` | 1 / 1 | DDL、ADK 写、导航、回滚、媒体回填、任务认领、配对替换等。开启外键。 |
| `Services.ReadDB()` | 4 / 2 | `mode=ro`、每连接 `query_only(1)`。ADK Get/List、会话目录、项目、轻量查询及媒体元数据。 |

两池均设置 5 秒 busy timeout。Get/List 的每次调用都通过 GORM 事务内的 `database.NewSessionServiceFromDB(tx)` 执行，避免把旧 Session 与新 events、app/user state 拼在一起。事务涵盖 ADK 解码，返回后不再占用连接；不能跨模型、工具、文件探测或 HTTP 发送持有事务。长读会延后 WAL 回收。`registryMu` 仅保护运行、回滚与后台提交登记，释放后才能取消、等待或访问数据库。`writeMu` 串行化 ADK Create/Delete/AppendEvent 和回滚的读取、重放、提交，不阻塞普通读取。ADK 追加失败时本地对象可能已改变，不能用原句柄重试。

`database.AutoMigrate` 创建 `idx_events_app_user_session_ts_id`。只有表、键列顺序、降序、排序规则、唯一性和部分索引属性均符合预期才移除旧 `idx_events_session_lookup_v1`。只需状态的子会话和标题回退查询使用 `ExcludeEvents`，不能用这种句柄承载暂存输入。需要历史恢复、空会话判断、压缩或回滚时仍加载对应事件窗口。

- 目录按用户活动时间索引分页；混合列表保留置顶排序，固定非置顶省去常量排序，固定置顶先过滤导航记录。跨用户空闲扫描使用 `idx_sessions_idle_activity_v1`。工作区绑定、会话存在性、记忆来源及回滚目标均按应用、用户、会话精确查询。媒体尺寸按 SHA 去重，每批最多 256 个，关掉 Rows 再探测、回填。
- 生产续聊先检查尾部 64 条未闭合调用，再读最近 1 条和 State。缺少有效 provider 时额外全读以恢复旧绑定。Runner 仍完整读历史，固定的 `work.BeforeRun` 从该快照恢复文档目录，一轮仅一次，跳过本次输入。预提交、Steer、压缩后重载以及模型请求前缀规则不变。
- 编码、浏览器和桌面操控任务在执行前[创建持久子会话](../daemon/internal/subagentrun/session.go)。子会话状态保存父会话、调用和运行标识，即使任务取消、父会话没有收到工具回执，也能定位子会话。建立关联无需在父会话中额外插入事件。
- 回滚先验证单个目标，再预留、取消并等待清理。写锁内重新读完整历史、验证目标并解析旧 provider。按 ADK 的 `(timestamp,id)` 确定切点，按精确 ID 每批最多 256 条删除，与状态重放结果同事务提交并核对行数。提交后重新读取标准详情；不单独追加模型绑定事件。长回滚仍会阻塞其他写入。

**回退**：在构建时将 API 的 `RunnerRestoresWork` 设为 `false` 恢复完整预检；需要单池时，在 `NewPersistentServices` 内改用 `newPersistentServices(ctx, databasePath, false)`，Get/List 仍保留事务。不是运行时开关。轻量查找可取消注入 `SessionLookup`；无需清库、删除索引或改写历史。

---

## 4. 打包、内置工具与平台签名

### macOS 自包含应用与持久签名

```bash
./scripts/bundle-macos.sh            # 生成 dist/Tuka.app
./scripts/bundle-macos.sh --install  # 生成并安装到 /Applications/Tuka.app
open /Applications/Tuka.app
```

- **内置 ripgrep（`rg`）与 `agent-browser`**：打包脚本会构建并内置 `rg`，并下载校验固定版本的原生 `agent-browser` 二进制至与 `tukad` 同目录（一并纳入持久证书签名与最小 `PATH` 验证）；文件搜索与浏览器子代理均优先使用同目录随附二进制，因此从 Finder 直接启动或在新机器安装时无需依赖 Homebrew / Node.js `PATH`。
- **持久化本地签名证书**：
  - 默认在用户登录钥匙串中创建并复用名为 `Tuka Local Code Signing` 的证书（也可通过环境变量 `TUKA_CODESIGN_IDENTITY` 指定）。
  - 首次解析后，脚本会将证书指纹固定记录在 `~/Library/Application Support/Tuka/codesign-identity`。若后续证书或私钥缺失、或签名身份发生变化，打包会**直接失败**，不会静默生成替代证书，也不会降级为 ad-hoc 签名——从而避免重装应用后 macOS「辅助功能」「屏幕录制」等 TCC 权限反复失效。
  - App、`tukad`与 `mac-ctl` 均保持固定标识符，打包时逐一检查 designated requirement 不依赖构建产物 `cdhash`。重装请沿用同一证书与安装位置，迁移机器时需导出并恢复原签名身份（系统权限仍由 macOS TCC 管理，签名校验不能代替实机授权验证）。
- **实例凭据（与 TCC 不同）**：自签名应用访问登录钥匙串时，即使证书没变，新主程序的 CDHash 仍可能触发逐条授权。打包版通过 `Contents/XPCServices/com.arloor.tuka.credentials.xpc` 读写原有 `Tuka.instances.*` 条目，不迁移、不导出明文。首次主动连接旧实例时，确认请求方为 `tuka-credentials` 后可选「始终允许」。实例管理的健康探测不弹授权框。未打包的 `cargo run` 仍走原有直接访问路径。
  - XPC 服务随应用按需启动，加入调用方登录会话。双方校验签名标识符和同一张叶证书；桌面端先从已验证的回复取得匿名端点，再发实际请求。服务仅接受符合实例键格式的操作，串行隔离静默读取与交互授权。打包版助手缺失或校验失败不会回退到主程序访问。
  - `scripts/build-credential-helper.sh` 校验仓库中[预编译的未签名服务](local-development.md#macos-预编译依赖)和源码清单，按架构、二进制内容、固定 plist、签名身份和签名模式缓存本机签名的服务，默认在 `~/Library/Application Support/Tuka/credential-helper/`。不注入桌面版本或构建号，外层签名不重签嵌套服务。缓存命中时校验签名和 CDHash；换机需要沿用原签名身份，不依赖迁移该缓存。修改服务、换证或签名工具链变化若导致 CDHash 改变，旧条目可能需要再次授权。
  - 在已有固定签名身份的 Mac 上执行 `caffeinate -diu bash scripts/test-credential-helper.sh`，使用临时签名应用与合成钥匙串条目验证跨版本读取、静默探测、增改删和身份拒绝。普通单测不访问真实实例凭据。

### Windows 自包含打包与最小 PATH 校验

```powershell
.\scripts\bundle-windows.ps1          # 生成 dist\Tuka
.\scripts\bundle-windows.ps1 -Install # 覆盖安装到 %LOCALAPPDATA%\Programs\Tuka 并创建开始菜单快捷方式
```

- 安装包自包含 `tuka.exe`、`tukad.exe`、`win-ctl.exe`、固定版本 `rg.exe`、经 SHA-256 校验的原生 `agent-browser.exe` 及 `builtin-skills/`。
- 打包阶段会自动运行**无外部 ripgrep / agent-browser PATH** 的回归测试，并校验 `rg.exe` 与 `agent-browser.exe` 在仅包含 Windows 系统目录的最小 `PATH` 下可正常执行；任意构建或校验失败都会立即终止打包，不会继续覆盖现有安装。
- Windows、macOS 与 Android 共用 `desktop/Cargo.toml` 的 SemVer，用不同 tag metadata 分别发布（`vX.Y.Z+windows` / `vX.Y.Z+macos` / `vX.Y.Z+android.code.N`）。`bundle-windows.ps1 -Version <X.Y.Z>`（或未传时读取该版本）会在 `dist/Tuka/version.txt` 写入版本。正式发布使用仓库根目录的 `npm run release:windows`，在本机用 Inno Setup 生成 `Tuka-Setup-*.exe` 并创建 `vX.Y.Z+windows` GitHub Release，不经过 GitHub Actions。详见 [`docs/deployment.md`](deployment.md)。

---

## 5. 两端时间线与执行过程渲染差异（刻意为之）

`daemon/internal/api/projection.go` 向所有客户端下发完全一致的有序 `EventView.Parts`（按实际发生顺序保留 `thinking`、`text`、`hosted_tool_status`、`tool_call` 等片段，并在非流式完成态过滤仅含空白字符的 `text`/`thinking`）。

在此同一协议之上，**桌面端**与 **Android 端**采用两套**刻意区分**的时间线聚合策略，请勿在没有明确产品决策的情况下强行“统一”：

| 维度 | Desktop (`desktop/src/ui/chat_view.rs`) | Android (`.../feature/agent/`) |
| :--- | :--- | :--- |
| **聚合粒度** | **Part 级严格时序交错渲染**（`TurnSegment`） | **Event 级固定车道聚合**（`aggregateTurnParts`） |
| **单次模型调用内多段过渡语 + 托管搜索** | 严格还原真实先后顺序：例如 `思考 → 过渡语 1 → 搜索网页 4 次 → 过渡语 2 → web_fetch / 搜索` | 同一个 `event` 内所有 `thinking`、`hosted_tool_status`、`tool_call` 统一折叠到该轮正文上方，再合并展示该轮正文，减少卡片切碎 |
| **跨连续工具调用合并** | 相邻思考/托管工具/函数调用仍可放在同一个「执行过程」卡片；折叠时显示卡内模型调用和工具数，展开后按模型请求分段，不打乱正文与工具的顺序 | 相邻纯工具调用事件合并为同一个「执行过程」卡片；中间出现非空白正文时自然分段 |
| **Token 用量** | 单次用量在请求完成后固定到它的最后一个可见片段；整轮结束后另显示累计用量和模型调用数 | 沿用整轮聚合展示 |
| **设计意图** | 面向本地开发工作台长链路排查，强调还原模型每一次思考、播报与工具调用的精确时序 | 面向移动端阅读体验，保持每轮对话视觉紧凑、避免高频过渡语把执行过程拆得过碎 |

---

## 6. 开发调试与回归验证

### 本地开发启动

```bash
# macOS / Linux
chmod +x scripts/dev.sh scripts/bundle-macos.sh
./scripts/dev.sh
```

```powershell
# Windows
.\scripts\dev.ps1
```

### 单元测试与操控回归测试

新安装的桌面端默认加密会话库。已有数据库可从工作区设置启用加密，换机前请单独导出恢复密钥。详见[数据库加密、恢复和 CGO 构建](database-encryption.md)。

```bash
# 1. Go 守护进程全量单元测试
python3 scripts/build-tukad.py test
cd daemon

# 2. Rust 桌面端单元测试
cd ../desktop
cargo test --offline
```

> macOS 下若临时目录经过 `/var` 符号链接导致部分路径断言失败，可附带 `TMPDIR=/private/tmp` 运行 Go 测试。

```bash
# 3. 浏览器 / 桌面操控、子会话隔离与控制权回归测试（含竞态检测 + 扩展单测）
cd daemon
go test -race -gcflags="all=-N -l" \
  ./internal/subagentrun \
  ./internal/controlrun \
  ./internal/browseragent \
  ./internal/computeragent \
  ./internal/api \
  ./internal/harness
node --test internal/browseragent/tests/control.test.cjs
```
