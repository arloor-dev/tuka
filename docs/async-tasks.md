# 对话内的后台工具任务（`asyncTasksV1`）

主 Agent 在调用工具时决定是否后台执行。同步任务不会因耗时自动转入后台，后台任务不会唤醒空闲会话。**拿到任务 ID 表示登记成功。任务可能还在排队，实际结果看终态。**

## 如何发起

普通交互会话的客户端在服务端声明 `features.asyncTasksV1` 后，在 `submissions`（[共享队列](session-run-controller.md)）或旧版 `run_sse` 请求中带 `asyncTasksV1: true`。未声明能力的调用方仍可使用同步工具，不能新建后台任务。工具声明不随模式或任务存量变化。Plan 模式不允许模型新建后台任务或取消；用户仍可用卡片停止已有任务。精简渠道和独立自动化 API 不启用此机制。

启用后台能力时，`coding_agent` 省略 `background` 即后台执行，显式传 `false` 才同步等待。后台任务可与主会话及其他任务并行执行。详见[编码子代理契约](../crates/tuka-agent/src/tasks.rs)。

`shell`、`browser_agent`、`computer_agent` 支持可选布尔参数 `background`：

| 取值 | 行为 |
| --- | --- |
| 省略或 `false`（默认） | 同步等待任务完成、失败、取消或执行超时，直接返回结果 |
| `true` | 登记后台任务并返回回执（`reason: "background_requested"`），客户端通过任务 ID 跟踪或取消 |

后台任务回执包含 `task_id`、`background: true`、`completed: false`、`status`、`elapsed_ms`、`reason` 和管理说明。两端也识别历史回执的 `notification: "automatic"`；daemon 仅在面向 UI 的事件投影中为旧客户端补此标记，不改写模型历史，不代表自动唤醒。
- **`shell`**：附带当前 `stdout_bytes` / `stderr_bytes`、已产生的尾部输出 `stdout_tail` / `stderr_tail`（每流最多约 1 KiB），以及成功创建的日志路径 `stdout_path` / `stderr_path`（位于 `<dataDir>/task-logs/<sessionID>/`，可用 `Read` 或 `shell` 读取）。
- **`browser_agent` / `computer_agent`**：附带当前 `step`、`action` 与 `screenshot_count`。

后台 Shell 登记时仍校验权限、命令与工作目录。`queued` 表示已登记，执行器开始处理后进入 `running`。同一工作区的前后台 Shell、文件写入与子任务不再相互排队。同一会话最多同时有 16 个活跃任务，同一运行累计可登记 32 个任务。`await_task` 一次最多等待 8 个 ID，不是任务并发上限。跨代理或通过 Shell 修改同一文件时，调用方应协调写入顺序。设备控制仍受各自的控制租约约束，已完成任务的输出按用户共享 [32 MiB 淘汰预算](../crates/tuka-agent/src/tasks/retention.rs)。

同步和后台执行期间，浏览器和电脑子 Agent 均持续写自身会话和运行日志，并通过[宿主的子任务事件](../crates/tukad-rs/src/run/events.rs)向原调用子代理卡片推送实时进度、截图、累计用量与压缩事件，并在终态时通过 `subagent_task_updated` 及会话回放投影（不改写模型历史）把最终结果原位回填到原子代理卡片。主回合接管实时引导时，子 Agent 不自行消费引导；后台任务不读取主会话的新引导。

## 等待、取消与两端卡片接口

模型侧仅提供两个后台管理工具（已移除 LLM 侧 `task_output`，避免无谓的运行中轮询与二次读取）：

| 模型工具 | 行为 |
| --- | --- |
| `await_task` | `task_ids` 为 1–8 个不同的同域 ID。`wait_for` 默认 `any`（等待任一任务到达终态或停止中），`all` 等全部终态。`timeout_seconds` 默认 **60**，允许 `0–300`。终态内联返回结果（Shell 每流最多 8 KiB；子 Agent 的 `result` 保留完整摘要、任务产出、异常状态和截图详情，不附执行流水或用量）；超时返回 `timed_out: true` 及最新进度，不杀任务。 |
| `cancel_task` | 指定一个 `task_id`，幂等。先进入 `cancelling`，清理完成后报告终态。 |

`await_task` 与自动注入的 Shell 终态结果按流判断是否完整，不依赖退出码：

- 完整的流直接返回 `stdout` 或 `stderr`（空输出为 `""`），不附路径。两流都完整时 `truncated: false`。
- 未能完整内联的流返回 `*_truncated: true`、可用的 `*_tail` 和对应的 `*_path`，整体 `truncated: true`。即使自动注入预算降至零，非空流也会标记截断并保留可用路径。`*_log_truncated` 单独表示磁盘日志本身不完整。
- 仍在运行时，`await_task` 每流最多返回 1 KiB 尾部，不重复附路径。新回合的活动提醒只带状态、耗时和字节数等元数据；压缩后恢复活动任务时补回可用路径。

两端后台任务列表、横幅与详情页仅展示 `shell` 类型的后台任务。编码、浏览器和桌面操控进度在对应的子代理卡片中更新。两端使用同一套 `tukad` HTTP 接口（前缀 `/api/chat/sessions/{sessionID}`），支持查看输出或单独停止任务。Android 不经过 Android BFF。

| 方法与相对路径 | 返回 |
| --- | --- |
| `GET /async-tasks?offset=0` | `tasks`、`nextOffset`、`hasMore`，每页最多 64 项，活动任务优先 |
| `GET /async-tasks?subagentIds=<uuid>,<uuid>` | 每批 1–32 个后台子代理 ID，按请求顺序返回 `updates`，字段与 `subagent_task_updated` 一致，运行中的任务也附带 `result` 快照 |
| `GET /async-tasks/{taskID}/output?stream=stdout&cursor=0&limit=4096` | `task` 与 Shell 输出片段；子 Agent 不带查询参数，读 `task` 和 `result` |
| `GET /async-tasks/{taskID}/output/raw?stream=stdout&stripAnsi=1` | 流式导出 Shell 的可用输出，非 Shell 任务返回 400 |
| `GET /shell-output?invocationId=…&callId=…&limit=65536` | 前台 Shell 内存输出，若匹配后台任务则兼容返回 `promoted: true` 和对应任务 |
| `POST /async-tasks/{taskID}/cancel` | 当前任务视图。202 表示仍在清理；200 表示已有终态，不保证终态是 `cancelled` |

身份从请求和会话解析，不接受客户端指定 Owner。单任务接口中，任务不存在或不属于本域返回 404，非法参数返回 400，详情已淘汰返回 410 `output_expired`。

批量查询仅返回当前用户、当前会话的后台子代理。记录已淘汰、任务不存在或不属于本会话时，该项统一返回 `completed: true` 和 `status: expired`，卡片显示“记录已过期”。

两端优先接收 SSE。连接恢复、应用回到前台以及前台每 15 秒，仅查询仍在运行的后台子代理，桌面端也检查侧边会话。按任务 ID 原位更新卡片，用 `revision` 排除旧状态，同版本优先保留最新步骤。补拉不重放主回合，不改写对话历史。

### Shell 输出分页

`stdout`（默认）和 `stderr` 各自保留最近最多 64 KiB 内存输出。后台任务还可读取每流最多 16 MiB 的磁盘日志。偏移均按所选流从命令启动起的原始字节数计算，不能用净化后的字符串长度推算游标。

- 不传游标时读末尾一页。`limit` 缺省或为 0 时取 4096，显式非零值范围为 4–262144，前台 `/shell-output` 上限为 65536。
- `cursor` 从指定位置向后读，`before` 从指定位置向前读，二者互斥。返回区间是 `[from, next)`，正常补页时 `next == before`。越界、没有更早可读数据或 `before` 切开 UTF-8 字符时返回 400。
- 首屏可请求 `?limit=262144&alignLine=1`，将返回的 `from` 作为下一次的 `before`，增量跟读则用 `cursor=上次的 next`。`alignLine=1` 或 `true` 仅在起点晚于 `availableFrom` 时向后扫描最多 `min(4096, limit/4)` 字节。遇到首个换行且仍有内容时从下一行开始，否则仅对齐 UTF-8 边界。
- `totalBytes` 为快照时的流总长度，`availableFrom` 为磁盘与内存中最早可读的位置。跨缺失区间时 `gap: true`，每页只返回一段连续数据。向前补读可能跳到缺口前，返回 `next < before`。当 `from == availableFrom` 时停止补页。
- `logTruncated` 表示日志打开前发生滚动、落盘达到上限或写入失败。`logsExpired` 表示日志已按 256 MiB 预算清理或文件无法打开，此时仅能读内存环。两个字段为假时省略。`text` 保留换行、回车、制表符与 ANSI 转义符（`\x1b`），其余控制字符替换为 `\uFFFD`。

### Shell 原始导出

`/output/raw` 按 64 KiB 分块发送快照中所有可读区间，按偏移顺序跳过缺口，重叠部分只发送一次。默认保留原始字节。`stripAnsi=1` 或 `true` 去除 CSI、OSC 序列，将 CRLF 规范为 LF，并保留同行回车覆盖后的内容。可选 `maxBytes` 为 1–33554432，从最早可读处限制处理的原始字节数，在去 ANSI 前计数。

响应为 `text/plain; charset=utf-8`，设置 `Cache-Control: no-store`。`X-Tuka-Total-Bytes` 和 `X-Tuka-From-Bytes` 分别标明原始流总长度和导出起点，`X-Tuka-Log-Truncated` 和 `X-Tuka-Logs-Expired` 显式返回 `true` 或 `false`。

后台 Shell 启动时 将内存中仍保留的字节按时间顺序写入日志，之后继续追加。日志打开前丢过前缀、写入失败或达到预算时，相应的 `stdout_log_truncated` / `stderr_log_truncated` 为 `true`，不应把该文件当作完整输出。只要仍有可用配额，后续输出仍会追加。

`async_task_updated` 和 `async_task_output_available` 由用户级 SSE 分发，提供状态和字节数，不推送原始日志。普通输出约每 350 ms 合并一次。事件可以丢失，重连或切回会话时以快照和输出游标校准。`run_finished` 不代表后台任务结束。

## 结果如何进入对话（无空闲自动唤醒）

1. [后台任务](../crates/tuka-agent/src/tasks.rs) 用 `Scope`（应用、用户、会话和 Agent）匹配所有者。通过运行、模型事件锚点和调用 ID 识别创建者。委派在独立子上下文执行，不继承父会话的通知消费权，也不把原始内部日志路径泄露给父模型；同步、`await_task` 和后台通知给模型的终态结果统一使用 `screenshot_details` 作为截图清单，按捕获顺序保留详情，缺少元数据时仅列 `path`。客户端任务详情仍保留 `screenshots`、步骤、命令和累计用量。子 Agent 可在汇报末行用 `selected_screenshots` 指定最多两张图，主模型首次接收结果时可临时查看。摘要、`selected_screenshots` 和 `screenshot_details[].path` 与同步任务统一使用 daemon 所在机器的真实绝对路径。主模型可将路径直接传给 `inspect_image.source`，图片只进入下一次模型请求。远端客户端仍通过 `workspace/file` 读取。旧会话中的 `/__tuka_async__/...` 仅在原任务记录有效时兼容读取，不再生成新链接。
2. 同步调用纯内存运行，**不写任务表、不建 Shell 日志文件**；仅 `background: true` 的后台任务才持久化到 `tuka_async_tasks`。已登记的后台任务按所有者、调用事件和调用 ID 去重；同步阶段不登记，模型新发起的同内容调用也不会被合并。已交还后台任务的终态**不是第二个 FunctionResponse**。
3. **彻底移除空闲态自动唤醒**：模型结束本轮回复后，后台任务完成只会更新两端 UI 卡片，**不会**在会话空闲时自动拉起新的 LLM 回合。何时 `await_task`、查日志或 `cancel_task` 完全由 LLM 和用户掌控。
4. **精准的轮间自动注入（`Background tool data`）**：由 [Tasks::delivery](../crates/tuka-agent/src/tasks/delivery.rs) 将 `tuka_async_delivery` 上下文追加到主请求尾部（不改写旧前缀、不产生用户气泡），仅在以下 3 种时机触发一次，同一用户回合内绝不对仍在运行的任务重复刷屏：
   - **终态到达**：后台任务进入终态且未被 `await_task` 取走时，在下一次主模型请求前自动注入终态结果；对应模型事件提交后才算送达。未确认的投递若被压缩掉，仍按正常终态通知补投。子 Agent 的公开结果正文与截图引用完整投递，不按字节截断，也不占用 Shell 预算。主模型请求仍受模型上下文窗口限制。
   - **上下文压缩后（每个任务每个压缩点至多 1 次）**：仅在启动回执已不在有效历史中时恢复活动任务及可用日志路径。对于当前用户回合内未过期、已确认的终态任务，若原投递事件（自动通知或 `await_task` 响应）已不可见，仅补 `task_id`、`tool`、`status` 和可选的 `exit_code`，不重放输出、子 Agent 正文或截图。可用 `await_task` 按 ID 再取结果。索引排在新通知和活动提醒之后，合并使用每批 8000 字节中 Shell 预览和日志路径用剩的预算；请求超限重试时缩减预算，未放下的条目留待后续请求。
   - **新用户回合首轮（1 次）**：用户发送新消息时，若上一回合留有仍在运行的后台任务，在首轮补注 1 次活动状态摘要。
5. [Runtime](../crates/tuka-runtime/src/agent/generation.rs) 把投递上下文与模型输出一起保存到 `Change::Model`。预览或生成压缩摘要不算确认。桌面兼容库由[存储层](../crates/tuka-store/src/desktop/tasks.rs)在写事务内同步 `tuka_async_tasks` 的通知元数据；`metadata-async-*` 是兼容事件格式，不是另一个普通用户输入。

[持久契约](../crates/tuka-store/src/task_contract.rs)统一定义任务工具和子会话的对应关系、启动回执、显式领取回执以及自动投递元数据。`DeliveryMetaV1` 沿用原字段，不给历史 JSON 加版本键。[旧任务视图](../crates/tuka-store/src/desktop/tasks/history.rs)负责解释兼容记录。

[TaskBook](../crates/tuka-agent/src/tasks/book.rs)按会话管理运行句柄、持久修订号和观察者。更换模型或配置时，只有相同 Scope 和同一记录存储才能复用任务表。[执行器](../crates/tuka-agent/src/tasks/executor.rs)保留启动时的权限与路由，[客户端投影](../crates/tuka-agent/src/tasks/projection.rs)负责卡片与结果展示。[任务工具](../crates/tuka-agent/src/tasks/tools.rs)用运行、模型事件和调用 ID 预留显式领取，工具结果提交后再确认。

[投递扫描](../crates/tuka-agent/src/tasks/delivery/timeline.rs)先取得可能的创建事件位置，在锁外检查已提交的结果批次和带上下文的模型事件，再在任务表锁内核对任务、领取和过期状态。位置由当前 Session 随日志推进，重开或回滚后重建，分叉不继承父会话的领取权。这里不保存结果正文、图片或模型请求。

重启时，[任务恢复](../crates/tuka-agent/src/tasks/state.rs)根据会话内已提交的回执核对领取状态，不能只凭内存中的任务状态判断是否已投递。

## 停止、历史操作和恢复

- 活动态为 `reserved`、`queued`、`running`、`cancelling`；终态为 `succeeded`、`failed`、`partial`、`timed_out`、`cancelled`、`interrupted`。`partial` 不是成功，`interrupted` 表示结果不确定。
- 卡片单停不抢会话锁、不答题、不影响兄弟任务。停止当前运行则同时停止该段新派生的任务，不全停早先任务。取消不能撤销写盘、已发出的远程请求，也不保证能终止自行脱离进程树的后代。
- 回滚会停止被裁掉来源的任务；删除会话会停止并清理关联记录及日志文件。分叉保留已发生的通知作为只读历史，仍对 UI 和其他 Agent 隐藏；不复制投递、确认状态、任务权限或后续通知。设备授权撤销会取消对应租约下的活动任务。
- 执行只在当前 `tukad` 进程内跨轮存活。重启后未结束任务标为 `interrupted` 并清理残留日志文件，不按 PID 接管，不自动重放旧命令。
- 每用户给已完成任务的详情分配 32 MiB 预算（Shell 保留字节、结果 JSON 和截图引用）。优先保留有模型未确认通知的任务，同级内优先保留最近完成的；超出预算或超过约 24 小时淘汰详情并清理对应日志文件，后台记录约 7 天后删除。
- Shell 落盘日志单流最多 16 MiB，活动和已完成任务共用每实例 256 MiB 文件内容预算。清理时超过 224 MiB 则从最旧的已确认任务开始淘汰已完成日志，为下一对双流留空间；不删除活动日志。仅日志被淘汰时，模型结果标记 `logs_expired: true`，内存尾部和任务详情仍可读。重启时按保留文件的实际长度恢复计数。

## 可重复的功能验收

从根目录运行以下用例。后台命令测试使用临时工作区，模型响应来自本地夹具。

```sh
python3 scripts/build-tukad.py test -- -p tuka-agent --lib --test tasks --test control_children
python3 scripts/build-tukad.py test -- -p tukad-rs --test http background_shell
python3 scripts/test-desktop.py regression --platform windows --suite async-client session-runs
```

`async-client` 由控制机启动隔离的 Rust 服务，通过随机本地端口和 SSH 反向转发连接测试机。桌面端提交消息，打开任务卡片，读取后台命令的标准输出，停止任务并核对终态。可以和共享队列的 `session-runs` 一起运行，两者使用不同的会话。日常离线回放不会启动该服务。

下表仅记录历史版本的夹具和验证范围。

| 夹具 | 验证边界 |
| --- | --- |
| `TestLongSyncStaysInline`、`TestAsyncExplicitBackgroundAndZeroDBForSync`、`TestAsyncNoConcurrencyQuotaLimit` | 同步不建后台记录或 Shell 日志、后台日志落盘、重启恢复日志计数、无 4/8/16 配额限制 |
| `TestAsyncLiveTailDuringRollover`、`TestAsyncPromotionAfterRolloverKeepsAppending`、`TestAsyncLogDiskBudget`、`TestAsyncLogWriteFailureReleasesReservation` | 并发读取、滚动后追加、日志独立淘汰和写入失败退还配额 |
| `TestBrowserSubagentReturnsPathsWithoutAutomaticImages`、`TestComputerSubagentReturnsPathsWithoutAutomaticImages`、`TestAsyncInlineSteerPreservesPartialResult`、`TestAsyncSubagentLiveEventsAndSessionProjection` | 同步与后台子代理事件持续推送（按用户隔离）、会话回放原位投影、引导归属与中断后部分结果保留 |
| `TestAsyncDeliveryCrashMatrix`、`TestAsyncCrashRecovery` | 回执/通知/确认落库前后与首 Token 处中断子进程后的重启对账与恢复 |
| `TestAsyncReceiptInTurnDeliveryAndFork` | 新回执、空闲不自动唤醒、新回合终态内联交付，以及 SQLite 与通用分叉的通知顺序和权限隔离 |
| `TestAsyncSlowWriterDiagnostics`、`TestAsyncLegacyPreparationIsNotDelivery` | 写连接竞争下的慢锁/慢保存日志与旧版预写字段兼容 |
| `TestAsyncSessionBoundaries`、`TestAsyncShellCrossTurnAndCompaction`、`TestAsyncCompactionRecovery` | 归档、回滚、删除、跨客户端单停、子 Agent 证据隔离、新回合活动提醒、压缩后按可见性恢复、未确认通知补投与已确认索引预算 |
| `TestAsyncClientsReconnectAndStop` | 独立 HTTP 连接断开 SSE 后重连，按字节游标补读并单停任务 |
| `TestAsyncOutputBudgetAndLogCleanup`、`TestAsyncSubagentWaitPayloadIncludesResultAndShots` | 未确认通知优先保留、淘汰时清理日志，以及 `await_task` 直接返回子 Agent 结果与截图引用 |
