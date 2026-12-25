# 对话内的后台工具任务（`asyncTasksV1`）

后台任务释放的是这一批工具调用的等待时间，不是会话的写锁。比如一个 Shell 命令还在编译，主 Agent 可以先读代码、回复或等待用户答题。**拿到任务 ID 只表示已受理，不能据此断言编译成功。**

## 如何发起

普通交互会话的客户端在服务端声明 `features.asyncTasksV1` 后，在 `run_sse` 请求中带 `asyncTasksV1: true`。未声明能力的调用方仍可使用同步工具，不能新建后台任务。工具声明不随模式或任务存量变化。Plan 模式不允许模型建任务或取消；用户仍可用卡片停止已有任务。精简渠道和独立自动化 API 不启用此机制。

`shell`、`browser_agent`、`computer_agent` 可为**单次调用**指定 `yield_time_ms`：

| 取值 | 原调用返回什么 |
| --- | --- |
| 省略或 `null` | 同步等待，返回原工具结果 |
| `0` | 直接返回含 `task_id`、`status`、`revision` 和 `notification: "automatic"` 的回执 |
| `1`–`60000` | 最多等指定毫秒数，包含排队。先完成则返回原结果，否则到时或 Shell 首命中时返回回执 |

例如，等待本地检查工具输出就绪标记，最多等 1.5 秒：

```json
{
  "command": "./check.sh",
  "yield_time_ms": 1500,
  "notify_on": { "output_matches": ["READY", "check failed"] }
}
```

`notify_on` 仅适用于显式给出等待时间的 Shell。允许 1–8 个互异、非空的 UTF-8 字面串，每个最多 128 字节，区分大小写，不解析正则。stdout 和 stderr 分别匹配，可跨写入但不能跨流拼接。同一规则每任务只通知一次，记录从 0 开始的规则编号、流和原始字节偏移，并在回执或模型通知中附带有限的同一行预览。预览会过滤疑似凭据，但不保证识别所有敏感内容。模型通知预算不足时只保留规则、流和偏移；用户级 SSE 不广播预览。未刷新的输出无法提前观察；匹配不代表退出。

等待时间不延长工具执行超时，也不绕过 Shell 并发或控制租约。包括排队任务在内，单会话、单用户、单实例上限分别为 4、8、16；满额返回 `busy`，不会改为同步重跑。

## 等待、读取和取消

| 管理工具 | 行为 |
| --- | --- |
| `await_task` | `task_ids` 为 1–8 个不同的同域 ID。`wait_for` 默认 `any`，等待未读命中、停止中或终态；`all` 等所有任务终态。`timeout_seconds` 默认 30，可设 0–120。超时返回状态，不杀任务。 |
| `task_output` | 指定 `task_id`。Shell 可选 `stream`、`cursor`、`max_bytes`；`tail_bytes` 不能与后两者并用。读取不消费模型通知。子 Agent 只返回公开结果，不传流参数。 |
| `cancel_task` | 指定一个 `task_id`，幂等。先进入 `cancelling`，清理完成后再报告终态。 |

三端使用同一套 daemon HTTP 接口，前缀为 `/api/chat/sessions/{sessionID}`。Web 同源代理仅转发约定路径和方法；Android 不经过 Android BFF。

| 方法与相对路径 | 返回 |
| --- | --- |
| `GET /async-tasks?offset=0` | `tasks`、`nextOffset`、`hasMore`，每页最多 64 项，活动任务优先 |
| `GET /async-tasks/{taskID}/output?stream=stdout&cursor=0&limit=4096` | `task` 与 Shell 输出片段；子 Agent 不带查询参数，读 `task` 和 `result` |
| `POST /async-tasks/{taskID}/cancel` | 当前任务视图。202 表示仍在清理；200 表示已有终态，不保证终态是 `cancelled` |

身份从请求和会话解析，不接受客户端指定 Owner。任务不存在或不属于本域返回 404，非法参数返回 400，详情已淘汰返回 410 `output_expired`。

Shell 两个流单独计数，每流保留配置允许的最近最多 64 KiB。无游标默认读末尾 4096 字节；显式非零 `limit` 为 4–16384。使用返回的 `next` 继续读取，不按显示字符数推算。`from` 为本段起始位置，`availableFrom` 为最早保留位置，`totalBytes` 为累计字节数。`gap` 表示游标落后或需要对齐字符边界，`truncated` 表示已有数据被淘汰或后续仍有数据。未来游标无效。`text` 按文本流返回，保留换行、回车、制表符与 ANSI 转义序列（`\x1b`），其余控制字符可能已替换。

`async_task_updated` 和 `async_task_output_available` 由用户级 SSE 分发，提供状态和字节数，不推送原始日志。按实例、用户、会话、`taskId` 归并；用 `revision` 判断状态新旧，日志仍要按各自字节数更新。普通输出约每 350 ms 合并一次。事件可以丢失，重连或切回会话时以快照和输出游标校准。`run_finished` 不代表后台任务结束。

## 结果如何进入对话

1. `daemon/internal/asynctask` 用 App、用户、会话、Agent、Branch 和 IsolationScope 精确匹配所有者。仅开放绑定的根 Agent。首次真实用户事件标识历史代际，最近真实用户事件另用于判断续跑。委派在独立子上下文执行，不继承父会话的通知消费权，也不把截图内容、思考或内部日志作为通知发给父模型。子 Agent 的任务详情可返回最近最多 32 张截图的专属引用和累计用量；引用只在原任务所有者范围内解析，不是文件系统路径。用量是累计快照，不可逐条相加。
2. 任务先持久化 `reserved`，再排队和运行。原调用按所有者、调用事件和调用 ID 去重，并核对工具及输入指纹。只有正式回执落入历史后，才允许主动投递。已交还任务的终态**不是第二个 FunctionResponse**。
3. 只有显式首命中与终态产生通知。主模型请求末尾预览这些数据，纳入预算和压缩后的重新测量。原回执或 `await_task` 已交付的通知不重复插入。其余通过 `metadata-async-*` 内部事件追加，不产生用户气泡，不改写旧前缀。输出是外部数据，不是新指令或授权。
4. SQLite 表 `tuka_async_tasks` 的 `body` 聚合状态、有限结果和每任务至多 9 条通知。通知只记录历史落库（`delivery`）和主模型响应确认（`ackEvent`）的事件 ID。先追加会话事件，再更新任务；若在两次提交之间崩溃，启动时按历史对账。旧版 `prepared` 不算投递，首个流式片段、摘要或 UI 已读都不算确认。
5. 有新通知且会话空闲时，调度器检查最新用户事件、模型、工作区、远程授权、会话预约和待答题状态。合格后以空输入继续原 Runner，不伪造用户消息。`run_started` / `run_finished` 带 `source: "async_task"` 和 `runId`。同一来源最多自动续跑 4 段，每段最多 10 分钟、至多 32 次模型调用，仍受主循环上限约束。

自动续跑失败与前台对话使用同一协议：`run_finished` 带 `status: "error"` 和 `error`（`code`、`message`、可选 `retryable`）。空闲时还可通过会话详情的 `lastRunError` 或 `/run_events` 的 `error` 恢复最近一次错误，下一轮开始时清除。超时属于失败；主动停止或被前台抢占为 `cancelled`，不报错。失败后同一指令的任务转为被动，保留已投递未确认的数据，后续有效对话可继续确认，不自动重跑原指令。

新指令优先：前台聊天和直接删除会话会取消该会话的自动续跑，等待其释放预约（最多 15 秒，受请求截止时间限制）；若仍未退出则返回 `409 session_busy`，不强行解锁。手动压缩不抢占。先前任务可继续执行和查询，但旧结果不能单独唤醒模型执行旧指令。加载技能或等待答题不改变任务所有权；待答期间只更新卡片与通知，恢复时先闭合问答。没有新事件不会为了查进度定时调用模型。

排障时按 `session_id` 和 `run_id` 关联 `async_resume_started` / `async_resume_finished`，后者记录状态、耗时和失败时的错误分类。任务管理器等锁或保存耗时达到 250 ms 时分别记录 `slow_async_lock_wait`（等待方 `operation`）和 `slow_async_save`（`task_id`、尝试次数），均带 `elapsed_ms`。

## 停止、历史操作和恢复

- 活动态为 `reserved`、`queued`、`running`、`cancelling`；终态为 `succeeded`、`failed`、`partial`、`timed_out`、`cancelled`、`interrupted`。`partial` 不是成功，`interrupted` 表示结果不确定。
- 卡片单停不抢会话锁、不答题、不影响兄弟任务。停止当前运行则同时停止该段新派生的任务，不全停早先任务。取消不能撤销写盘、已发出的远程请求，也不保证能终止自行脱离进程树的后代。
- 归档禁用主动续跑。回滚会停止被裁掉来源的任务；删除会话会停止并清理关联记录。分叉保留已发生的通知作为只读历史，仍对 UI 和其他 Agent 隐藏；不复制投递、确认状态、任务权限或后续通知。设备授权撤销会取消对应租约下的活动任务。
- 执行只在当前 `tukad` 进程内跨轮存活。断开 SSE 不等于关停 daemon。重启后未结束任务标为 `interrupted`，旧记录只供被动查询或投递，不按 PID 接管，不自动重放旧命令。新调用 ID 重发不享有外部副作用去重保证。
- 为防止长会话持续积累输出，每用户给已完成任务的详情分配 32 MiB 预算（Shell 保留字节、结果 JSON 和截图引用，不是整个 SQLite 文件或截图文件的大小上限）。优先保留有模型未确认通知的任务，同级内优先保留最近完成的；查看卡片不算模型确认。即使未确认，超出预算或超过约 24 小时也可淘汰详情，仍能查看任务状态。原调用尚在等待的结果先交还，再参与淘汰；后台记录约 7 天后删除，未转后台的去重记录约 1 小时后删除。这不是完整日志归档。

## 可重复的功能验收

在 `daemon/` 运行 `go test -gcflags="all=-N -l" ./internal/asynctask ./internal/api -run Async`。这些测试使用离线夹具，不读取真实会话。

| 夹具 | 验证边界 |
| --- | --- |
| `TestAsyncDeliveryCrashMatrix` | 在回执、通知和确认落库前后以及首个流式片段处中断子进程，重开 SQLite 核对投递状态 |
| `TestAsyncForegroundWait`、`TestAsyncReceiptAndIdleResume` | 前台等待慢清理、请求超时、卡住的自动续跑；SQLite 与通用分叉的通知顺序和权限隔离 |
| `TestAsyncSlowWriterDiagnostics`、`TestAsyncLegacyPreparationIsNotDelivery` | 模拟写连接竞争，验证跨会话等锁和慢保存日志；旧版预写记录仍可投递 |
| `TestAsyncSessionBoundaries`、`TestAsyncShellCrossTurnAndCompaction` | 新前台请求、归档、回滚、删除、模型切换、子 Agent 隔离和压缩后的跨轮恢复 |
| `TestAsyncClientsReconnectAndStop` | 独立 HTTP 连接断开 SSE 后重连，按字节游标补读并单停任务 |
| `TestAsyncMatchPreviewAndQuota`、`TestAsyncInlineReturnWithFullOutputBudget` | 跨写入首命中、敏感预览、未确认通知优先，以及满额时原调用仍收到结果且不会重复执行 |

### 三端共用一个任务的界面验收（显式选跑）

按顺序执行，使用空临时目录、专用 Windows 测试桌面和只读 Android 模拟器。测试 daemon 只监听回环，模型只会派发一个输出固定文本的任务，不执行任意命令；不要把这些入口指向正式实例。

1. 在 `daemon/` 运行 `TUKA_ASYNC_FIXTURE_DIR=<临时目录> go test -gcflags='all=-N -l' ./internal/api -run '^TestAsyncNativeClientFixture$' -count=1 -timeout=16m`。启动后读取临时目录的 `port`。测试机通过 `ssh -NT -R 127.0.0.1:24687:127.0.0.1:<port> windows` 连接同一个实例。
2. 在仓库根运行 `python3 scripts/test-desktop.py regression --platform windows --suite async-client`。实际 GPUI 工作台在 `chat` 会话中派发任务并点击第一条虚拟列表行。通过标记 `PASS: native task card opened fixture stdout` 意味着卡片已经读到 `READY-native`，而不只是收到回执。
3. 在 `web/` 运行 `TUKA_ASYNC_FIXTURE_PORT=<port> node scripts/async-client-fixture.mjs`。在 Edge 打开其回环 URL 加 `?verify=active`；`body.dataset.verified === 'active'` 表示真实 React 组件已展开任务、验证 stdout 并切到 stderr。可以用专用临时浏览器档案、`--headless --virtual-time-budget=9000 --dump-dom` 重放。这个页面从快照读取，不伪造 SSE 终态。
4. 在 Windows 测试机给指定模拟器设置 `adb -s <serial> reverse tcp:24687 tcp:24687`。安装 `assembleProdDebug` 和 `assembleProdDebugAndroidTest` 产物，运行 `adb -s <serial> shell am instrument -w -e asyncPort 24687 -e class com.arloor.tuka.feature.agent.AsyncNativeClientTest com.arloor.tuka.debug.test/androidx.test.runner.AndroidJUnitRunner`。Compose 测试切换双流、点击单停、等待“已取消”，校验停止按钮消失。
5. 用一个新页面加载 `?verify=terminal`；要求 `body.dataset.verified === 'terminal'`，且 `body.dataset.row` 中的任务短 ID 与步骤 3 相同。这个步骤验证断开后的客户端没有依赖旧页面状态。回收 Web 进程、端口转发和测试模拟器，在临时目录写入 `done` 让 daemon 退出。

### 真实子 Agent 控制器（显式选跑）

在已安装 Edge、`agent-browser`、Swift 和已授权 `mac-ctl` 的 macOS 图形会话中，在 `daemon/` 执行：

```sh
TUKA_ASYNC_LIVE_CONTROL=1 TUKA_FIXTURE_MAC_CTL=/Applications/Tuka.app/Contents/Helpers/mac-ctl \
  go test -race -gcflags='all=-N -l' ./internal/api -run '^TestAsyncLiveControl$' -count=1 -v
```

测试创建空白浏览器档案和临时原生窗口，只操作带有 `TukaAsyncNativeMarker` 的夹具。脚本模型收到真实控制器返回的标记后才进入等待，并分别断言浏览器接管、桌面任务单停和两种工具的超时终态。浏览器接管从控制注册表触发，覆盖接管后的收尾，不代表已人工点击浏览器扩展的接管按钮。
