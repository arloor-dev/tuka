# Android Agent 客户端

聊天是 App 里最重的一块：先上传附件，再 SSE 收流；客户端一断，服务端 run 仍继续，再用 `run_events` 续上，最后用持久 Session 对账。

HTTP 契约见 [stock-mobile-api/README.md](../../stock-mobile-api/README.md)。Event 的通用语义见 tuke [references/frontend-interaction-model.md](../../tuke/references/frontend-interaction-model.md)。这里只写 Android 落地。

## 边界

```text
AgentScreen
  -> AgentViewModel
       -> AgentRepository  (OkHttp)
            -> stock-mobile-api /api/agent/*
                 |- run_sse / sessions / run_events  -> tuke /api/chat/*
                 |- media                             -> media-gateway
```

- 域名：`BuildConfig.AGENT_BASE_URL`，默认等于 `API_BASE_URL`。
- 鉴权：`AuthInterceptor` 给所有请求加 `Authorization: Bearer`。
- SSE 单独一个 `readTimeout = 0` 的 OkHttp client。

实现入口：

- [AgentRepository.kt](../app/src/main/java/com/anonymous/stocknative/nativeapp/core/agent/AgentRepository.kt)
- [AgentViewModel.kt](../app/src/main/java/com/anonymous/stocknative/nativeapp/feature/agent/AgentViewModel.kt)
- [AgentStreamService.kt](../app/src/main/java/com/anonymous/stocknative/nativeapp/core/agent/AgentStreamService.kt)

## 发送一轮

1. 图片/文件先 `POST /api/agent/media`（multipart 字段 `file`），拿到稳定 `url`。
2. 界面立刻插入一条 `local=true` 的用户消息。
3. `POST /api/agent/run_sse`，body 形如 `{"message","sessionId?","model?","images","files"}`。
4. 新会话不带 `sessionId`。`model` 只在这时生效；已有会话沿用会话创建时的模型。
5. 首帧 `session` 带来 `sessionId` / `title` / `isNew` / `model`，ViewModel 把草稿会话换成这个 id。

限制与后端一致：消息 32000 字；每轮最多 4 个附件（图+文件合计）；图 jpeg/png/webp/gif；单文件 10 MiB。模型是否支持图/文件以 `/api/agent/settings` 返回的 catalog 为准，请求失败前客户端只兜底 DeepSeek。

正在生成时再发送，会进入 `queuedMessages`；当前轮 `done` 或恢复结束后再发下一条。排队中的消息可编辑、删除。

## SSE 帧

`readAgentSse` 与 Web `decodeSseBlock` 对齐：

| `event:` | 含义 |
| --- | --- |
| `session` | 绑定会话 |
| `event` 或无名 `message` | 一条 `AgentEvent` |
| `error` | 模型/限流等失败，随后流结束 |
| `done` | 本轮结束 |
| 注释行 `:` | 忽略 |
| `data: [DONE]` | 当作 `done` |

无名 message 若 JSON 里带 `type` / `event` 字段，按内嵌类型分发。

## 展示合并

`mergeIncomingEvent` 对照 Web `mergeIncomingEvent`：

- Session 是权威历史：只含非 partial 的 canonical event，可随时 replay。
- 同 `id`：非 partial 覆盖 partial。
- 同 `responseId`：partial 做 part 增量合并；最终快照替换预览。
- `reset=true`：丢掉该 response 的 partial 预览。
- 服务端回显的用户消息替换本地乐观消息（按文本+图片签名匹配）。

用户气泡看 `Event.author == user`，不要看 `Content.role`。thinking / tool_call / hosted_tool_status 与正文分开渲染。

## 断线恢复

tuke 在 SSE 断开后**不取消** run。Android 的策略：

1. 流已经建立（收到过任意帧）、不是 `error`、不是用户取消、还没有 `done` → 进入恢复，不弹「网络中断」。
2. 丢掉当前 partial 预览，`backgroundSyncing = true`。
3. 每 1.5s 拉 `GET /api/agent/sessions/:id/run_events?cursor=`。`cursor` 只对**这一次 run** 有意义。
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

用户点停止：取消本地 SSE，并 `POST /api/agent/sessions/:id/cancel`（幂等）。短暂等待后 `GET` 会话，用持久历史替换，去掉 partial。取消失败也要停本地展示，避免卡在「生成中」。

## 附件

1. 本地选图/文件 → `uploadMedia`。来源有四种：
   - 应用内相册（`AgentGalleryPicker.kt`）：读 MediaStore，只列 jpeg/png/webp/gif；点缩略图进入大图预览（左右滑、双指/双击缩放），预览页可直接勾选，按勾选顺序上传。需要 `READ_MEDIA_IMAGES`（Android 14+ 可只授权部分照片，横幅里点「管理」重新选择；≤ Android 12 用 `READ_EXTERNAL_STORAGE`）；拒绝授权时回退到系统 Photo Picker。
   - 输入框粘贴 / 输入法插图 / 拖放：输入框用 `TextFieldState` + `Modifier.contentReceiver`，剪贴板里的图片 URI 走附件上传，文字照常插入。
   - 相机、系统文件选择器。
2. 用返回的 HTTPS 稳定 URL 填 `images` / `files`，不要把 bytes 再塞进 SSE。
3. 后端会再校验 URL 形态（`/v1/media/<43 位 token>`，无 query）。
4. Coil 以稳定 URL 做缓存键。

媒体实际上传到 media-gateway；Android 看不到 COS。Grok/OpenAI 拉图由 tuke 改写海外前缀，与客户端无关。

## 其它产品边界

| 能力 | App |
| --- | --- |
| 会话列表 / 搜索 / 收藏 / 改标题 / 删除 | 有 |
| 默认模型 | 有，`/api/agent/settings` |
| 自定义技能 | 只读列表和详情 |
| 定时任务 | 可 CRUD；启用需已绑飞书 |
| 长期记忆 | 可 CRUD，与 Web 一致（`feature/memories/`）；修改/删除带 `expectedRevision`，409 后刷新列表。笔记名按单个路径段编码（`addPathSegment`，不能用 `URLEncoder`） |
| 飞书 | 只展示绑定状态和解绑；确认绑定只在 Web |

Markdown 渲染（GFM 表格、任务列表、Mermaid）在 `feature/agent/`，流式时按增量块解析，不要每来一个 token 重渲整段回答。原则写在 tuke `AGENTS.md` 的 Markdown 一节。


## 对话回滚

Web 和 Android 在历史用户提问旁提供「回滚并编辑」。生成中也可操作：确认后先取消并等待当前生成退出，再删除选中轮（含提问、回答、工具事件）及其后续历史，并清空客户端待发送队列，将原问题和图片/文件恢复到输入框；重新发送前可以编辑。会话 ID、标题、收藏和锁定模型保留。公开分享继续使用同一链接，内容随会话更新。

接口：`POST /api/agent/sessions/{id}/rollback`（Tuke 上游为 `/api/chat/sessions/{id}/rollback`），JSON `{ "eventId": "已保存的用户消息 ID" }`，成功返回与会话详情相同的 `{session, events, running, share}`。无效目标返回 400，无权限或不存在返回 404，停止生成超过 15 秒或会话被其他操作占用时返回 409，保留历史，可稍后重试。

回滚以数据库事务更新事件和会话状态，后续压缩摘要、工具上下文不再回放；未完成的记忆提炼任务被取消。已经执行的工具操作和已保存的长期记忆不会撤销。
