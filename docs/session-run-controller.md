# 会话运行控制器：共享待发、停止与恢复

**普通输入属于下一轮。** 实时引导、回答当前问题、模型内部续答是三种不同操作，都不由普通待发自动触发。关闭窗口、切换目标、丢失 SSE 终帧都不代表停止。

## 一次普通提交

以手机提交、桌面接着查看为例。两端连接[同一实例](architecture.md#实例连接)，并有权访问同一会话。下图为 `sessionRunsV1` 正常路径，省略能力探测和附件上传。

```mermaid
sequenceDiagram
    participant A as Android
    participant D as tukad API
    participant Q as 会话控制器
    participant R as 执行器
    participant B as 桌面端
    A->>D: POST /submissions（operationId）
    D->>Q: 去重并持久化待发
    Q-->>D: 会话与 itemId
    D-->>A: 202 已受理
    Note over D,Q: 队列未暂停且会话空闲时派发
    D->>Q: 领取队首，分配 runId
    D->>R: 校验权限与附件，执行本轮
    Note over Q,R: 用户事件与输入记录在同一事务提交
    B->>D: GET run-state
    D-->>B: 当前运行与待发快照
    B->>D: GET run_events（runId、bootId、cursor）
    D-->>B: 只读增量，不启动新任务
    R-->>D: 运行结束，释放资源
    D->>Q: 结算本次尝试，检查下一项
```

**受理、写入历史、执行完成是三个时间点。** 收到 `202` 后即可断开；没收到回执时用原 `operationId` 查询。`input_committed` 表示用户输入已写入历史，不表示工具已成功。错过终帧时重新读取运行快照和历史，不重新提交消息。

客户端消息从队列进入执行时，运行快照的 `active.itemId` 对应提交回执中的 `itemId`。输入写入历史后，`active.committedEventId` 给出正式消息 ID。两者都匹配时可以在 SSE 确认前更新临时气泡。旧版本缺少这些可选字段时，继续用事件流或历史确认。

代码入口：[客户端协议](../crates/tukad-rs/src/api/control.rs) · [宿主与渠道](../crates/tukad-rs/src/worker.rs) · [派发、答题与结算](../crates/tukad-rs/src/run/coordinator.rs) · [运行事件](../crates/tukad-rs/src/run/events.rs) · [输入与事件同事务登记](../crates/tuka-store/src/lib.rs) · [人工核对接口](../crates/tukad-rs/src/api/recovery.rs)。

## 启用与回退

- 从 0.1.50 起，`tukad` 默认启用共享队列。启动前设置 `TUKA_SESSION_RUNS_V1=0` 可关闭；取消设置或设为 `1` 后重启可重新启用。以当前目标 `GET /api/chat/capabilities` 的 `features.sessionRunsV1` 为准；`sideChatsV1` 独立描述侧聊支持。Android 同时具备两项能力才显示新建侧聊入口。仅有客户端升级不会更改旧 daemon 行为。
- 使用同一个二进制关闭开关仍会迁移、核对并保留已有记录。停止普通派发，允许查询、定向取消、移除和核对。旧 `POST /run_sse` 是立即执行接口，不会帮旧端排队；忙或有共享待发返回 `409 session_busy`。不能无版本清掉共享消息。旧端没有跨请求幂等或提交前定向取消的保证。
- 回退前停止入站，在启用 V1 的版本核对问题、未建会话、所有待发和未确认外发，显式完成或丢弃。确认没有活动执行者后停止 daemon，备份完整数据目录（含 SQLite WAL 与媒体）。不可将尚有待处理项的库直接交给不认识这些表的旧二进制，也不要手工删除表、清 writer 锁或改写会话历史。
- V1 不调用本地自动出队。旧版内存待发需逐条点击导入；导入是普通提交，空闲时可能立即执行。旧端曾发送但无法确认的内容应先核对历史。已被 daemon 接收的项不复制到托盘快照，也不能退回旧端重发。

## 所有权和存储

[产品存储](../crates/tuka-store/src/desktop.rs)在恢复前取得 `database.lock` 与 `tuka.db.runner.lock`，防止其他写入者或历史调度器接管同一目录。进程内按会话分配 `Slot`，主聊与各侧聊分别调度。

[RunCoordinator](../crates/tukad-rs/src/run/coordinator.rs) 为每个所有者维护独立的队列、[Slot 表](../crates/tukad-rs/src/run/slot.rs)和通知流。不同所有者可以使用相同会话 ID。整个进程共享 16 个执行名额、后台工作跟踪、关闭信号和启动 ID。模型和工具 I/O 期间不持有 SQL 写事务。

[Host::kick](../crates/tukad-rs/src/worker.rs) 通过协调器的 `reserve_waiter` 检查可派发性并去重。同一会话的 `drain` 持有执行权。普通输入取得名额后才调用 [Queue::claim](../crates/tuka-store/src/queue.rs)，等待名额时仍可暂停、移除。已经预约的旧接口运行、答题续跑和手动压缩先开流、登记取消，再等待名额。[Turn 接纳](../crates/tukad-rs/src/run/turn.rs)仅从已受理的输入和持久来源恢复授权。

`finish_run` 先在独立事务中结算，随后 `Tape.finish` 写入终帧，更新会话状态和问题通知，发布 `run_finished` 后才派发下一轮。控制请求只等待收尾通知，运行中可立即得到忙状态。客户端断线不会触发取消或阻止出队。

下表是桌面兼容库的[运行记录](../crates/tuka-store/src/desktop/run.sql)，与 Runtime 的事件修订号、进程内的 SSE 游标分开理解。

| SQLite 表 | 持久事实 |
| --- | --- |
| `tuka_run_sessions` | 会话 `revision`、`epoch`、gate、暂停原因、活动 run、位置与调度顺序 |
| `tuka_run_operations` | 本人、来源命名空间内的操作 ID、请求摘要、结果引用、取消墓碑 |
| `tuka_run_items` | 稳定 item、顺序、版本、受限来源、暂存输入与真实事件 ID |
| `tuka_run_attempts` | 每次尝试的 run、boot、阶段、结果、输入证据；同一会话至多一个非终态尝试 |
| `tuka_run_deliveries` | 原目标每段发送前与回执状态；不等价于模型结果 |

`operationId` 标识一次命令，`itemId` 标识一条排队内容，`runId` 标识一次尝试。编辑不换位置；重试被拒的输入会产生新尝试。同轮引导、问答接续和内核续答不换业务 run。已接受的 HITL 答案由原问题恢复 worker 领取 `resume`，不会变成新用户轮次。手动压缩为 `manual_compaction`，不可引导；自动前台压缩属于原轮，idle 提交给前台让路。

[Store::commit_entry](../crates/tuka-store/src/lib.rs) 在写入 `journal` 的同一事务内调用 `queue::committed`，以当前运行和正式事件 ID 绑定输入证据。流式预览不算提交。桌面兼容格式另有 [tuka_run_input_v1 触发器](../crates/tuka-store/src/desktop/evidence.sql)，分叉时剥离父会话的来源标记。[历史编辑](../crates/tuka-store/src/queue/history.rs)通过代际和版本校验拒绝过期操作。客户端永远不依据最后一次看到的 `done` 选队首。

## HTTP 协议

路径均相对于 `/api/chat`，沿用目标认证与实例校验。用服务端身份及 scope，不能用请求正文指定权限。V1 写命令使用固定随机 `operationId`、UTC 毫秒 `issuedAt`；已有会话写入带 `historyEpoch`，首次创建用 `0`。重试保留**原始 ID、时间、会话和请求内容**。常规提交过旧（7 天）或超前超过 5 分钟会被拒绝，已结算客户端回执按 30 天窗口清理，仍在使用的映射保留。

| 路径 | 用法 |
| --- | --- |
| `POST /submissions` | `message`、可选 `sessionId,model,mode,chatModel,projectId,images,files`。新会话省略 sid。`202` 表示受理，不是完成。回执含 `operationId,sessionId,itemId,state,revision,sessionReady`，有运行引用时含 `runId`。 |
| `GET /operations/{op}` | 原操作响应丢失时用原 ID 查询。`preparing` 或 `sessionReady=false` 时先不要导航。遇到 `blocked`、`cancelled`、`rolled_back` 或 `deleted` 时停止等待建会话。失败回执可带本次运行的 `error`。 |
| `POST /operations/{op}/cancel` | 自身有独立操作 ID，路径是目标提交 ID。先于提交到达时建立墓碑；已领取时只停止关联 run。 |
| `GET /pending-sessions` | 列出本人首条输入尚未写入会话历史、已暂停且无执行者的首项。这些记录不提前占用正常会话列表。仅给操作版本、状态、来源和最多 100 字的客户端消息预览，不输出渠道路由。不是会话详情，不可按此地址追加新输入。 |
| `GET /sessions/{sid}/run-state` | 一致读快照，支持 `ETag` / `If-None-Match` 与 `304`。含实例、boot、epoch、revision、父 sid、gate、暂停、active、queue、问题与动作提示。`queue[].input` 为可见输入，已提交或受限项可能没有正文。 |
| `POST /sessions/{sid}/queue-actions` | `action` 见下表。修改项目带 `itemId,itemVersion`，会话级操作带 `expectedRevision`，指定活动运行用 `targetRunId`。服务端重新校验，不以按钮可见性授权。 |
| `POST /sessions/{sid}/cancel`、`/steer` | V1 定向操作带 `targetRunId`；取消等待中的问题带 `targetQuestionId`。回答仍走 `/questions/{requestID}/answer`（相对会话路径）。 |
| `POST /sessions/{sid}/compact`、`/rollback` | 回滚另带 `eventId`。运行中先校验目标和版本，只停止快照对应的运行，最多等待 10 秒收尾，再复核历史和队列。超时或出现并发提交时不截断历史、不清空待发；已发出的停止不会撤销。手动压缩仍需空闲。 |
| `GET/POST /sessions/{sid}/side-chats` | 取列表、幂等 fork。只允许从主聊 fork；子会话不继承队列、租约和执行权。改名沿用 `PATCH /sessions/{sid}`，删除走 `DELETE`，版本与操作参数经查询串传递。子会话忙或没有确认清理范围则拒绝。 |
| `GET /sessions/{sid}/run_events`、`/run-stream` | 前者分页，后者只读 SSE。均带 `bootId,runId,cursor`；不启动任务。 |

| `action` | 行为 |
| --- | --- |
| `pause` / `resume` | 只影响普通待发。显式暂停可以先于入队，打开页面和重新联网均不会恢复。最后一条移除、发送或转为引导后清空队列暂停，未核对的工具结果仍须单独处理。 |
| `begin_edit` / `save_edit` / `abort_edit` | 开始编辑时的操作 ID 作为私有 `editId`；保存或放弃时带回，保存只改 `message`。租约 15 分钟。编辑过期后保留原消息并暂停队列，已有暂停原因优先保留。 |
| `remove` / `send_now` | 移除未执行项，或显式优先一项。不能跳过未决或编辑项；暂停时只放行所选项。 |
| `retry_blocked` / `retry_previous_model` | 将明确拒绝的输入恢复到原位。后者撤销被拒的模型覆盖；队列仍暂停，检查后再恢复。 |
| `take_over` | 仅限 `lease_expired` 的远端客户端项，由新认证的受限设备显式接管。保持暂停，派发前重查租约；本机管理员不能用这个动作提升原权限。 |
| `resolve_review` | 已核对并放弃自动重发，不是重新执行。如确需再做一次，需全新用户操作。 |
| `convert_to_steer` | 冻结原项，使用原文及其图片、文件，明确接受后才移出 FIFO；不支持 Plan 或手动压缩。结果有歧义则待核对。 |

`features.steerAttachmentsV1` 为真时，`/steer` 与 `queue-actions` 的 `steer` 均接受与普通消息相同的 `images` / `files` 引用，也可以只发附件。附件沿用当前运行的模型能力，校验通过后才打断；待投递通知用 `attachmentCount` 标示附件数，投递后随同一 `runId` 的用户消息回放。旧服务端可能忽略附件字段，连接旧版时请将带附件的消息排队。

前台自动压缩已开始时，Steer 立即进入当前 `runId` 的 `pendingSteers`，不打断摘要请求，也不进入下一轮普通消息队列。压缩结束后按接收顺序合并投递，再发起下一次正文生成。用户主动停止仍可直接取消压缩。手动压缩不接受 Steer。

正文和实时引导各限 64 KiB（按 UTF-8 字节计），提交 JSON 上限 128 KiB，附件必须引用已经保存的媒体，拒绝内嵌数据。待发上限每会话 64、每用户 512，按入队记录的媒体字节计每用户上限 1 GiB。旧会话首次接入按需建控制行。

### 流与错误处理

- `/events` 的 `session_run_changed` 是可丢的失效通知，不带队列正文。主侧聊按会话和 `parentSessionId` 路由。接入、重连、切换和活动期校验时补拉快照。仅保留同目标、同 boot、未过期版本和同 run 的临时事件。每个 token 不改 revision。
- 置顶、归档或未读标记实际变化时，`session_navigation_updated` 通知客户端刷新主列表或对应的侧聊列表。收到重复、过期的 `readThrough` 不会重放历史。
- 每次连接都通过 `session` 核对会话、服务启动标识与运行 ID。`input_committed` 和轮询页的 `eventId` 表示用户输入已经写入历史，重连时按运行和事件 ID 去重。每个完整解码的 `event` 前进一格，截断帧留待下次重收。若 SSE 连续中断，客户端从已收到的游标切到 `run_events`，全程只读。
- 只有游标的 `cursor` 帧可以充当心跳。同一游标也可能下发新的 `pendingQuestion`、`pendingSteers` 和 `earlyToolResults`。缺少这些字段时保留当前状态，显式 `null` 或空数组用于清除对应的卡片。问题状态还可能直接出现在终帧。
- Rust 服务按运行保留最多 4096 条或 8 MiB 的增量，指定运行时单页最多 128 条。`reset` 或 `resetRequired` 要求重新读取历史和快照。后继运行从零开始，不能沿用前一轮的游标。历史分页按可见事件计数，隐藏的等答记录不占位置。侧聊详情和 Markdown 导出默认只包含分叉后的内容，`includeInherited=1` 可显式包含继承历史。
- `done` 或 `error` 结束本次流。中断时撤回未提交的临时正文，保留已落库的事件。停止已确认时，原提交及其停止操作均可查到 `cancelled`。等待答复时如何继续见[提问恢复](hitl-question-recovery.md)。
- 漏收终帧后，可以从会话详情和运行快照读取 `lastRunError` 的 `runId`、`code`、`message` 及可选的重试提示。保存的解释不含上游响应正文。新运行开始或回滚换代后不再显示旧错误。`delivery_unknown` 表示外发未确认，应先核对原渠道，避免重复发送。
- `400 invalid_argument`：检查固定时间、模式、附件及版本字段。`401/403`：检查认证或原执行权限。`404`：未找到或不可见。`409 stale_revision/stale_run/history_changed/item_claimed`：重新读取，不替用户自动覆盖。`idempotency_conflict`：同 ID 不同内容，先核对原回执。`review_required`：先人工核对。`429 queue_full`：保留草稿并清理或等待。`503 recovering/disabled/unavailable`：检查能力、锁及数据库可用性，不能改用旧接口重投。

## 故障处理

1. `pauseReason=restart`：普通待发在 daemon 重启后统一暂停。只领取未启动的回原位；已启动但结果不明的进入 `needs_review`。首条消息尚无会话行时在「未建会话」核对。`media_missing` 必须恢复原媒体或移除重建，不会静默去附件。`model_switch_context_exceeded` 不移动队首。
2. `waiting_for_user`：查原问题。已接受答案不受普通暂停阻挡；没有确认事件时不得假定已消费。`stopping` 只针对目标 run；清理完成后才能继续。回滚、删除会使旧代际失效，不撤销已经发生的工具效果。
3. 飞书按原账号、会话和线程回复，微信重查原账号、peer 与 context token，工作区文件另验摘要。源消息去重保证从本地持久接收开始，不覆盖 SDK 提前确认的间隙。定时任务的 occurrence 与独立 sid 同事务固定，手动触发与计划触发不合并，迟到的完成不能覆盖后续发生。外发分段记录 `sending` / `sent`；未获确认的为 `delivery_unknown`。先向原渠道核实，不因对方未见消息而重跑整轮；不承诺外部副作用恰好一次。
4. 排查只记录匿名操作别名、状态、序号和耗时。先核对操作回执、`run-state` 和持久事件，再按 `bootId`、`runId` 与游标检查流是否需要重置。不要拷贝队列 payload、认证、媒体内容或完整数据库到日志。

## 可复现验证

从仓库根运行。macOS 的路径断言用 `TMPDIR=/private/tmp`。桌面原生回归只通过统一 SSH 入口，详见 [Desktop 测试约定](../desktop/references/desktop-app-testing.md)；Android 只在[隔离模拟器](../android/references/android-app-testing.md)执行。

```sh
python3 scripts/build-tukad.py prepare
python3 scripts/build-tukad.py test -- -p tuka-store --test desktop --test store
python3 scripts/build-tukad.py test -- -p tukad-rs --lib
python3 scripts/build-tukad.py test -- -p tukad-rs --test http
python3 -m unittest discover -s scripts/desktop_tests
python3 scripts/test-desktop.py regression --suite session-runs stream terminal --dry-run
python3 scripts/test-desktop.py smoke
python3 scripts/test-desktop.py regression --platform all --suite unit session-runs stream
python3 scripts/test-desktop.py regression --platform windows --suite terminal accessibility async-client
(cd android && bash gradlew testProdDebugUnitTest assembleProdDebugAndroidTest)
(
  cd android && ANDROID_SERIAL=emulator-5576 bash gradlew connectedProdDebugAndroidTest \
    -Pandroid.testInstrumentationRunnerArguments.class=com.arloor.tuka.core.agent.AgentStreamDeliveryTest
)
python3 scripts/test-session-runs.py --serial emulator-5576 --process --desktop macos
python3 scripts/test-session-runs.py --serial emulator-5576 --process --desktop windows
python3 scripts/test-session-runs.py --serial emulator-5576 --ux
```

[原生队列夹具](../scripts/desktop_tests/session_runs.py) 只由显式编排启用，使用随机 loopback、独立临时库和授权文件。Android 编排用 `adb reverse`，强停 debug 包后核对不同 PID，再调用 connected 测试并检查 XML 非跳过。不要在个人设备运行。`testdata/session-runs/v1` 是三端共用的匿名契约。

遇到用户可见的状态不同步，优先从当前 Rust 服务端与原生客户端的回归用例定位。

| 现象 | 对应回归用例 | 关键断言 |
| --- | --- | --- |
| 队列清空后再发仍被暂停，或编辑超时后误发 | `tuka-store` 的 `pending_items_and_empty_queues_across_both_stores` 和 `queue` 单测 | 两种存储下空队列释放阻塞，超时草稿等待显式操作 |
| 回答后另一端仍显示问题，或停止后无法续聊 | `inline_shell_is_observable_only_during_the_call`、`cancelling_live_and_parked_questions_closes_the_run_and_allows_follow_up` 和 Android 的 `SessionRunUxRegressionTest` | 并行工具还在运行时也能回答和取消，问题只关闭一次，后续轮次可启动 |
| 重启后第二个问题已关，原请求仍在等待 | `cancelling_second_question_after_reopen_closes_the_original_submission`、`cancelling_a_parked_question_settles_both_receipts_despite_concurrent_queue_changes` | 按原 run 结清提交和取消回执 |
| 并行工具结果不明，另一端一直显示正在停止或待回复 | `stopping_an_uncertain_tool_requires_review_even_after_recovery` 和 `interrupted_batch_retracts_only_an_outstanding_question_once` | 关闭已失效的问题，停止回执转为需核对，重启不重放工具 |
| 断线后重复输入、漏正文或问题卡片未更新 | Desktop 的 `truncated_frame_reconnects_at_last_decoded_event`、`repeated_disconnects_poll_only_the_undelivered_suffix` 和 Android 的 `SharedRunSyncTest`、`AgentStreamDeliveryTest` | 识别握手和游标缺口，轮询补回缺失事件，输入只确认一次，慢速消费保留结束通知 |
| 长命令阻塞其他会话 | `concurrent_shells_and_writes_do_not_wait_for_other_sessions` | 同批前后台 Shell 和文件操作重叠执行，同文件写、读、编辑、追加保序，另一会话也能在长命令结束前执行 Shell 和文件写入 |
| 收到结束事件后立即压缩，或在运行中回滚 | `controls_wait_for_terminal_notices_but_never_queue_behind_active_work`、`rollback_stops_only_the_observed_run_and_replays_the_original_receipt` | 压缩可以等结束通知发完，但不排到运行中的任务之后。回滚可直接停止目标运行；旧快照和无效目标不会打断新运行。 |
| 其他会话占满执行名额时，移除消息或停止压缩后仍卡住 | `saturated_workers_allow_removal_and_cancellation_before_compaction` | 排队时仍响应移除和暂停，已受理的操作可在获得名额前结清取消回执，不写入新历史 |
| 订阅前已失败或重启后看不到失败原因 | `quota_explanation_survives_restart_without_retaining_the_upstream_body`、`quick_failure_preserves_the_operation_error_before_streaming` | 回执和快照保留可读原因，不持久化上游原始错误正文 |

### 第一阶段验收记录

以下旧服务端用例名对应 Git 历史。

| 场景 | 复现入口及关键断言 |
| --- | --- |
| Q01 | `TestSessionRunQueue`、`TestSessionRunRollbackCAS`、`failed_rollback_keeps_fifo_and_requires_explicit_resume`：失败保留顺序，追加不解暂停。 |
| Q02 | `TestSessionRunCancel`、`TestSessionRunQueueClients`：取消墓碑、领取后停止阻断 Start，旧 stop 不影响新轮。 |
| Q03 | `TestChatModelSwitchEndToEnd/shared_queue`、`TestResponsesSwitchChecksReplayedImagesBeforeCommit`、`TestSessionRunQueueClients`：同轮提交实际 PNG、模型覆盖与 Plan，预检拒绝时无输入证据且原项保留，恢复后 A→B→C、旧错误消失；另测断线重连。 |
| Q04 | `TestSessionRunQueueClients/Q04_empty_stop_does_not_park_future_turns`：停止空队列、再发、运行中追加，真实 dispatcher 自动接力且无重复。 |
| Q05 | `TestSideChatManualCompactionPublishesParentIDAndPreservesProjection`、`TestManualCompactionLifecycleAndGuards`：中途读快照禁止引导、父路由和收尾。 |
| Q06 | `TestSessionRunRollbackCAS`、`TestSessionRunRollbackAndVersionedDelete`、`SessionRunStateTest`：过期 epoch、版本、流不能改写新状态。 |
| Q07 | `TestSessionRunConcurrent`、`TestSessionRunQueueRestartBeforeCreate`、`SessionRunNativeClientTest`：同 ID 回执、异内容冲突、恢复原 sid 和 fork 去重。 |
| Q08 | `TestSessionRunStaleEditAndPriority`、`TestSessionRunQueue`：编辑租约与版本冲突、过期暂停、显式优先。 |
| Q09 | `TestSessionRunQueueConversionAndFairness`、`TestSessionRunQueueAdmission`：公平领取、热点互斥、准入额度。 |
| Q10 | `TestSessionRunQueueClients`、`TestRunEventsReturnsActivePartialStreamWithCursor`、三端契约：真实 SSE 重连及 304、重放不写版本、旧 cursor 要求重置。 |
| Q11 | `TestSessionRunQuestionAndResume`、`TestQuestionReservationLosesToQueuedSteer`、`TestQuestionResumeSteer`、`TestQuestionRecoveryProcessCrashes`：问题与引导互斥、确认与恢复。 |
| Q12 | `TestDoubaoSearchContinuation`、`TestSteerImmediatelyInterruptsRunningToolAndPersistsVisibleUserMessage` 和嵌套模块：内部续答不是出队信号。 |
| Q13 | `sessionrun` 和 `api` 两组 `TestSessionRunCrashMatrix`、`TestAsyncDeliveryCrashMatrix`：进程屏障、用户事件、模拟 effect、投递与二次恢复。 |
| Q14 | `TestCreateSideChatWhileParentIsRunningAndGuardsDestructiveOps`、`TestSessionRunRollbackAndVersionedDelete`：安全 fork、禁止再 fork、忙时拒删。 |
| Q15 | `TestAsyncSessionBoundaries`、`TestRollbackCancelsActiveRunAndWaitsForCleanup` 和 `runtime` 回归：异步隔离、清理后才截断。 |
| Q16 | `TestSessionRunFeishuQueue`、`TestSessionRunWeixinBatch` 及原渠道测试：稳定 ID、重新拉取、分段与跨线程/peer 停止隔离。 |
| Q17 | `TestSessionRunOccurrences`、`TestHybridScheduleRunnerLocalMirrorsEventsToRunEventsEndpoint` 和 `scheduletask` 回归：冻结回滚、定时/手动独立、晚到 Finish。 |
| Q18 | `TestSessionRunStaleRemoteAndDowngrade`、`TestSessionRunStaleLeaseAndMissingMedia`：异用户、远端编辑、撤销与受限接管，不退回本机权限。 |
| Q19 | `terminal`、`right_workbench`、`SessionRunProcessTest`、`SessionRunNativeClientTest`：托盘与草稿、强停新 PID、Activity 重建和方向切换、目标切走再切回。 |
| Q20 | `scripts/test-session-runs.py --desktop macos`：同一临时实例，Compose 操作与仓储、真实 GPUI 点击、生产 ViewModel 重建；不以截图判断状态。 |
| Q21 | `TestSessionRunStaleRemoteAndDowngrade`、`TestSessionRunQueueClients`、`message_queue`、`SessionRunStateTest`：旧协议忙拒绝、开关冻结、旧项显式导入及不降级重投。 |
| Q22 | `TestSessionRunStaleWriterAndLimit`、`TestSessionRunDispatcherLock`、`TestSessionRunStaleLeaseAndMissingMedia`：单 writer、文件锁竞争、缺媒体拒绝。 |

### 历史测量（原服务端）

同机同一测试二进制，对比原立即执行入口和 V1 内联领取，60 轮 × 512 B，报告受理、到 runner、到结束的 p50/p95、重连响应体字节、每轮分配、writer 连接池等待和空闲 CPU。一次样本：立即执行到 runner 为 0.401/0.750 ms，V1 为 0.937/2.142 ms；结束分别为 0.608/1.040 和 1.279/2.869 ms；V1 持久受理 0.278/0.708 ms。每轮重连响应体 1339/1482 B、分配 435522/519200 B，两组 writer 等待均为 0，5.5 秒空闲单核 CPU 约 0.012%/0.017%。不是历史版本二进制对比、真实网络/模型时延、RSS 或长稳结论。线上渠道和真实用户数据不用于故障注入。
