# 系统架构、存储模型与打包签名指南

[README 总览](../README.md#系统架构)按用户入口展示系统。本文以**一个目标实例**为单位，说明请求怎样抵达、谁决定下一轮、工具在哪里执行，以及哪些数据会留下。生产域名和反向代理见[部署拓扑](deployment.md)，Android 的非 AI 请求见[移动业务分流](../android-bff/README.md#android-请求分流)。

## 1. 整体架构

### 执行内核

桌面 Sidecar 和无头服务运行同一个 Rust 二进制 `tukad`（Cargo 包 `tukad-rs`）。**Google ADK Go、Go 宿主和过渡期的 C ABI 已移除**，没有第二套模型循环或跨语言调用。独立的 [Go Relay](../relay/README.md) 只转发流量。旧会话格式和部分配置名仍然兼容，不能据此判断运行时。历史对照见[移除记录](../crates/tuka-harness/docs/GO-REMOVAL.md)。

### 一轮对话如何执行

以一次带工具调用的普通提交为例。下图是同一进程内的控制流，不是独立服务之间的 RPC。**队列决定下一条输入何时开始，Engine 决定当前执行段下一步允许做什么，Runtime 执行这些动作。**

```mermaid
sequenceDiagram
    participant H as tukad-rs 宿主
    participant S as tuka-store
    participant R as tuka-runtime
    participant E as tuka-harness Engine
    participant P as tuka-provider
    participant T as 工具注册表
    H->>S: 受理提交，按会话领取队首
    H->>R: 绑定 Agent、Session、模型和权限
    R->>S: 提交用户输入
    R->>E: 开始执行段
    E-->>R: Generate
    R->>R: 从持久事件投影有效历史
    R->>P: 按协议估算预算，通过后生成
    P-->>R: 流式预览，随后返回完整输出
    R->>E: Model（完成原因、调用、用量）
    E-->>R: Persist Model
    R->>S: 追加模型事件
    S-->>R: 写入成功
    R->>E: Committed（新 revision）
    E-->>R: 允许派发工具批次
    R->>T: 逐项授权，可并行的调用重叠执行
    T-->>R: 关联调用 ID，按原顺序汇总
    R->>E: 回报执行结果
    E-->>R: Persist Results
    R->>S: 追加工具结果
    S-->>R: 写入成功
    R->>E: Committed（新 revision）
    E-->>R: 继续生成、等待或结束
```

**两次写入是不同的安全边界**：模型事件写失败，工具不得执行；工具已执行但回执不明，重启后不能假定它没执行过。客户端看到流式参数不代表工具已执行，断开 SSE 也不取消运行。恢复依据是持久事件和队列状态，见[会话恢复](session-run-controller.md)与[问答断点](hitl-question-recovery.md)。

| 排查问题 | 代码入口与职责 |
| --- | --- |
| 谁受理、派发和结算？ | [API](../crates/tukad-rs/src/api.rs) 受理请求，[Worker](../crates/tukad-rs/src/worker.rs) 接入宿主资源，[运行协调器](../crates/tukad-rs/src/run/coordinator.rs) 按所有者管理预约、执行名额、领取和结算。[渠道](../crates/tukad-rs/src/channels/)接入飞书、微信和定时任务。 |
| 谁配置每个 Agent？ | [绑定器](../crates/tukad-rs/src/run/binding.rs) 按检查点、配置代次、模型目录版本、路由和思考档位决定是否复用。[MainAgent](../crates/tuka-agent/src/main_agent.rs) 装配快照、工具表、记忆和后台任务。[模型路由](../crates/tukad-rs/src/settings/routes.rs)可为子代理指定独立连接。 |
| 谁推进执行？ | [Agent::drive](../crates/tuka-runtime/src/agent.rs) 驱动 [Engine::advance](../crates/tuka-harness/src/engine.rs)。内核只处理状态和回执，不执行网络、SQL 或命令；产品路径不经过内核库的示例 Runner。 |
| 第二次模型请求包含什么？ | [Session](../crates/tuka-runtime/src/session/projection.rs) 从持久事件投影有效历史，[内核](../crates/tuka-harness/src/message.rs)配对调用与结果；[Provider](../crates/tuka-provider/src/lib.rs) 编码、估算预算、解码流。 |
| 谁执行和保存？ | [Runtime 工具注册表](../crates/tuka-runtime/src/tools.rs)调度[工具实现](../crates/tuka-tools/src/)；[tuka-store](../crates/tuka-store/src/lib.rs) 实现会话日志和文档存储，维护 SQLite / SQLCipher 与[持久队列](../crates/tuka-store/src/queue.rs)。 |

[接纳](../crates/tuka-runtime/src/agent/admission.rs)在模型切换时先预检请求，再提交输入。[重进](../crates/tuka-runtime/src/agent/recovery.rs)从最后一次已确认的写入恢复调用额度和用量。[生成](../crates/tuka-runtime/src/agent/generation.rs)管理单次请求、重试和预览重置。[工具批次](../crates/tuka-runtime/src/agent/batch.rs)保存调用原序、派发顺序及回执。只有模型事件已提交才能执行工具，只有结果已提交才能调用工具的确认回调。

[会话校验](../crates/tuka-runtime/src/session/validation.rs)先检查事件和当前前驱。日志写入成功后，[会话恢复](../crates/tuka-runtime/src/session/recovery.rs)推进状态和已提交事件的位置索引。写入结果不明时必须重新打开会话。各阶段的回归与性能数据见[运行时优化验收](runtime-optimization-report.md)，新旧版本对照命令见[性能复测](runtime-optimization-report.md#性能复测)。

[工作区](../crates/Cargo.toml)通过本地路径依赖引入 `tuka-harness`；[内核库](../crates/tuka-harness/README.md)有独立的 `Cargo.lock` 和测试入口。

### 实例连接

下图以一台运行桌面版 Tuka 的电脑为例。跨进程的箭头表示**谁发起连接**，框内的箭头表示请求交给谁处理。三个入口可以同时存在，远程访问不使用本机 Sidecar 的随机端口。

```mermaid
flowchart LR
    Local["本机桌面端"] -->|"回环 HTTP / SSE"| Private
    Peer["另一台桌面端或 Android"] -->|"HTTP 或 HTTPS"| Listen
    Peer -->|"WSS"| Relay["tuka-relay"]
    subgraph Host["目标机器上的 tukad"]
        Private["本机管理入口"]
        Listen["远程监听"] --> Remote["远程身份校验"]
        Tunnel["出站隧道"] --> Remote
        Private --> API["同一实例的 API"]
        Remote --> API
    end
    Tunnel -->|"WSS + yamux"| Relay
```

- **本机**：[桌面端](../desktop/src/sidecar.rs)托管引擎进程，连接本机管理入口。远端窗口只持有连接，不管理目标进程的生命周期。
- **直连与 SSH**：客户端访问目标的远程监听。桌面端还可通过 [SSH 本地端口转发](../desktop/src/ssh_tunnel.rs)抵达同一监听，即使它只绑定目标回环地址。SSH 不替代实例认证。
- **公网中继 V3**：目标 [tukad](../crates/tukad-rs/src/tunnel.rs) 主动连接 [Relay](../relay/README.md)，无需开启远程 TCP 监听。客户端校验配对指纹，内层 TLS 1.3 在目标引擎终止。Relay 能看到连接元数据，但不解密业务请求，也不决定设备的实例权限。

[直连监听](../crates/tukad-rs/src/remote.rs)使用 `remote_router`，[中继隧道](../crates/tukad-rs/src/tunnel/transport.rs)使用 `paired_router`。两者与本机入口共用 [API 路由表](../crates/tukad-rs/src/api.rs)，按来源区分身份和权限。独立运行的 `tukad` 不一定具备桌面版的全部入口；客户端应读取目标的 `GET /api/chat/capabilities`，区分服务能力 `features` 与当前身份的 `permissions`。

产品无头服务保留 `mode=headless`。`--addr` 主监听与独立 LAN 分别校验主凭据和共享 Token；两者的 `Tuka-Instance` 管理请求及 V3 设备 Bearer 可管理实例设置、模型、OAuth、渠道、项目和远程访问，终端另受开关控制。普通 Bearer 不因此升级为管理员。仅 LAN 管理连接可以使用自身 Token 分享 LAN、轮换共享凭据（`shareLan` / `rotateRemoteToken`）；SSH 不分享临时转发地址。实际配对和设备管理由目标本机执行，不向远端开放 MCP 管理或图形操控。

无头 CLI 使用[独立回环控制口](../crates/tukad-rs/src/api/remote_access/local.rs)，核对实例、启动代次、PID 和每次启动更换的凭据。控制口只提供接入所需操作，不代理通用 API。`remoteAccess.headlessEnabled` 和 `remoteAccess.tunnel.headlessEnabled` 独立于桌面开关，缺省均关闭；两种启动方式复用同一档案内的中继身份和授权记录。

### AI 助手页面的并发读取

同一页面内，只复用**仍在执行、且结果归属与参数完全相同**的读取，不在 HTTP 客户端或 Repository 按 URL 合并，也不缓存已完成的响应。普通重复触发复用当前请求；数据变更通知在对应请求结束后补读一次；写后强刷直接发起新读，旧结果不能覆盖新状态。写操作、命令校验和实时流独立执行。

- 桌面端由每个窗口的 [PageRead](../desktop/src/ui/app_shell/page_read.rs) 管理。侧栏按 `TaskListScope` 隔离置顶、未读、全部、各项目（含无项目）和搜索，另区分连接代际、筛选、搜索词、展开状态和条数。续页使用独立游标，不与首屏合并。各组仍分别并发调用 `GET /api/chat/sessions`，慢组不阻塞其他组。工作区上下文、Git、侧聊、模型和管理页各字段独立刷新，切换会话、项目和设置页签不复用旧请求。
- 桌面端主会话、各侧聊和编码子会话分别管理详情加载。加载期间收到同一会话的变更通知，成功后再补读一次；切换会话或重开标签时，旧响应不能覆盖新页面。主聊与侧聊的运行状态分别读取；设置、远程状态、飞书绑定和各渠道状态也并行刷新。
- Android 由各页面 ViewModel 持有独立读取状态，见 [Android 客户端说明](../android/docs/android-agent-client.md#页面内读取去重)。

两端对会话详情、子会话、项目、运行状态、模型、设置、记忆和定时任务等远程快照 GET 显式启用有限重试。发送或读取响应体时断线、超时或收到 HTTP 5xx，且目标仍在线、连接代际未变时，等待 350 毫秒后最多重试一次。桌面端的会话列表也使用此策略，Android 抽屉列表保留独立退避。HTTP 4xx、证书或公钥校验失败、JSON 格式错误不重试。写请求、连接探测、实时流和按游标恢复运行事件不叠加这层重试。

桌面端实现见 [snapshot.rs](../desktop/src/api/client/snapshot.rs)。网络错误提示不展示中继内部地址；按 `tuka::relay` 过滤传输日志，可用会话加载请求 ID 关联 `tuka::session_load` 的计时记录。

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
| 公网中继 V3 设备 Bearer | 所有有效的 V3 配对均可管理实例，`X-Tuka-Client` 仅用于展示。桌面端保留首次能力探测的 `permissions`，不发 `Tuka-Instance`。设备不能读取或重置共享 Token。 |
| 本机内部管理员 | 仍与远程身份分离；原始密钥显示、私有事件和本机专属 Artifact 路径恢复不因可编辑设置而开放。 |

两类远程管理请求均拒绝代理用户头、重复鉴权及查询串 `token` / `ticket`，权限按实际加载的服务裁剪。中继配对码生成、设备列表和单设备撤销仅限目标本机。`PUT /api/chat/settings` 的远程管理请求携带 `If-Match`，在设置写锁内核对 `revision`；缺失或过期返回 409。为兼容 Android，中继 Bearer 仅提交 `defaultModel` 且未带 `If-Match` 时沿用普通模型切换路径；带版本的请求不降级。

密钥只支持替换或显式清空，切换服务来源不能直接沿用旧密钥。`instance_settings_changed` 只通知失效，接收方按权限重读。远程 OAuth 在发起桌面绑定一次性回环回调，目标持有 PKCE、校验状态并通过 `POST /api/chat/auth/openai/complete` 完成交换。账号操作不触发宿主本机的自动重启流程。

`GET /api/chat/workspace/directories` 由目标解析绝对路径和链接，仅分页返回本层目录。项目落库再次校验根目录。预览仍走限定会话或项目的 `workspace/file`；远端媒体使用实例域内的逻辑地址，由专用下载器附加 Bearer，不在图片地址中放置实例 Token。上传本机附件走 multipart。

`POST /api/chat/instance/restart` 校验 `expectedBootId`，拒绝并发写、运行中会话及独立自动化任务。冻结后先返回 202，再由目标引擎退出、目标桌面的看门狗恢复。请求方只探测、不重放 POST；必须核对原 `instanceId`、新的 `bootId` 以及配置和模型可读性。`TUKA_MANAGED_RESTART_V1` 是父进程协议标记，不是访问凭证。

[远程终端](../crates/tukad-rs/src/api/terminals.rs)走独立的 `/api/chat/terminals` 接口，要求管理权限且目标允许终端（`permissions.useTerminal`）。交互式 PTY 的输入不进入对话队列，也不是 Agent 的 `shell` 工具调用。

### 会话运行与恢复

从 0.1.50 起，`tukad` 默认启用 `sessionRunsV1`。[启动代码](../crates/tukad-rs/src/main.rs)通过[存储层](../crates/tuka-store/src/desktop.rs)取得 `database.lock` 和 `tuka.db.runner.lock` 后恢复队列，再开放入口。同一实例按 `(app, user, sessionId)` 串行处理普通输入，不同会话独立调度。侧聊从主聊分叉，有自己的历史和队列，不继承主聊的执行权。

| 入口 | 如何执行 | 结果回到哪里 |
| --- | --- | --- |
| 桌面端、Android | 提交普通消息，独立读取运行快照与增量 | 有权访问该会话的客户端可重新连接，断开流不取消运行 |
| 飞书 WebSocket、微信 iLink 长轮询 | 桌面托管与无头服务均在进程内提交，调度器领取后交回原渠道执行 | 按原聊天及线程或联系人投递，跨端答题不会更换目标 |
| 定时任务 | 每次触发绑定独立会话，由调度执行器处理 | 结果保存在该会话，按绑定状态推送到渠道 |

[Queue](../crates/tuka-store/src/queue.rs) 保存待发、领取、版本与回执；[RunCoordinator](../crates/tukad-rs/src/run/coordinator.rs) 按会话调度。一次业务运行可跨多个执行段。实时引导更新当前轮，`ask_user` 按已提交的断点接续，模型内部续答不会领取下一条普通消息。

宿主执行容量为 16，上传处理容量为 4。飞书网关允许 16 个事件在途，不同聊天、话题可并行，同一路由的消息和卡片操作按到达顺序处理，完成后才回复对应事件。单条消息的图片并行下载并按原顺序入队。微信同账号的收件顺序、绑定状态和同步游标仍由同一轮询流程维护。

在线 SQLite / SQLCipher 使用一个写连接和 [4 个只读连接](../crates/tuka-store/src/readers.rs)。只读操作在各自的 WAL 快照内读取，避免跨语句拼接不同版本。旧桌面待答问题恢复需要连接级临时表，仍走写连接；离线只读检查不启用在线池。

详见[一次提交的时序、断线与重启恢复](session-run-controller.md#一次普通提交)、[持久化提问](hitl-question-recovery.md)和[渠道与定时任务](feishu-and-schedules.md)。

### 工具与子代理

[运行时](../crates/tuka-agent/src/main_agent.rs)为三种子代理配置独立的 Rust Agent、子会话和模型缓存身份。**子会话隔离的是模型上下文，不是进程或文件系统。** 主代理和子代理都在 `tukad` 进程内运行；`agent-browser`、`win-ctl` 和 `mac-ctl` 是目标机器上的外部程序。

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

这里有五种不同的调度，排查“任务还在等什么”时要分别看：

| 机制 | 决定什么 | 边界 |
| --- | --- | --- |
| [会话队列](session-run-controller.md) | 下一条用户输入何时开始 | 只管本会话；子代理不是侧聊，也不占下一条消息的位置 |
| [模型请求](../crates/tuka-provider/src/) | 模型能否在一条回复中给出多个调用 | 有工具时，Chat 和除通用 `Compatible` 外的 Responses 配置显式发 `parallel_tool_calls: true`。`Compatible` 省略而非设为 `false`，Gemini 走原生工具协议 |
| [同批执行](../crates/tuka-runtime/src/agent/batch.rs) | 本轮哪些调用能重叠 | 连续可并行调用默认 8 路，任一返回即可补位。完成事件实时发送，提交给模型的结果按原调用顺序排列 |
| [后台任务](async-tasks.md) | 主 Agent 是否等待工具返回 | 启用 `asyncTasksV1` 时，[编码子代理](../crates/tuka-agent/src/tasks/tools.rs)默认后台运行；Shell、浏览器和电脑操控默认同步。后台完成不会自行唤醒空闲会话 |
| [设备控制权](../crates/tuka-tools/src/control/registry.rs) | 哪个任务可以操控目标设备 | 电脑操控之间串行；支持并行的 Browser Bridge 可让不同标签页组并行。编码任务不受该锁保护，并行修改同一文件可能冲突 |

同批 Shell、文件工具、网络请求、MCP 和子代理可以并行，权限仍逐次校验。单个工具实例按规范化路径协调 `Read`、`Write` 和 `Edit`，同文件可并发读，写入依调用顺序互斥。`apply_patch` 作为多文件操作单独调度。Shell 不解析脚本依赖；有先后关系的命令应合并成一条脚本或分批调用。跨会话和子代理间的同文件写入由调用方协调。

[外部 Agent](../README.md#外部-agent-复用) 可经本机 CLI 或电脑操控 MCP 调用独立自动化任务，复用设备控制权管理，不向用户会话排队。浏览器的本地 CDP Relay 用于连接扩展，与跨机器的 `tuka-relay` 无关。详见[自动化指南](automation.md)。

#### macOS 原生电脑操控

`computer_agent` 隔离快照与视觉回读，`tukad` 串行调用 `mac-ctl` 并在写前校验能力版本。CLI 与原生 MCP 共用 Swift `Engine`；只读使用 AX / ScreenCaptureKit，写入按动作选择 AX、定向进程事件或临时激活。详见[分层架构与失败语义](background-automation.md)。

## 2. 多模型引擎与弹性上下文

Tuka 在 [模型连接](../crates/tukad-rs/src/connections.rs) 中构建统一模型栈。新增厂商、排查工具续接或核对签名字段时，参阅[多厂商回放指南与接入规范](model-provider-replay.md)。

### 模型连接与路由

| Provider | 协议 / 接入方式 | 特色能力 |
| :--- | :--- | :--- |
| **OpenAI** | Responses API（API Key 或 Sign in with ChatGPT OAuth） | 支持自定义 `BaseURL`（OAuth 锁定官方端点）、高思考级别、上下文自动压缩、Prompt Cache 路由 |
| **DeepSeek** | Responses 兼容接口 | 固定使用 `deepseek-flash` 处理文字和图片，联网搜索默认使用 DeepSeek 原生独立 Search API（`/v1/tools/search`），也支持按自定义优先级桥接其他模型（Grok / OpenAI / Gemini）内置搜索能力 |
| **OpenCode Go** | 固定网关 `https://opencode.ai/inference/go/openai/v1/responses` | 独立的 `opencode-go` 配置与目录缓存，默认 `deepseek-v4.1-flash`；搜索复用已有提供商，详见[配置说明](local-development.md#opencode-go) |
| **三方 Responses API** | 独立 Bearer Key、默认 `GET /models`（可配置自定义模型目录 URL `catalogUrl`）、流式 `POST /responses` | 多套命名连接共存，按目录声明投影模型、图片、预算与强度；不读取其他客户端凭据 |
| **Grok (xAI)** | Responses API | 内置原生 Hosted Web Search，支持高上下文预算 |
| **Google Gemini** | Vertex AI（API Key / GCP ADC / 服务账号 JSON）或 Google AI Studio | 支持 Thought Signatures 保留、原生 Web Search、超大上下文窗口 |

- **三方连接身份**：所有连接共用 `third-party-responses` 类型，不按名称或地址划分供应商。`tukad` 逐个模型解析上游目录的扩展字段，只向客户端返回统一的模型能力。`responses-` 加 32 位随机小写十六进制是持久连接 ID。配置文件保存连接，SQLite 以 ID 保存选择覆盖。会话、运行栈、目录、工具续轮均绑定 ID，不按显示名或模型名重绑。`GET /api/chat/models` 的 `name` 仍为路由键，`displayName` 和 `providerType` 用于展示。同源目录携带连接密钥，跨源目录默认匿名，仅在显式设置 `catalogSendKey` 后发送密钥。目录缓存按 ID、地址、`catalogUrl`、目录授权状态和凭据指纹隔离；草稿不写缓存，发布新配置时使已删除、换地址或换钥的旧缓存失效。
- **三方请求**：`store:false`，在 `input` 中发送 developer 指令和有效历史，不发送 `previous_response_id`，不跨连接转发私有回放项。标题使用自动强度；会话和压缩请求按绑定模型的档位编码，显式选择才发 `reasoning.effort`。`advertisedDefaultThinking` 仅作提示；空档位只允许自动。仅明确支持图片时才放行附件和含图片的历史。
- **OpenCode Go 和三方 Responses 的工具续接**按上游顺序回放推理项、正文与工具调用，去掉推理项的输出态 `status`。工具签名按调用 ID 和工具名核对，只回填到对应调用。请求参数、展示文本与私有回放数据是三件事，见[第二轮请求示例](model-provider-replay.md#2-用两个请求核对回放)。
- **网关思考展示**使用明文或摘要增量，也支持仅在终态返回的摘要。同一输出项只展示一次。思考 Token 数与正文分开传输，密文和工具签名只用于续接。详见[思考展示与用量统计](model-provider-replay.md#思考展示与用量统计)。
- **统一搜索**：DeepSeek、OpenCode Go 和未启用服务端搜索的三方连接按[统一策略与旧配置过渡规则](local-development.md#统一联网搜索)绑定一个 `web_search` 实现。只将搜索参数交给选定来源，使用其自己的凭据，失败不串发。全关时保留工具声明并报告不可用。配置更新后重建受影响的借用者，运行中的轮次沿用原快照。启用了连接级 `hostedTools: ["web_search"]` 的三方连接直接向该服务注册托管 `web_search` 并跳过本地函数工具；内置 OpenAI、Grok、Gemini 保留各自实现。
- **OpenCode Go 路由**：复用 Responses 编码器，设置 `store=false`。`x-opencode-session` 使用当前会话的缓存键。`web_search` 走本地函数，不向该网关发送托管搜索声明。
- **DeepSeek 配置**：仍可设置 API Key 和 Base URL；旧的 `DEEPSEEK_MODEL`、`DEEPSEEK_VISION_MODEL`、`deepseek.model`、`deepseek.visionModel` 不再生效。
- **子代理与辅助请求**：Coding、Browser、Computer 可分别[配置路由](../crates/tukad-rs/src/settings/routes.rs)，未覆盖时沿用父模型。前台摘要使用发起它的 Agent 的模型、静态前缀和缓存身份。`inspect_image` 将图片排入下一次推理，不调用独立视觉模型。
- **[标题生成](../crates/tukad-rs/src/title.rs)**：新会话先显示首条消息摘要。符合条件的首条消息落库后，守护进程在后台与主回复并行生成标题；正文结束不等待标题。只有首条事件、原标题仍匹配且用户未手动改名时才写回并广播 `session_title_updated`。
- **辅助请求的思考等级**：内置 OpenAI（含 OAuth）、Grok、Gemini 的标题请求选择目录明确支持的最低档位；[独立模型搜索](../crates/tukad-rs/src/settings/search.rs)选择搜索来源模型明确支持的、不低于 `low` 的最低档位。目录缺失、只有推断值或没有符合条件的档位时省略参数。两者只读连接对应的内存目录，不额外发起探测，目录刷新不影响在途请求。正文、原生托管搜索和 DeepSeek 独立搜索不受影响。

### 记忆、重试与上下文压缩

- **长期记忆**由 `memory.enabled` 控制，默认关闭。启用后，[记忆服务](../crates/tuka-agent/src/memory.rs)独立于模型提供商运行。助手可在会话内主动调用 `memory_write` 和 `memory_delete`，用户可通过各端界面手动管理笔记。会话结束后不再触发模型调用来生成记忆。[记忆插件](../crates/tuka-agent/src/memory.rs)只在符合条件的会话首轮和压缩后的下一轮追加快照。编辑笔记不会改写历史快照、系统指令或工具声明。
- **执行预算**：[产品配置](../crates/tukad-rs/src/settings.rs)兼容 `ADK_MAX_LLM_CALLS`。未设置、空值或非正整数对应内核的 `0`（不限次数）；正整数分别应用于主、子代理，非空且无法解析为整数时回退到 500。不要用隔离开发入口的默认值推断产品限制。
- **重试**：[Runtime](../crates/tuka-runtime/src/agent/generation.rs) 对传输、超时、截断和重复输出错误默认最多尝试 3 次，限流最多 6 次（均含首次）。指数退避带抖动，限流还考虑 `Retry-After`。重试不重复派发已执行的工具。
- **输入和输出预算**：[选模](../crates/tukad-rs/src/settings.rs)取目录中输入上限与共享窗口的较小值，结合本地限制；输出额度单独处理。切换到更小的窗口时，Runtime 在写入用户事件前预检历史、附件和本次输入。拒绝切换时不靠压缩强行通过。OAuth Responses 不发送 `max_output_tokens`。
- **上下文压缩**：[Provider](../crates/tuka-provider/src/estimate.rs) 按候选请求估算，前台默认达到输入上限的 95% 时触发。优先压缩完整有效历史；摘要指令也放不下时只压缩安全前缀，保留未覆盖的后缀。前台另保护本轮首条用户消息。检查点提交后重建请求，当前执行段不重新扫描工作区。手动、闲时入口的并发保护和收益检查见[压缩机制与配置](context-compaction.md)。

### 提示词与缓存

- **稳定前缀**：[Agent](../crates/tuka-runtime/src/agent.rs) 分开管理 `Prefix`、持久历史和 `Tail`。Auto 与 Plan 不切换工具声明；动态上下文追加到请求尾部，不原地改写历史。工作区规则与技能目录在[会话绑定时](workbench-and-context.md#工作区快照何时更新)按检查点复用或刷新。
- **缓存身份**：[Scope::cache_key](../crates/tuka-runtime/src/contract.rs) 由应用、用户、会话、模型和 Agent 生成。前台摘要与发起请求共用该键，子代理不使用父会话的键。缓存身份不代替连接权限或私有回放数据的归属检查。
- **OpenAI OAuth**：[Responses 编码器](../crates/tuka-provider/src/responses/mod.rs)将系统消息作为 `developer` 放入 `input`，不抽到顶层 `instructions`。非空 `prompt_cache_key` 同步写入 [HTTP 头](../crates/tuka-provider/src/lib.rs) `session_id`。排障时用[编码回归](../crates/tuka-provider/src/stream.rs)核对字段和顺序；服务端命中量不是固定保证。
- **系统提示词设计原则（面向现代推理 / 编码模型）**：
  - **留边界、砍微操（Less is More）**：现代 GPT（GPT-5+/Codex）与 Gemini 推理模型会高度字面化地遵循指令。主系统提示词（`crates/tuka-agent/assets/`）只写清不可违背的**硬红线**（安全、权限边界、事实性、停止条件）与高层次目标，不编写过程级微操（如“修改前核对 git 状态”、“每步如何切片读文件”），避免字面严格遵循叠加自回归惯性诱发机械重复调用（历史上曾因“修改前核对 git 状态”在并行改动场景下触发上百次重复 `git status --short` 前缀）。
  - **优先做减法而非“补丁叠补丁”**：排查 Agent 异常行为时，优先删减冲突或过细的旧规则、审视工具描述与思考强度配置，而非针对个案继续堆叠反面禁令，防止过度提示（over-prompting）稀释注意力或制造新的死板行为。
  - **压缩提示词**按主代理和子代理分别使用六节模板。仅本次响应生成交接摘要，避免将压缩请求误记为用户暂停任务，并为检查点添加续跑提示。

### 运行遥测

可通过环境变量或 `config.json` 的 `telemetry` 字段开启 OpenTelemetry / APMPlus OTLP 上报，记录 LLM Span 与 Token 指标。

[遥测](../crates/tukad-rs/src/telemetry.rs)由 Rust 服务管理。关闭内容采集时使用 `OBSERVABILITY_OPENTELEMETRY_TRACE_CONTENT=false`。

### 临时视觉输入与截图复核

浏览器和电脑子代理主动截图或裁剪后，下一次推理可直接查看。子代理可在最终汇报末行写 `<selected_screenshots>["shot-1.png","crop-2.png"]</selected_screenshots>`，按优先级选择最多两张本次任务的截图。服务按本次截图清单匹配文件名、相对路径或绝对路径，移除有效尾行，并在主代理首次接收结果时临时附图，覆盖同步返回、`await_task` 和后台通知。普通正文引用和截图列表不会触发传图。主代理仍可按路径复核其他截图，推荐和交付截图的数量不受查看额度限制。

`inspect_image` 读取工作区图片、Run 截图、本地媒体 URI 或公网图片，返回 `queued` 元数据而非视觉结论，不调用独立模型。图片来源统一使用 `source`，由工具自动识别。单图可用 `{"source":"shot.png"}`，对比可用 `{"images":[{"source":"before.png","label":"修改前"},{"source":"after.png","label":"修改后"}],"question":"比较顶部留白"}`。GIF 只取首帧。调用方下一次模型请求在历史末尾附加图片和可选关注点，临时图片合计最多两张，显式查看优先于自动截图，普通用户附件不受影响。需要查看更多时可分批调用。

工具和模型回调在宿主按调用方会话及 invocation 隔离。易失图片不写回会话历史，压缩保留请求尾部，后续推理不会因历史回执重新读图。不支持视觉的模型退回文字提示，不再尝试通过同一工具间接看图。

### MCP 客户端的权限、缓存与连接

主 Agent 在各 Provider 上固定声明 `mcp_search` 和 `mcp_call`。本机配置增删、权限变化和工具变更均不会改写声明或系统指令。首次有已启用服务时以及压缩后的新一轮，运行时从内存追加一条标记为 `[MCP server catalog · external data]` 的内部目录事件。已发现的服务同时保留 `description`、`instructions` 和每个允许使用的工具的名称、`description`。除凭据脱敏外，换行、空白、Markdown、URL 和多语言文本原样保留。未提供的服务描述或指导留空，不从工具描述拼接摘要。目录按服务 ID 和工具名排序，长度随服务说明和工具数量增长。外部数据不改变系统指令或调用权限，旧事件不回写。常规对话不会因此启动程序或联网。

MCP 的 `tools/list` 会随工具定义一起返回 `inputSchema`。守护进程将它保留在内存中，首次目录和磁盘缓存均不包含 Schema。模型用 `mcp_search` 按服务或工具查询时才会收到对应定义。无参查询按页列出服务信息。实际执行时仍会用当前连接的 Schema 校验参数。

桌面托管的 App 在模型切换时保留同一个 Manager。本机管理接口位于 `/api/chat/mcp/servers`，要求本机管理员、默认用户、无委托身份。远程管理权限不包含 `manageMcp`。仅通过认证且获得执行资格的默认用户普通会话可以调用；共享队列按提交时的权限重新校验，不能因改由后台派发而提升权限。未传入资格的调用、headless、飞书、微信、定时任务和独立自动化任务不能使用这些服务。

导入原子保存并默认禁用。启用、编辑、删除和黑名单变更均校验 revision。信任绑定命令、参数、工作目录、目标和凭据配置。管理探测使用独立短连接，聊天连接按服务代际、用户与会话隔离，空闲 10 分钟回收。同一会话内同一服务的连接按序收发，不同会话或不同服务可并行；连接预算为 32，同时最多发现 6 个服务。显式环境变量引用的目录不落盘，其他服务缓存脱敏后完整的描述与指导。旧版截断缓存会失效，等待下一次显式刷新或发现。服务返回失败和传输结果未知分别标记为 `tool_error` 与 `outcome_unknown`，后者不会自动重试。

模型调用传入 `server`、`name` 和 `arguments_json`。最后一项是单个 JSON 对象的字符串，空参数传 `"{}"`。这样可以避免在校验前把大整数舍入。数字绝对值达到 2^53 时拒绝调用。SDK 收到的是经过本地 Schema 校验的原始对象。搜索和调用各有 48 KiB 回包预算。结果进入模型和会话，已知凭据与常见敏感键会被遮盖，不能保证识别任意业务秘密。服务程序以本机用户权限运行，用户仍需确认具体业务操作的授权。

### 按需后台工具

[TaskBook](../crates/tuka-agent/src/tasks/book.rs) 按会话管理任务，宿主复用活跃任务的状态。同步工具不会因耗时自动转后台。后台执行不持有会话运行预约，不自行追加父历史，也不唤醒空闲会话。主 Agent 可用 `await_task` 等待结果；未取走的终态结果在后续主模型请求前投递。SQLite 记录任务与通知，但不保存可重放的执行队列。详见[后台任务协议与恢复边界](async-tasks.md)。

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
├── relay-devices-v3.json           # 已配对设备授权摘要，不含一次性配对码
├── relay-endpoint.json          # 无头本机控制口与临时凭据（私有，退出时清理）
├── computer-endpoint.json       # 主监听地址与凭据（私有；无头主监听不具备本机权限）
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

> 图片与文档附件按哈希前两位分目录，[落盘路径](../crates/tuka-store/src/media.rs)为 `media/blobs/<sha256 前两位>/<sha256>`，SQLite 会话中仅引用 `tuka-media://<sha256>`，仅在发送给大模型时按需实时编码为 Base64 Data URI，避免数据库体积膨胀。

### 方案版本与会话可见性

[工作台](../crates/tuka-agent/src/work.rs)与 [Artifact 存储](../crates/tuka-store/src/artifacts.rs)共同维护文档正文、版本和提交状态。会话通过已提交的工具回执与版本索引读取可见内容。详见[会话工作产物](work-artifacts.md)。

### SQLite 与历史数据

[存储服务](../crates/tuka-store/src/desktop.rs)沿用桌面端的 SQLite / SQLCipher 数据格式。[Store::commit_entry](../crates/tuka-store/src/lib.rs) 校验前一事件与修订号，追加 `journal` 并同步更新队列；桌面库在同一事务内通过[兼容投影](../crates/tuka-store/src/desktop/bridge.rs)维护已有 `sessions` / `events` 格式。读取历史数据时，[兼容层](../crates/tuka-store/src/legacy/)将旧记录交给 Runtime，不需要启动旧服务。[持久队列](../crates/tuka-store/src/queue.rs)记录提交、执行、回执与恢复状态。数据库密钥由桌面进程通过 stdin 传入。版本切换前应结束所有写入者，不允许两套进程同时写同一资料目录。

- [会话控制器](session-run-controller.md)说明队列与执行结果的恢复边界。
- [数据库加密与恢复](database-encryption.md)说明备份、密钥、加解密操作和各平台依赖。
- [历史修改](../crates/tukad-rs/src/api/history.rs)与[工作产物](work-artifacts.md)保留原有会话和文件的关联。

---

## 4. 打包、内置工具与平台签名

### macOS 自包含应用与持久签名

```bash
./scripts/bundle-macos.sh            # 生成 dist/Tuka.app
./scripts/bundle-macos.sh --install  # 生成并安装到 /Applications/Tuka.app
open /Applications/Tuka.app
```

- **内置 ripgrep（`rg`）与 `agent-browser`**：打包脚本会构建并内置 `rg`，并下载校验固定版本的原生 `agent-browser` 二进制至与 `tukad` 同目录（一并纳入持久证书签名与最小 `PATH` 验证）；文件搜索由 Rust 在进程内执行，浏览器子代理优先使用同目录随附二进制，因此从 Finder 直接启动或在新机器安装时无需依赖 Homebrew / Node.js `PATH`。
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

[会话投影](../crates/tukad-rs/src/view.rs) 将持久消息中的块按顺序转换为客户端事件的 `parts` 数组，包括 `thinking`、`text`、`hosted_tool_status`、`tool_call` 和 `tool_result` 等片段。它不下发模型的私有回放块，也不把等待答题的中间回执展示成最终结果。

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

新安装的桌面端默认加密会话库。已有数据库可从工作区设置启用加密，换机前请单独导出恢复密钥。详见[数据库加密、恢复和原生构建](database-encryption.md)。

```bash
# 1. 服务模块测试
python3 scripts/build-tukad.py test -- -p tukad-rs --test http

# 2. 桌面端原生测试
python3 scripts/test-desktop.py regression --suite unit

# 3. Browser Bridge 的命令与隔离
node --test crates/tuka-tools/tests/control.test.cjs
```
