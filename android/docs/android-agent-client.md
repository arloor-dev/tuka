# Android Agent 客户端

Android 先将附件上传到选中的 Tuka 目标，再用 SSE 发送消息并接收增量事件。断线不等于停止任务：客户端通过 `run_events` 续传，最终以持久化会话详情为准。

## 目标与接口路径

`AgentScreen` → `AgentViewModel` → `AgentRepository`（OkHttp）。[AppContainer](../app/src/main/java/com/anonymous/stocknative/nativeapp/di/AppContainer.kt) 配置内置目标，[TukaTargetStore](../app/src/main/java/com/anonymous/stocknative/nativeapp/core/agent/TukaTargetStore.kt) 管理目标选择。下文的路径均相对于当前 `TukaTarget.baseUrl`。

| 目标 | `baseUrl` | 请求如何到达 `tukad` |
| --- | --- | --- |
| 默认云端 | `${BuildConfig.API_BASE_URL}/api/agent/tuka` | App 携带移动账号登录凭据；[Android BFF](../../android-bff/README.md) 校验登录态并使用服务端配置转发。APK 不内置云端 `tukad` 密钥。 |
| 自定义 | 手动配置或 `tuka://connect` 导入的目标根地址 | App 使用该目标的凭据直连，不经移动 BFF。 |

例如发送消息时，默认目标访问 `${BuildConfig.API_BASE_URL}/api/agent/tuka/api/chat/run_sse`，经 [BFF 转发](../../android-bff/src/service/tuka_proxy_service.rs)到 `tukad` 的 `/api/chat/run_sse`。自定义目标直接访问 `${target.baseUrl}/api/chat/run_sse`。不带 `tuka` 的 `/api/agent/run_sse` 是旧 `tuke` 兼容接口。

实现入口：

- [AgentRepository.kt](../app/src/main/java/com/anonymous/stocknative/nativeapp/core/agent/AgentRepository.kt)
- [AgentViewModel.kt](../app/src/main/java/com/anonymous/stocknative/nativeapp/feature/agent/AgentViewModel.kt)
- [AgentStreamService.kt](../app/src/main/java/com/anonymous/stocknative/nativeapp/core/agent/AgentStreamService.kt)

## 发送一轮

1. 用 `GET /api/chat/capabilities` 探测目标能力，`GET /api/chat/models` 获取默认模型、模型目录和附件支持情况。
2. 有附件时先上传，发送时在界面插入 `local=true` 的用户消息。
3. `POST /api/chat/run_sse` 发送 `message`，可附 `sessionId`、`model`、`mode`、`projectId`、`images`、`files`。新会话省略 `sessionId`，仅新建时传选中的 `projectId`；已有会话沿用绑定的模型提供商。计划模式传 `mode: "plan"`，详见[会话工作产物](../../docs/work-artifacts.md)。
4. 收到 `session` 帧后，用返回的 `sessionId` 关联本轮事件与会话。生成中再次发送的消息进入 `queuedMessages`，可以编辑或删除；当前轮或恢复流程结束后再续发。

[服务端](../../daemon/internal/api/server.go) 对去除首尾空白的消息按 UTF-8 字节数校验，上限 **64 KiB**，不是固定字符数。文本为空时必须有附件。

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

`tukad` 将运行上下文与 HTTP 请求分离，SSE 断开后**不自动取消**运行。Android 的恢复流程：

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

结束、失败、取消时停止服务。系统拒绝后台启动前台服务时静默失败，本地 Flow 仍继续，只是更容易被 doze 掉，之后靠 `run_events` 补。

相关权限在 `AndroidManifest.xml`：`FOREGROUND_SERVICE`、`FOREGROUND_SERVICE_DATA_SYNC`、`WAKE_LOCK`、`POST_NOTIFICATIONS`。

## 取消

用户点停止：取消本地 SSE，并 `POST /api/chat/sessions/{id}/cancel`。短暂等待后 `GET` 会话，用持久历史替换，去掉 partial。取消失败也要停本地展示，避免卡在「生成中」。

## 附件

1. 选取图片或文件后调用 `uploadMedia`。支持以下来源：
   - 应用内相册（`AgentGalleryPicker.kt`）：读 MediaStore，只列 jpeg/png/webp/gif；点缩略图进入大图预览（左右滑、双指/双击缩放），预览页可直接勾选，按勾选顺序上传。需要 `READ_MEDIA_IMAGES`（Android 14+ 可只授权部分照片，横幅里点「管理」重新选择；≤ Android 12 用 `READ_EXTERNAL_STORAGE`）；拒绝授权时回退到系统 Photo Picker。
   - 输入框粘贴 / 输入法插图 / 拖放：输入框用 `TextFieldState` + `Modifier.contentReceiver`，剪贴板里的图片 URI 走附件上传，文字照常插入。
   - 相机、系统文件选择器。
2. 图片支持 JPEG、PNG、WebP、GIF；文档类型按 `agentDocumentMimeType` 判断。客户端每轮最多 **4 个附件**（图片与文件合计），单个不超过 **10 MiB**，合计不超过 **20 MiB**，计入上传中的预留字节。
3. `POST /api/chat/media` 使用 multipart 字段 `file`，从响应的 `media` 对象读取 `id`、`name`、`mimeType`、`size`、`uri`、`url`。目标 `tukad` 的[本地媒体存储](../../daemon/internal/localmedia/store.go)按 SHA-256 寻址，持久化引用为 `tuka-media://<sha256>`，展示路径为 `/api/chat/media/<sha256>`。
4. `run_sse` 的 `images` / `files` 各项传 `{name, mimeType, url}`，`url` 优先填上传结果中的 `uri`，为空才使用 `url`。不要重复发送文件字节，也不需要旧 `media-gateway` 的 HTTPS 地址。

## 设置与会话管理

| 功能 | 当前 Android 行为 |
| --- | --- |
| 会话列表、搜索、改标题、删除 | 使用 `/api/chat/sessions` 及其子资源；收藏通过 `PATCH /api/chat/sessions/{id}/navigation` 更新 `pinned` |
| 默认模型 | `GET /api/chat/models` 读取，`PUT /api/chat/settings` 提交 `defaultModel` |
| 自定义技能 | `listSkills()` 返回空列表，`getSkill()` 返回空详情，未接入远端技能管理 |
| 定时任务 | `/api/chat/schedules` 支持增删改查和立即执行。无需绑定飞书；绑定后额外推送私聊 |
| 长期记忆 | `/api/chat/memories` 及 `/api/chat/memories/files/notes/{name}`；文件名按单个路径段编码。写入和删除提交 `expectedRevision`，发生冲突后重新读取 |
| 飞书 | 设置页显示绑定状态并支持解绑；桌面实例的配对码在桌面端确认 |

Markdown 渲染（GFM 表格、任务列表、Mermaid）在 `feature/agent/`。三端的执行过程聚合差异见[系统架构](../../docs/architecture.md#5-三端时间线与执行过程渲染差异刻意为之)。

## 对话回滚

在历史用户提问旁选择「回滚并编辑」。客户端停止该会话的本地流和同步任务、清空待发送队列，向 `POST /api/chat/sessions/{id}/rollback` 提交 `{ "eventId": "已保存的用户消息 ID" }`。成功后应用返回的会话详情，把原问题及附件恢复到输入框供编辑。

[服务端回滚](../../daemon/internal/api/rollback.go)先检查会话归属和目标，再等待当前生成停止，删除选中用户消息及之后的历史。无效目标返回 400；停止超时（15 秒）或会话忙时返回 409，可稍后重试。回滚不会撤销已执行的工具操作。会话内通过 `memory_write`、`memory_delete` 或在管理界面手动完成的记忆变更也会保留。
