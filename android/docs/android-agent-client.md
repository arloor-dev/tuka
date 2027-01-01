# Android Agent 客户端

Android 先将附件上传到选中的 Tuka 目标。支持 `sessionRunsV1` 时命令和订阅分离，旧目标才通过 `run_sse` 发送消息。断线不等于停止任务：客户端优先续订 `run-stream`，必要时通过 `run_events` 追赶，最终以持久化会话详情和队列快照为准。

## 页面内读取去重

[PageRead](../app/src/main/java/com/arloor/tuka/feature/PageRead.kt) 由 ViewModel 按显示区域分别持有，普通刷新仅复用相同参数的在途请求，完成后再点刷新会重新读取。数据变更通知在每次在途读取期间最多留一次补刷；写后对账不复用写前快照。没有全局 URL 合并或统一重试拦截器。

- 抽屉是扁平列表，按连接目标、搜索词、仅收藏、游标和条数区分。首屏和更多独立；切换筛选、目标或服务端启动代际会取消过期请求及退避。网络错误或 5xx 沿用 1.2 秒和 2.8 秒两次退避，只重试列表 GET，不叠加下述快照重试，失败保留已有数据。
- 聊天详情的首次加载与空闲对账共用一个 `PageRead`。加载期间收到多次变更通知只排一次补读；切换会话、服务端重启或回滚会取消旧读。首次加载失败可重新选择同一会话。编码子会话加载期间收到的重连信号也会合并补读。
- 显示用运行快照、侧聊列表和模型目录独立，区分会话代际、父会话或模型提供商。命令、编辑租约、删除预检和流恢复仍单独读取所需快照。
- 助手和设置页不共享模型或目标探测请求。定时任务列表与飞书绑定分别并发，不与设置页合并。记忆列表、详情和编辑前的版本校验分开。

[AgentRepository](../app/src/main/java/com/arloor/tuka/core/agent/AgentRepository.kt) 的 `readSnapshot` 仅用于指定的只读 GET，包括会话与子会话详情、项目、运行状态、模型、设置、记忆和定时任务。发送或读取响应体时发生网络错误，或收到 HTTP 5xx，等待 350 毫秒后最多重试一次；重试前核对当前目标、凭据、实例和启动代际。任务取消、目标离线、HTTP 4xx、证书或公钥校验失败、JSON 解析错误均不重试。网络错误提示不展示内部地址。写操作、探测、SSE、运行事件游标恢复及已有恢复逻辑的模型写后同步不使用此策略。

## 目标与接口路径

`AgentScreen` → `AgentViewModel` → `AgentRepository`（OkHttp）。[TukaTargetStore](../app/src/main/java/com/arloor/tuka/core/agent/TukaTargetStore.kt) 管理用户配置的目标与当前选择。下文的路径均相对于当前 `TukaTarget.baseUrl`。

| 目标 | `baseUrl` | 请求如何到达 `tukad` |
| --- | --- | --- |
| HTTP(S) 直连 | 手动配置或 `tuka://connect` 导入的目标根地址 | 使用目标的实例凭据直连。 |
| 公网中继 V3 | 配对得到的 `https://<中继域名>/i/<设备指纹>` | [RelayTransport](../app/src/main/java/com/arloor/tuka/core/agent/RelayTransport.kt) 使用独立 BCJSSE 在 WebSocket 内建立 TLS 1.3（ML-KEM-768、ML-DSA-65、AES-256-GCM），校验指纹后传输业务请求。V2 目标须重新配对。 |

两种连接都不经过 [Android BFF](../../android-bff/README.md#android-请求分流)。发送消息使用 `${target.baseUrl}/api/chat/submissions` 或旧接口 `${target.baseUrl}/api/chat/run_sse`，中继传输层会移除外层路由前缀。

实现入口：

- [AgentRepository.kt](../app/src/main/java/com/arloor/tuka/core/agent/AgentRepository.kt)
- [AgentViewModel.kt](../app/src/main/java/com/arloor/tuka/feature/agent/AgentViewModel.kt)
- [AgentStreamService.kt](../app/src/main/java/com/arloor/tuka/core/agent/AgentStreamService.kt)

## 共享队列与侧聊

- 接收能力后，`AgentViewModel` 将新操作 ID 按目标和实例保存到本机，落盘成功后调用 `submitRun`。有回执即由 daemon 持有，以 `itemId` 展示；超时、重建后只查询原操作，不转交旧队列。`sessionReady` 为真才打开首轮会话。若重启时仅创建了排队记录，在「未建会话」里显式处理。
- `SessionRunState` 按实例、boot、会话、历史代际和版本归并；增量绑定 `runId`，失配重读。后台不取消已受理任务。暂停与停止不同；回答问题仍走原问题 ID。编辑冲突时可以追加到当前草稿或重读远端。受限端不能编辑本机权限的输入。
- 两项能力 `sessionRunsV1`、`sideChatsV1` 均可用时，主聊可进入侧聊列表。新建只显示独立草稿，首发时才 fork；已有侧聊可继续、改名或确认删除。返回主聊复用原输入及滚动位置。子会话不能继续分叉，`parentSessionId` 不能当作工具子代理标识。
- [协议、错误码、重启与验证](../../docs/session-run-controller.md)；下文无版本的发送、SSE 和停止描述仅适用于兼容路径。

## 兼容路径：发送一轮

1. 用 `GET /api/chat/capabilities` 探测目标能力，`GET /api/chat/models` 获取默认模型、模型目录和附件支持情况。
2. 有附件时先上传，发送时在界面插入 `local=true` 的用户消息。
3. `POST /api/chat/run_sse` 发送 `message`，可附 `sessionId`、`model`、`mode`、`projectId`、`images`、`files`。新会话省略 `sessionId`，仅新建时传选中的 `projectId`；已有会话沿用绑定的模型提供商。计划模式传 `mode: "plan"`，详见[会话工作产物](../../docs/work-artifacts.md)。
4. 收到 `session` 帧后，用返回的 `sessionId` 关联本轮事件与会话。生成中再次发送的消息进入 `queuedMessages`，可以编辑或删除；当前轮或恢复流程结束后再续发。

[服务端](../../crates/tukad-rs/src/api.rs) 对去除首尾空白的消息按 UTF-8 字节数校验，上限 **64 KiB**，不是固定字符数。文本为空时必须有附件。

## SSE 帧

`AgentRepository` 为 `run_sse` 使用无限读取超时的客户端（`readTimeout = 0`）。`readAgentSse` 解析以下帧：

| `event:` | 含义 |
| --- | --- |
| `session` | 绑定会话 |
| `event` 或无名 `message` | 一条 `AgentEvent` |
| `error` | 模型/限流等失败，随后流结束 |
| `done` | 本轮结束 |
| 注释行 `:` | 忽略 |
| `data: [DONE]` | 当作 `done` |

无名 message 若 JSON 里带 `type` / `event` 字段，按内嵌类型分发。另有独立的 `GET /api/chat/events` 全局事件流，用于感知其他客户端发起的运行、待回答问题等状态变化。

## 展示合并

`AgentViewModel.kt` 中的 `mergeIncomingEvent` 按以下规则合并事件：

- Session 是权威历史：只含非 partial 的 canonical event，可随时 replay。
- 同 `id`：非 partial 覆盖 partial。
- 同 `responseId`：partial 做 part 增量合并；最终快照替换预览。
- `reset=true`：丢掉该 response 的 partial 预览。
- 服务端回显的用户消息替换本地乐观消息：匹配去除首尾空白的文本，并分别按顺序比对图片和文件的名称、MIME 类型。

用户气泡看 `Event.author == user`，不要看 `Content.role`。thinking / tool_call / hosted_tool_status 与正文分开渲染。

## 断线恢复

`tukad` 将运行上下文与 HTTP 请求分离，SSE 断开后**不自动取消**运行。

### 共享运行（`sessionRunsV1`）

[SharedRunSync.kt](../app/src/main/java/com/arloor/tuka/feature/agent/SharedRunSync.kt) 对直连和公网中继使用同一策略：

- SSE 意外结束时先显示已接收的增量，不重读历史、不重发消息。每个 `event` 推进一次游标，即使没收到下一帧 `cursor` 也能续订。`input_committed` 和轮询返回的 `eventId` 只确认一次。即使用户事件先到，也会清掉对应的本地占位。
- 收到运行快照和提交回执后，按 `active.itemId` 匹配本次输入。若 `committedEventId` 已存在，立即用正式事件 ID 替换临时气泡。其他客户端的输入不会确认本机草稿，后续队列消息只显示在待发列表。
- 握手前兼容当前游标的心跳。绑定运行后，同一游标也可更新问题和并行工具的完成状态。只有游标的帧不会清空卡片或强制刷新正文。终帧和重连后的首个有效页面也会同步这些状态。
- 提交回答时固定原连接目标，按会话和 `requestId` 隔离提交状态与错误。另一端抢先回答导致 409 时会重新查询等待列表。
- 共享流、旧版 `run_sse` 和全局 `events` 都在独立读线程上等待接收端腾出空间。UI 繁忙时仍要按序交付正文、问题关闭通知和结束帧，取消订阅时会中断读线程。
- 分别等待 250 ms、750 ms 重连。连续失败后切换到 1.5 秒一次的轮询；有后续分页时立即追赶。每 4 次追平后利用下一次轮询前的间隔尝试 SSE，首帧最多等 1.5 秒。两种传输串行使用同一个游标，不并发写入。
- 正常结束或业务错误时校准快照和历史。游标失效或身份不符时不盲目重放；同一轮重置后等待持久化历史，新轮次从零订阅。
- `adb logcat -s TukaRunSync:I` 可查看连接、重试、降级和恢复（`sse_connected ... probe=true`）记录。只记连接方式、游标、重试间隔和原因类别，不记地址、凭据、异常原文或对话内容。

### 兼容路径（`run_sse`）

1. 目标未切换、已收到消息包且已有会话 ID，流未报告失败也未正常完成，并且没有主动停止或禁止恢复时，进入恢复流程。
2. 设置 `backgroundSyncing = true`，从 `cursor=0` 重放首批事件时先清除旧 partial 预览。
3. 可立即发起首次请求，此后按 1.5 秒间隔拉取 `GET /api/chat/sessions/{id}/run_events?cursor=...`，用 `nextCursor` 推进。`cursor` 只对**这一次 run** 有意义。
4. 把 batch 里的 event（含 partial）合并进当前会话。
5. `running=false` 后 `GET` 会话详情，用持久 events 覆盖，清掉临时流。
6. 若对账时发现会话又 `running`（紧接着开始了新 run），cursor 归零再进下一轮。

打开一个 `running=true` 的旧会话，也会走同一套 `startSessionSync`，所以杀进程后仍能续上。

流还没建立就失败（连不上、HTTP 错）不当作恢复，直接报错，并撤掉未得到服务端确认的乐观用户消息。

## 保活

流式期间 `AgentStreamKeepAlive` 拉起 `AgentStreamService`：

- 前台服务 `dataSync`，通知「AI 助手正在生成回答」；
- partial wake lock，超时 10 分钟。

结束、失败、取消时停止服务。若系统已受理启动但尚未回调，主线程先记录停止请求。服务进入前台后再按本次 `startId` 自停，这条路径不获取 wake lock。下一轮在回调前到达时会接管待启动的服务。系统拒绝后台启动时本地 Flow 仍继续，断线后按上述策略恢复。

相关权限在 `AndroidManifest.xml`：`FOREGROUND_SERVICE`、`FOREGROUND_SERVICE_DATA_SYNC`、`WAKE_LOCK`、`POST_NOTIFICATIONS`。

## 取消

共享模式下，有问题卡片时先核对当前 `questionId`，再定向发送 `cancel_question`。普通生成按运行 ID 停止，尚在提交时按操作 ID 取消。停止后用快照与持久历史确认结果。旧模式通过 `POST /api/chat/sessions/{id}/cancel` 停止服务端运行。

## 附件

1. 选取图片或文件后调用 `uploadMedia`。支持以下来源：
   - 应用内相册（`AgentGalleryPicker.kt`）：读 MediaStore，只列 jpeg/png/webp/gif；点缩略图进入大图预览（左右滑、双指/双击缩放），预览页可直接勾选，按勾选顺序上传。需要 `READ_MEDIA_IMAGES`（Android 14+ 可只授权部分照片，横幅里点「管理」重新选择；≤ Android 12 用 `READ_EXTERNAL_STORAGE`）；拒绝授权时回退到系统 Photo Picker。
   - 输入框粘贴 / 输入法插图 / 拖放：输入框用 `TextFieldState` + `Modifier.contentReceiver`，剪贴板里的图片 URI 走附件上传，文字照常插入。
   - 相机、系统文件选择器。
2. 图片支持 JPEG、PNG、WebP、GIF；文档类型按 `agentDocumentMimeType` 判断。客户端每轮最多 **4 个附件**（图片与文件合计），单个不超过 **10 MiB**，合计不超过 **20 MiB**，计入上传中的预留字节。
3. `POST /api/chat/media` 使用 multipart 字段 `file`，从响应的 `media` 对象读取 `id`、`name`、`mimeType`、`size`、`uri`、`url`。目标 `tukad` 的[本地媒体存储](../../crates/tuka-store/src/media.rs)按 SHA-256 寻址，持久化引用为 `tuka-media://<sha256>`，展示路径为 `/api/chat/media/<sha256>`。
4. `submissions` 或 `run_sse` 的 `images` / `files` 各项传 `{name, mimeType, url}`，V1 使用已保存的媒体 URI。不要重复发送文件字节。

## 设置与会话管理

对话顶栏独立保留当前主会话摘要，不依赖抽屉当前页、搜索结果或「仅收藏」筛选。新会话先用首条消息预览；`session_title_updated` 即使在正文结束后到达，也会按会话 ID 更新顶栏与列表。已发出的详情或列表请求返回时保留读取期间收到的新标题；重连后仍可用新快照补齐漏收的通知。

| 功能 | 当前 Android 行为 |
| --- | --- |
| 会话列表、搜索、改标题、删除 | 使用 `/api/chat/sessions` 及其子资源；各页 `sessions[].running` 与全局 `run_started` / `run_finished` 事件共同更新列表转圈状态，不预加载详情。旧版服务端缺少该字段时仅依赖实时事件和本端同步状态。收藏通过 `PATCH /api/chat/sessions/{id}/navigation` 更新 `pinned` |
| 默认模型 | `GET /api/chat/models` 读取，`PUT /api/chat/settings` 提交 `defaultModel` |
| 自定义技能 | `listSkills()` 返回空列表，`getSkill()` 返回空详情，未接入远端技能管理 |
| 定时任务 | `/api/chat/schedules` 支持增删改查和立即执行。无需绑定飞书；绑定后额外推送私聊 |
| 长期记忆 | `/api/chat/memories` 及 `/api/chat/memories/files/notes/{name}`；文件名按单个路径段编码。写入和删除提交 `expectedRevision`，发生冲突后重新读取 |
| 飞书 | 设置页显示绑定状态并支持解绑；桌面实例的配对码在桌面端确认 |

Markdown 渲染（GFM 表格、任务列表、Mermaid）在 `feature/agent/`。桌面端和 Android 的执行过程聚合差异见[系统架构](../../docs/architecture.md#5-两端时间线与执行过程渲染差异刻意为之)。

主对话和编码子会话的 Mermaid 图在回复完成、列表停止滚动后按会话串行渲染。`ChatMarkdownCache` 按源码、明暗主题、可用宽度、屏幕密度和字体缩放缓存预览及高度（每个会话 16 MiB LRU，不持有 WebView）。滚回时直接显示预览；点击图表打开可缩放、可滚动的矢量原图。流式输出期间或渲染失败时显示源码。

## 对话回滚

在历史用户提问旁选择「回滚并编辑」。向 `POST /api/chat/sessions/{id}/rollback` 提交已保存的用户消息 ID，V1 还提供操作标识、历史代际和队列版本。提交前不清空共享待发；成功后按新会话详情恢复原问题及附件，冲突需重读后重新确认。不能撤销已经产生的外部副作用。

[服务端回滚](../../crates/tukad-rs/src/api/history.rs)先检查会话归属和目标，再等待当前生成停止，删除选中用户消息及之后的历史。无效目标返回 400；停止超时（15 秒）或会话忙时返回 409，可稍后重试。回滚不会撤销已执行的工具操作。会话内通过 `memory_write`、`memory_delete` 或在管理界面手动完成的记忆变更也会保留。
