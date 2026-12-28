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

代码入口：[客户端协议与派发](../daemon/internal/api/session_runs.go) · [输入与事件同事务登记](../daemon/internal/sessionrun/evidence.go) · [重启恢复](../daemon/internal/sessionrun/recovery.go)。

## 启用与回退

- 从 0.1.50 起，`tukad` 默认启用共享队列。启动前设置 `TUKA_SESSION_RUNS_V1=0` 可关闭；取消设置或设为 `1` 后重启可重新启用。以当前目标 `GET /api/chat/capabilities` 的 `features.sessionRunsV1` 为准；`sideChatsV1` 独立描述侧聊支持。Android 同时具备两项能力才显示新建侧聊入口。仅有客户端升级不会更改旧 daemon 行为。
- 使用同一个二进制关闭开关仍会迁移、核对并保留已有记录。停止普通派发，允许查询、定向取消、移除和核对。旧 `POST /run_sse` 是立即执行接口，不会帮旧端排队；忙或有共享待发返回 `409 session_busy`。不能无版本清掉共享消息。旧端没有跨请求幂等或提交前定向取消的保证。
- 回退前停止入站，在启用 V1 的版本核对问题、未建会话、所有待发和未确认外发，显式完成或丢弃。确认没有活动执行者后停止 daemon，备份完整数据目录（含 SQLite WAL 与媒体）。不可将尚有待处理项的库直接交给不认识这些表的旧二进制，也不要手工删除表、清 writer 锁或改写 ADK 历史。
- V1 不调用本地自动出队。旧版内存待发需逐条点击导入；导入是普通提交，空闲时可能立即执行。旧端曾发送但无法确认的内容应先核对历史。已被 daemon 接收的项不复制到托盘快照，也不能退回旧端重发。

## 所有权和存储

`daemon/internal/harness/bootstrap.go` 在 `.runner.lock` 保护下调用 `api.Server.StartSessionRuns`，生产环境同一库只有一个调度者。`sessionrun.Controller` 按 `(app,user,sid)` 管理 FIFO，主聊和各侧聊独立。就绪扫描按会话轮转，非阻塞 wake 配合 5 秒兜底。运行中不占用 SQL 事务；网络、媒体、ADK、等待取消都在写事务外。`runtime` 保留会话写入、防突变和后台提交的互斥职责。

| SQLite 表 | 持久事实 |
| --- | --- |
| `tuka_run_sessions` | 会话 `revision`、`epoch`、gate、暂停原因、活动 run、位置与调度顺序 |
| `tuka_run_operations` | 本人、来源命名空间内的操作 ID、请求摘要、结果引用、取消墓碑 |
| `tuka_run_items` | 稳定 item、顺序、版本、受限来源、暂存输入与真实事件 ID |
| `tuka_run_attempts` | 每次尝试的 run、boot、阶段、结果、输入证据；同一会话至多一个非终态尝试 |
| `tuka_run_deliveries` | 原目标每段发送前与回执状态；不等价于模型结果 |

`operationId` 标识一次命令，`itemId` 标识一条排队内容，`runId` 标识一次尝试。编辑不换位置；重试被拒的输入会产生新尝试。同轮引导、多次 `Runner.Run` 和内核续答不换业务 run。已接受的 HITL 答案由原问题恢复 worker 领取 `resume`，不会变成新用户轮次。手动压缩为 `manual_compaction`，不可引导；自动前台压缩属于原轮，idle 提交给前台让路。

`sessionrun.WithInput` 只标记当前执行者的真实首条用户输入。`runtime` 跳过 preview、确认复用等非最终写入，`BindEvents` 的 SQLite 触发器在带 `tuka_run_input_v1` 的事件 INSERT 时同步登记证据。没有按正文、时间或最近事件猜测。fork 剥离来源标记，回滚在原截断事务里调用 `ApplyRollbackTx`，旧操作重放不会再执行。运行结束先清理工具和句柄、释放槽，再结算状态和通知。客户端永远不依据最后一次看到的 `done` 选队首。

## HTTP 协议

路径均相对于 `/api/chat`，沿用目标认证与实例校验。用服务端身份及 scope，不能用请求正文指定权限。V1 写命令使用固定随机 `operationId`、UTC 毫秒 `issuedAt`；已有会话写入带 `historyEpoch`，首次创建用 `0`。重试保留**原始 ID、时间、会话和请求内容**。常规提交过旧（7 天）或超前超过 5 分钟会被拒绝，已结算客户端回执按 30 天窗口清理，仍在使用的映射保留。

| 路径 | 用法 |
| --- | --- |
| `POST /submissions` | `message`、可选 `sessionId,model,mode,chatModel,projectId,images,files`。新会话省略 sid。`202` 表示受理，不是完成。回执含 `operationId,sessionId,itemId,state,revision,sessionReady`，有运行引用时含 `runId`。 |
| `GET /operations/{op}` | 原操作响应丢失时查询；`preparing` 或 `sessionReady=false` 不可导航。不要生成新 ID 再发。 |
| `POST /operations/{op}/cancel` | 自身有独立操作 ID，路径是目标提交 ID。先于提交到达时建立墓碑；已领取时只停止关联 run。 |
| `GET /pending-sessions` | 列出本人还没有 ADK 会话行、已暂停且无执行者的首项。仅给操作版本、状态、来源和最多 100 字的客户端消息预览，不输出渠道路由。不是会话详情，不可按此地址追加新输入。 |
| `GET /sessions/{sid}/run-state` | 一致读快照，支持 `ETag` / `If-None-Match` 与 `304`。含实例、boot、epoch、revision、父 sid、gate、暂停、active、queue、问题与动作提示。`queue[].input` 为可见输入，已提交或受限项可能没有正文。 |
| `POST /sessions/{sid}/queue-actions` | `action` 见下表。修改项目带 `itemId,itemVersion`，会话级操作带 `expectedRevision`，指定活动运行用 `targetRunId`。服务端重新校验，不以按钮可见性授权。 |
| `POST /sessions/{sid}/cancel`、`/steer` | V1 定向操作带 `targetRunId`；取消等待中的问题带 `targetQuestionId`。回答仍走 `/questions/{requestID}/answer`（相对会话路径）。 |
| `POST /sessions/{sid}/compact`、`/rollback` | 版本化维护命令；回滚另带 `eventId`。变更期间冻结写入，失败不提前清空待发。 |
| `GET/POST /sessions/{sid}/side-chats` | 取列表、幂等 fork。只允许从主聊 fork；子会话不继承队列、租约和执行权。改名沿用 `PATCH /sessions/{sid}`，删除走 `DELETE`，版本与操作参数经查询串传递。子会话忙或没有确认清理范围则拒绝。 |
| `GET /sessions/{sid}/run_events`、`/run-stream` | 前者分页，后者只读 SSE。均带 `bootId,runId,cursor`；不启动任务。 |

| `action` | 行为 |
| --- | --- |
| `pause` / `resume` | 仅影响普通待发。Enter、打开页面和联网不恢复，空队列不留暂停。 |
| `begin_edit` / `save_edit` / `abort_edit` | 开始编辑时的操作 ID 作为私有 `editId`；保存或放弃时带回，保存只改 `message`。租约 15 分钟，失效时暂停，半成品不自动发送。 |
| `remove` / `send_now` | 移除未执行项，或显式优先一项。不能跳过未决或编辑项；暂停时只放行所选项。 |
| `retry_blocked` / `retry_previous_model` | 将明确拒绝的输入恢复到原位。后者撤销被拒的模型覆盖；队列仍暂停，检查后再恢复。 |
| `take_over` | 仅限 `lease_expired` 的远端客户端项，由新认证的受限设备显式接管。保持暂停，派发前重查租约；本机管理员不能用这个动作提升原权限。 |
| `resolve_review` | 已核对并放弃自动重发，不是重新执行。如确需再做一次，需全新用户操作。 |
| `convert_to_steer` | 冻结原项，明确接受后才移出 FIFO；不支持附件、Plan 或手动压缩。结果有歧义则待核对。 |

正文最多 64 KiB，提交 JSON 上限 128 KiB，附件必须引用已经保存的媒体，拒绝内嵌数据。待发上限每会话 64、每用户 512，按入队记录的媒体字节计每用户上限 1 GiB。旧会话首次接入按需建控制行。

### 流与错误处理

- `/events` 的 `session_run_changed` 是可丢的失效通知，不带队列正文。主侧聊按会话和 `parentSessionId` 路由。接入、重连、切换和活动期校验时补拉快照。仅保留同目标、同 boot、未过期版本和同 run 的临时事件。每个 token 不改 revision。
- `session` 表示运行进入会话阶段，`input_committed` 才是用户事件写入证据；重连可再次收到同一证据，按运行与事件 ID 去重。`event` 是增量，`done` / `error` 只结束该次尝试。内存缓冲上限 4096 条或 16 MiB，单页最多 128 条。`reset` / `resetRequired` 时重读历史和快照，从新 run 的起点追赶，不沿用旧 cursor。权限裁剪在输出端执行。
- 即使错过终帧，也可在 `run-state` 快照查看 `lastRunError={runId,code}`。无活动运行时，只检查当前 `historyEpoch` 的最新终态。新运行开始、后续成功或回滚换代后，不再显示旧错误。`delivery_unknown` 表示外发未确认，优先于模型结果显示；先核对原渠道，不自动重发。
- `400 invalid_argument`：检查固定时间、模式、附件及版本字段。`401/403`：检查认证或原执行权限。`404`：未找到或不可见。`409 stale_revision/stale_run/history_changed/item_claimed`：重新读取，不替用户自动覆盖。`idempotency_conflict`：同 ID 不同内容，先核对原回执。`review_required`：先人工核对。`429 queue_full`：保留草稿并清理或等待。`503 recovering/disabled/unavailable`：检查能力、锁及数据库可用性，不能改用旧接口重投。

## 故障处理

1. `pauseReason=restart`：普通待发在 daemon 重启后统一暂停。只领取未启动的回原位；已启动但结果不明的进入 `needs_review`。首条消息尚无会话行时在「未建会话」核对。`media_missing` 必须恢复原媒体或移除重建，不会静默去附件。`model_switch_context_exceeded` 不移动队首。
2. `waiting_for_user`：查原问题。已接受答案不受普通暂停阻挡；没有确认事件时不得假定已消费。`stopping` 只针对目标 run；清理完成后才能继续。回滚、删除会使旧代际失效，不撤销已经发生的工具效果。
3. 飞书按原账号、会话和线程回复，微信重查原账号、peer 与 context token，工作区文件另验摘要。源消息去重保证从本地持久接收开始，不覆盖 SDK 提前确认的间隙。定时任务的 occurrence 与独立 sid 同事务固定，手动触发与计划触发不合并，迟到的完成不能覆盖后续发生。外发分段记录 `sending` / `sent`；未获确认的为 `delivery_unknown`。先向原渠道核实，不因对方未见消息而重跑整轮；不承诺外部副作用恰好一次。
4. 排查只记录匿名操作别名、状态、序号和耗时。不要拷贝队列 payload、测试交接文件、认证、媒体内容或完整数据库到日志。`tuka.session_run.duration` 的阶段包括 `submit_to_durable`、`queue_wait`、`claim_to_start`、`input_to_sse`、`finish_to_claim`、`writer_wait`。`tuka.session_run.transitions` 区分 `stream_reset`、`stale_finish`、`dedup_hit`、`needs_review`、`delivery_unknown`。SSE 可见时间是服务端发出证据的时间，不是 UI 绘制时间。

## 可复现验证

从仓库根运行。macOS 的路径断言用 `TMPDIR=/private/tmp`。桌面原生回归只通过统一 SSH 入口，详见 [Desktop 测试约定](../desktop/references/desktop-app-testing.md)；Android 只在[隔离模拟器](../android/references/android-app-testing.md)执行。

```sh
python3 scripts/build-tukad.py prepare
(cd daemon && export TMPDIR=/private/tmp && \
  go test -gcflags='all=-N -l' -count=1 ./... && \
  go test -gcflags='all=-N -l' -race -count=20 ./internal/sessionrun ./internal/api -run 'TestSessionRun(Concurrent|Cancel|Queue|Stale|Question|Rollback)' && \
  (cd adkcontextcompact && go test -gcflags='all=-N -l' -count=1 ./...))
mkdir -p desktop/target
python3 scripts/build-tukad.py build --output desktop/target/fixture-tukad
(cd desktop && cargo check --locked --features timeline-bench && TUKA_DAEMON_BIN="$PWD/target/fixture-tukad" TMPDIR=/private/tmp cargo test --locked --bin tuka)
python3 -m unittest discover -s scripts/desktop_tests
python3 scripts/test-desktop.py regression --suite session-runs stream terminal --dry-run
python3 scripts/test-desktop.py smoke
python3 scripts/test-desktop.py regression --suite session-runs stream terminal
(cd android && bash gradlew testProdDebugUnitTest assembleProdDebugAndroidTest)
python3 scripts/test-session-runs.py --serial emulator-5576 --process --desktop macos
```

`TestSessionRunNativeFixture` 只由显式编排启用。随机 loopback、独立临时库和授权文件；Android 编排用 `adb reverse`，强停 debug 包后核对不同 PID，再调用 connected 测试并检查 XML 非跳过。不要在个人设备运行。`testdata/session-runs/v1` 是三端共用的匿名契约。下面是定位入口，不是 22 次生产流量回放；同一行可由多个不同层级的断言共同覆盖。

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

### 离线测量

```sh
(cd daemon && TUKA_RUN_PROFILE=1 TMPDIR=/private/tmp go test -gcflags='all=-N -l' ./internal/api -run '^TestSessionRunProfile$' -count=1 -v)
```

同机同一测试二进制，对比原立即执行入口和 V1 内联领取，60 轮 × 512 B，报告受理、到 runner、到结束的 p50/p95、重连响应体字节、每轮分配、writer 连接池等待和空闲 CPU。一次样本：立即执行到 runner 为 0.401/0.750 ms，V1 为 0.937/2.142 ms；结束分别为 0.608/1.040 和 1.279/2.869 ms；V1 持久受理 0.278/0.708 ms。每轮重连响应体 1339/1482 B、分配 435522/519200 B，两组 writer 等待均为 0，5.5 秒空闲单核 CPU 约 0.012%/0.017%。不是历史版本二进制对比、真实网络/模型时延、RSS 或长稳结论。线上渠道和真实用户数据不用于故障注入。
