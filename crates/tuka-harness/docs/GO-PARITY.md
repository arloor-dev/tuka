# Go 对照验收手册（第一阶段归档）

这里的命令、链接与门禁对应当时的 Git 快照。独立 Rust 产品的验收及移除范围以[迁移交接](GO-REMOVAL.md)为准。

[阶段入口](ROADMAP.md) · [当前状态](STATUS.md) · [报告模板](evidence/README.md) · [例外审查](DECISIONS.md)

**结果按每行的 Go、Rust、差分三列独立记录。** Go 为固定快照，Rust 为独立库或已接入 Rust 的候选宿主。两种证据不能互相替代。各阶段报告说明观察层、断言、跳过和平台边界。额外的[真实历史离线回放](evidence/REPLAY-R01.md)不计入合成夹具分母。

## 对照对象

1. 按 [P01](phases/01-go-baseline.md) 固定完整 SHA 和测试适配补丁。工作树另有变更时只接受独立 `candidate` 记录。比较的是已确认的行为，不是 ADK 内部对象或 Go 调用栈。规范和 Go 冲突时阻塞并登记决策，不静默复制缺陷。
2. 独立临时目录分别装配相同脚本、逻辑时钟、响应序列、工具与故障点。工具有副作用时只在两份合成样本上跑，绝不同库双写或重复真实外发。Go 对照同时校验产品不变量和差分；两边一样错也不能通过。新增语义只以独立规定的断言和负样本为准。
3. 采集点就屏蔽凭据、用户路径、消息与回放原文，身份只比较关系；需要字节级断言的签名和内容只用人工合成样本。显式投影 `json:"-"` 字段的测试事实，不序列化整个宿主对象。
4. 将 `case_id / step / layer / kind / logical_id / attempt / payload / causes` 记录成有序轨迹；完整提交与预览分开。比较先验证样本数、版本和必需事件，再查因果边、计数、状态与内容，最后核对故障后的结果。输出首个分歧的步骤、字段路径、两侧摘要和重现种子。空输入、跳过、未知格式、未匹配测试或缺字段都不能产生通过结果。
5. 只读比较永不更新 `expected`。升级基线须单列旧/新版本、受影响用例、前后差异、审批和重跑证据。已验收但受影响的阶段退回 `verifying`。

## 观察层与允许差异

| 层 | 捕获位置 | 允许的规范化 | 必须保留 |
|---|---|---|---|
| L1 核心 | 内存脚本、动作、提交器 | 不比内部函数名，独立并发完成按显式因果边比 | 调用顺序约束、次数、错误类型、终态、执行与提交证据 |
| L2 协议 | 本地 HTTP 对端收到的请求和返回流 | 普通 JSON 对象可作语义比较；只忽略列明的传输噪声 | 请求数量、缺省/null/空数组、有序工具、签名原字节、缓存身份关系和实际稳定前缀 |
| L3 存储 | 提交前后、停机重启和逆向恢复后的事实 | 合成随机 ID 按类型建立双向一一映射，时间可平移但保留先后 | 版本、隔离域、分支、关联、断点、附件、外部副作用计数、增量和重启行为 |
| L4 产品 | HTTP、SSE、客户端投影、假渠道与测试进程 | 无语义传输分片；分别按各平台基准对比 | reset、终帧、游标、权限、可见顺序、投递次数、状态码及错误体 |

仅可合并同响应、同尝试、同内容块的相邻文本 delta，不跨签名、工具、reset 或块边界。禁止全局排序、丢弃未知键或统一把 ID 置空。若同一 ID 在两处出现，映射后也必须相同。服务端缓存实际命中、随机生成文本和壁钟不能直接当作可重放输入。

## 用例矩阵

表头中「现有」为 Go 侧定位点，不保证单个现有测试覆盖完整断言；「补」为需新增的 Go 观测或脚本。Go 对照样本和新增能力脚本分别列于[证据索引](evidence/README.md)。`拟测` 保留原设计标签，实测入口、覆盖边界及差异以各报告为准。输入列的故障需反向验证比较器；除上表外不允许宽松匹配。`硬` 为本阶段必测，未通过即阻塞；`门` 为切换判定，缺证据不能切换。每一行要分别更新适用的 Go、Rust、差分及报告链接；P05A 的新增能力采用下述独立断言。P01 自测的 Rust 列不适用，差分指两次 Go 导出或变异轨迹；不能拿它充当 Rust 通过结果。

### P01 · 确立 Go 参照和可证伪的比较器

| ID | 阶段 | Go 锚点 | 输入或故障 | 层 | 必须满足 | 拟测 | Go | Rust | 差分 | 证据 | 级别 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| BASE-001 | [P01](phases/01-go-baseline.md) | [TestSessionRunQueueClients](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/session_runs_fixture_test.go) | 六个固定种子各导出两次 | L1 | 不漂移且清单非空 | `repeat_export` | 通过 | 不适用 | 通过 | [P01-R01](evidence/P01-R01.md) | 硬 |
| BASE-002 | [P01](phases/01-go-baseline.md) | 补：比较器自测 | 五种单点变异 | L1 | 逐项失败且首个差异准确 | `mutation_check` | 通过 | 不适用 | 通过 | [P01-R01](evidence/P01-R01.md) | 硬 |

### P02 · 消息协议、可见性与历史回放

| ID | 阶段 | Go 锚点 | 输入或故障 | 层 | 必须满足 | 拟测 | Go | Rust | 差分 | 证据 | 级别 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| MSG-001 | [P02](phases/02-protocol-replay.md) | [history.go](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/adkbridge/history.go) | 混合推理/工具/媒体 | L1 | 块顺序、空签名和私有项属主不变 | `mixed_blocks` | 通过 | 通过 | 通过 | [P02-R01](evidence/P02-R01.md) | 硬 |
| MSG-002 | [P02](phases/02-protocol-replay.md) | [provider.go](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider.go) | 损坏记录、未知版本、错属主 | L1 | 只修副本或拒绝，日志无泄漏 | `invalid_history` | 通过 | 通过 | 通过 | [P02-R01](evidence/P02-R01.md) | 硬 |

### P03 · 无外部副作用的执行闭环

| ID | 阶段 | Go 锚点 | 输入或故障 | 层 | 必须满足 | 拟测 | Go | Rust | 差分 | 证据 | 级别 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| LOOP-001 | [P03](phases/03-engine-runner.md) | [TestStreamRetryRetractsPreviewEndToEnd](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/stream_retry_e2e_test.go) | 中途断流重试 | L1 | reset先于新预览，终态和用量无重复 | `retry_reset` | 通过 | 通过 | 通过 | [P03-R01](evidence/P03-R01.md) | 硬 |
| LOOP-003 | [P03](phases/03-engine-runner.md) | [TestOAuthMixedToolResultReplay](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/openairesponses/backend_apply_patch_test.go) | 零/单/多调用、并行逆序、托管工具 | L1 | 按调用归属回放，第二请求不缺结果 | `tool_batch` | 通过 | 通过 | 通过 | [P03-R01](evidence/P03-R01.md) | 硬 |
| LOOP-004 | [P03](phases/03-engine-runner.md) | 补：[resilience](https://github.com/arloor-dev/tuka/tree/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/resilience) | 半截参数、提交失败、过期回执、慢读 | L1 | 未确认不派发，取消后无复活 | `stale_ack` | 通过 | 通过 | 通过 | [P03-R01](evidence/P03-R01.md) | 硬 |

### P04 · 引导、续答、人工答复与恢复

| ID | 阶段 | Go 锚点 | 输入或故障 | 层 | 必须满足 | 拟测 | Go | Rust | 差分 | 证据 | 级别 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| CTL-001 | [P04](phases/04-control-recovery.md) | [TestQuestionReservationLosesToQueuedSteer](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/questions_bridge_test.go)、[TestSessionRunContract](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/sessionrun/contract_test.go) | 引导与关轮/提问竞争 | L1 | 已受理引导优先，普通FIFO不消费 | `steer_race` | 通过 | 通过 | 通过 | [P04-R01](evidence/P04-R01.md) | 硬 |
| HITL-001 | [P04](phases/04-control-recovery.md) | [TestQuestionResumeParallelBridge](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/questions_bridge_test.go) | 提前答、同答、冲突、缺断点 | L1 | 只采纳首次有效答，未知结果停下 | `early_answer` | 通过 | 通过 | 通过 | [P04-R01](evidence/P04-R01.md) | 硬 |
| LOOP-002 | [P04](phases/04-control-recovery.md) | [TestResponsesEmptyContinuation](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/empty_continuation_test.go)、[TestDoubaoSearchContinuation](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/doubao_continuation_test.go) | 历史旧标记、搜索空答 | L1 | 有界续答，临时材料不入历史 | `empty_retry` | 通过 | 通过 | 通过 | [P04-R01](evidence/P04-R01.md) | 硬 |

### P05 · 请求预算、缓存前缀和压缩（D1）

| ID | 阶段 | Go 锚点 | 输入或故障 | 层 | 必须满足 | 拟测 | Go | Rust | 差分 | 证据 | 级别 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| CTX-001 | [P05](phases/05-context-compaction.md) | [TestRunnerCompactionUsesOutgoingPromptNotHistoricalUsage](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/adkbridge/compaction_test.go)、[TestF2ThresholdBoundaries](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/adkbridge/compaction_test.go) | 阈值三点、未知窗口、媒体 | L1 | 预算按待发输入，不重复扣输出 | `input_budget` | 通过 | 通过 | 通过 | [P05-R01](evidence/P05-R01.md) | 硬 |
| CTX-002 | [P05](phases/05-context-compaction.md) | [TestFullRewriteCacheSafeForkMatchesMainPrefixAndHostedTools](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/adkbridge/compaction_test.go)、[TestWorkerInheritsTurnModelAndIsolatesCompaction](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/adkbridge/compaction_test.go) | 模式切换与子代理摘要 | L1 | 工具前缀稳定，父子身份分离 | `prefix_fork` | 通过 | 通过 | 通过 | [P05-R01](evidence/P05-R01.md) | 硬 |
| CTX-003 | [P05](phases/05-context-compaction.md) | [TestRunnerCompactionStopsAfterFirstFailureAndResetsNextTurn](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/adkbridge/compaction_test.go)、[TestF7PostWriteCallbackFailureDoesNotDuplicateCheckpoint](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/adkbridge/compaction_test.go) | 覆盖窗同时间戳插入、提交后报错 | L1 | 冲突丢弃，域内抑制，不双写 | `conflicting_summary` | 通过 | 通过 | 通过 | [P05-R01](evidence/P05-R01.md) | 硬 |
| CTX-004 | [P05](phases/05-context-compaction.md) | [TestCrossPathCompactionFlows](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/adkbridge/compaction_test.go)、[TestFullRewriteSummarizesOnlyTheSelectedBranch](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/adkbridge/compaction_test.go) | 主/子、手动、闲时及分支 | L1 | 只总结选定范围，保留活跃输入 | `branch_budget` | 通过 | 通过 | 通过 | [P05-R01](evidence/P05-R01.md) | 硬 |

<a id="orchestration"></a>

### P05A · 编排验收：兼容与新能力分开

这组案例由 [P05A](phases/05a-orchestration.md) 负责 L1。用稳定的任务 ID、尝试、消息序号和等待代次驱动离线脚本。`兼容` 行用冻结的 Go 执行轨迹；`新增` 行没有等价 Go 能力，使用经评审的输入轨迹、预期不变量和会失败的变异样本。新增行的 Go 和差分列填“不适用”，绝不能记作 Go 通过或将其从必测总数删除。Rust 列记录执行及断言结果，证据区分实际与预期。现有 Go 只覆盖部分行为的，保留原矩阵独立对照，不拿新增行替换。

| ID | 阶段 | 依据 | 输入或故障 | 层 | 必须满足 | 拟测 | Go | Rust | 差分 | 证据 | 级别 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| ORCH-001 | [P05A](phases/05a-orchestration.md) | 新增：父子并行 | 主代理派两名只读调查员，同时检查公共接口 | L1 | 两个子执行区间重叠，子完成前已有父工作证据 | `parallel_research` | 不适用 | 通过 | 不适用 | [P05A-R01](evidence/P05A-R01.md) | 硬 |
| ORCH-002 | [P05A](phases/05a-orchestration.md) | 新增：等待成本 | All 挂起时推进虚拟时钟并送进度、首个成功 | L1 | 额外模型调用为零，不占模型名额，不领取下轮输入 | `no_poll_generation` | 不适用 | 通过 | 不适用 | [P05A-R01](evidence/P05A-R01.md) | 硬 |
| ORCH-003 | [P05A](phases/05a-orchestration.md) | 新增：有序归属 | B 先于 A 完成；另测完成早于登记 | L1 | 两份结果按对应调用入账，无漏唤醒，无错误串单 | `early_completion` | 不适用 | 通过 | 不适用 | [P05A-R01](evidence/P05A-R01.md) | 硬 |
| ORCH-004 | [P05A](phases/05a-orchestration.md) | 新增：依赖门 | 缺前置、成环、协议写完但未核实 | L1 | 非法图不生效，契约核实后才放行两个独立后继 | `contract_gate` | 不适用 | 通过 | 不适用 | [P05A-R01](evidence/P05A-R01.md) | 硬 |
| ORCH-005 | [P05A](phases/05a-orchestration.md) | 新增：资源冲突 | 写根重叠、路径别名、共享构建目录 | L1 | 冲突串行或真正隔离，不可授权的动作拒绝 | `scope_conflict` | 不适用 | 通过 | 不适用 | [P05A-R01](evidence/P05A-R01.md) | 硬 |
| ORCH-006 | [P05A](phases/05a-orchestration.md) | 新增：停止传播 | 父停止与子任务完成同时到达 | L1 | 停止后不再派发；附属任务结算或明确中断，旧结果不重启 | `cancel_group` | 不适用 | 通过 | 不适用 | [P05A-R01](evidence/P05A-R01.md) | 硬 |
| ORCH-007 | [P05A](phases/05a-orchestration.md) | 兼容：[后台契约](../../../docs/async-tasks.md)、[投递](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/asynctask/delivery.go) | 旧后台调用在父轮结束后完成 | L1 | 只更新结果与卡片，不启动新的主聊模型请求 | `detached_idle` | 通过 | 通过 | 通过 | [P05A-R01](evidence/P05A-R01.md) | 硬 |
| ORCH-008 | [P05A](phases/05a-orchestration.md) | 新增：恢复去重 | 同终态重复投递，重放 ACK 前记录、旧代通知 | L1 | 同一等待代次最多恢复一次，结果不重复消费 | `resume_once` | 不适用 | 通过 | 不适用 | [P05A-R01](evidence/P05A-R01.md) | 硬 |
| ORCH-009 | [P05A](phases/05a-orchestration.md) | 新增：失败分流 | 一个分支失败；FirstSuccess 全失败 | L1 | 保留已完成证据，后继阻塞，失败集合可返回，不死等或盲重试 | `failed_branch` | 不适用 | 通过 | 不适用 | [P05A-R01](evidence/P05A-R01.md) | 硬 |
| ORCH-010 | [P05A](phases/05a-orchestration.md) | 新增：用户优先 | 等待时注入实时引导，随后旧代完成 | L1 | 按原轮接收引导，旧代不能并发恢复，未读结果仍可见 | `steer_during_join` | 不适用 | 通过 | 不适用 | [P05A-R01](evidence/P05A-R01.md) | 硬 |
| ORCH-011 | [P05A](phases/05a-orchestration.md) | 新增：独立复核 | 新只读 Reviewer 审查时变更受审文件 | L1 | 无实现者私有上下文；版本过期必须核实，不以旧报告放行 | `review_revision` | 不适用 | 通过 | 不适用 | [P05A-R01](evidence/P05A-R01.md) | 硬 |
| ORCH-012 | [P05A](phases/05a-orchestration.md) | 新增：归属核对 | 预置未提交修改并插入外部写入 | L1 | 已有、本人、兄弟、外部和未知分别标注，不能误认领或清理 | `external_change` | 不适用 | 通过 | 不适用 | [P05A-R01](evidence/P05A-R01.md) | 硬 |
| ORCH-013 | [P05A](phases/05a-orchestration.md) | 新增：压缩恢复 | 有未读结果和未完成分支时压缩父上下文 | L1 | 图、等待代次与收件箱不丢，缓存身份不串，不重复派发 | `compact_group` | 不适用 | 通过 | 不适用 | [P05A-R01](evidence/P05A-R01.md) | 硬 |
| ORCH-014 | [P05A](phases/05a-orchestration.md) | 新增：权限单调 | 只读角色请求写入、递归派发或超预算 | L1 | 越权动作执行次数为零；自动策略不影响既有后台配额 | `deny_escalation` | 不适用 | 通过 | 不适用 | [P05A-R01](evidence/P05A-R01.md) | 硬 |
| ORCH-015 | [P05A](phases/05a-orchestration.md) | 新增：关轮屏障 | Any 或 FirstSuccess 提前返回，仍有附属任务 | L1 | 禁止直接报成功；必须结算、取消并清理或获准移交 | `finish_fence` | 不适用 | 通过 | 不适用 | [P05A-R01](evidence/P05A-R01.md) | 硬 |

**验证分层**：P01 先补 Detached 的可观察模型调用数与通知记录，并为新增用例设计 `oracle=spec`；在 P05A 对照或断言内存轨迹。P07 用真实隔离样本复验写冲突、外部修改和 Reviewer；P08/P09 复验存储、强停、取消与消息恢复；P10 复验任务树、重连和单独停止；P11 测成本。后续报告以 `用例 ID + 层级 + 版本` 关联，不用 L1 覆盖后续未验收结果。

### P06 · Provider 适配与真实出线请求

| ID | 阶段 | Go 锚点 | 输入或故障 | 层 | 必须满足 | 拟测 | Go | Rust | 差分 | 证据 | 级别 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| WIRE-001 | [P06](phases/06-providers.md) | [TestOpenAIOAuthProfileWireCompatibility](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/openairesponses/backend_oauth_test.go)、[TestOAuthMixedToolResultReplay](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/openairesponses/backend_apply_patch_test.go) | OAuth混合调用后第二请求 | L2 | developer位置、session_id关联及结果顺序正确 | `oauth_wire` | 通过 | 通过 | 通过 | [P06-R01](evidence/P06-R01.md) | 硬 |
| WIRE-002 | [P06](phases/06-providers.md) | [TestSignedPartBoundariesSurviveStreamReplay](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/gemini/gemini_test.go) | Gemini两路径、多调用与空文本 | L2 | Part签名原位原字节不扩散 | `gemini_parts` | 通过 | 通过 | 通过 | [P06-R01](evidence/P06-R01.md) | 硬 |
| WIRE-003 | [P06](phases/06-providers.md) | [TestResponsesRequestDecodingAndStatelessReplay](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/deepseek/deepseek_test.go)、[TestEncryptedOnlyReasoningReplayOmitsOutputStatus](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/grok/grok_test.go) | DeepSeek/Grok推理和托管搜索 | L2 | 明文/密文归属、无不应回放的输出状态 | `reasoning_profile` | 通过 | 通过 | 通过 | [P06-R01](evidence/P06-R01.md) | 硬 |
| WIRE-004 | [P06](phases/06-providers.md) | [TestFinishWaitsForTailUsageAndDone](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/openaichat/backend_test.go)、[TestNonOpenAIProfilesOmitPromptCacheOptionsAndSessionHeader](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/openairesponses/backend_oauth_test.go) | Chat/APIKey/网关、尾帧缺失 | L2 | 路径、缺省字段、Schema、计量和完成条件正确 | `gateway_fields` | 通过 | 通过 | 通过 | [P06-R01](evidence/P06-R01.md) | 硬 |
| NET-001 | [P06](phases/06-providers.md) | [TestParseRetryAfter](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/internal/providerhttp/retry_after_test.go)、[TestBackendRefreshesOAuthTokenOnceOn401](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/openairesponses/backend_oauth_test.go) | 限流、代理变化、断流、刷新失败 | L2 | 退避与取消正确，不无限刷新或转发凭据 | `network_fault` | 通过 | 通过 | 通过 | [P06-R01](evidence/P06-R01.md) | 硬 |
| MODEL-001 | [P06](phases/06-providers.md) | [TestResponsesSwitchChecksReplayedImagesBeforeCommit](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/chat_model_test.go) | 目录变更后切小窗口 | L2 | 拒绝时无错误出线，压缩与续答不污染前缀 | `model_switch` | 通过 | 通过 | 通过 | [P06-R01](evidence/P06-R01.md) | 硬 |

### P07 · 隔离工具与独立 Coding Agent（D2）

| ID | 阶段 | Go 锚点 | 输入或故障 | 层 | 必须满足 | 拟测 | Go | Rust | 差分 | 证据 | 级别 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| TOOL-001 | [P07](phases/07-tools-coding-agent.md) | [TestOAuthApplyPatchRunsAndReplaysInBoundWorkspace](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/openairesponses/backend_apply_patch_test.go) | 编码脚本两份临时仓库 | L1 | 文件字节、退出码、调用计数和结果回放一致 | `coding_diff` | 通过 | 通过 | 通过 | [P07-R01](evidence/P07-R01.md) | 硬 |
| TOOL-002 | [P07](phases/07-tools-coding-agent.md) | [TestApplyPatchSafeSymlink](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/tools/apply_patch_test.go)、[TestShellRunCapturesOutputAndExitCode](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/tools/shell_test.go) | 错路径、替换失败、超时取消 | L1 | 被拒绝操作不写入，进程树清理 | `file_reject` | 通过 | 通过 | 通过 | [P07-R01](evidence/P07-R01.md) | 硬 |
| MCP-001 | [P07](phases/07-tools-coding-agent.md) | [TestMCPProviderWire](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/harness/mcp_provider_test.go) | 大整数与无效Schema | L2 | 参数不被舍入，拒绝项不调用，错误可恢复 | `mcp_schema` | 通过 | 通过 | 通过 | [P07-R01](evidence/P07-R01.md) | 硬 |
| MEDIA-001 | [P07](phases/07-tools-coding-agent.md) | [TestInspectImageOnWireWithoutAutomation](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/harness/inspect_image_test.go) | 两图和下一次调用 | L2 | 顺序正确，临时图不二次注入 | `image_once` | 通过 | 通过 | 通过 | [P07-R01](evidence/P07-R01.md) | 硬 |
| TOOL-003 | [P07](phases/07-tools-coding-agent.md) | 补：[tools](https://github.com/arloor-dev/tuka/tree/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/tools)、[多轮脚本](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/scripts/harness_parity/fixtures/mixed_session_test.go) | 本地 Web 错误、连续多轮批次与后台回执 | L1 | 失败可诊断，工具回执保序，任务 ID 不等于成功 | `receipt_state` | 通过 | 通过 | 通过 | [P07-R01](evidence/P07-R01.md) | 硬 |

### P08 · 双向历史兼容与加密存储

| ID | 阶段 | Go 锚点 | 输入或故障 | 层 | 必须满足 | 拟测 | Go | Rust | 差分 | 证据 | 级别 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| DB-001 | [P08](phases/08-storage-compat.md) | [TestSQLiteBidirectionalFixture](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/adkbridge/compat_sqlite_test.go) | Go旧库、Rust新库、交替续写 | L3 | 签名/压缩范围/新增事件反向可读 | `round_trip` | 通过 | 通过 | 通过 | [P08-R01](evidence/P08-R01.md) | 硬 |
| DB-002 | [P08](phases/08-storage-compat.md) | [TestCipherSnapshot](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/localdb/open_test.go)、[TestKeyCustodyAndMissingFiles](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/localdb/open_test.go) | 明文/加密、错钥、第二写者 | L3 | 安全拒绝，无明文降级或双写 | `cipher_lock` | 通过 | 通过 | 通过 | [P08-R01](evidence/P08-R01.md) | 硬 |
| DB-003 | [P08](phases/08-storage-compat.md) | [TestInterruptedMigration](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/localdb/open_test.go)、[TestInconsistentCommitPreservesBackup](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/localdb/open_test.go) | 中断、磁盘错误与并发插入 | L3 | 源副本保全，覆盖窗冲突不落库 | `storage_fault` | 通过 | 通过 | 通过 | [P08-R01](evidence/P08-R01.md) | 硬 |

### P09 · 多会话运行时、后台与子代理

| ID | 阶段 | Go 锚点 | 输入或故障 | 层 | 必须满足 | 拟测 | Go | Rust | 差分 | 证据 | 级别 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| RUN-001 | [P09](phases/09-runtime-subagents.md) | [TestSessionRunQueueClients](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/session_runs_fixture_test.go)、[TestSessionRunCrashMatrix](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/session_runs_recovery_test.go)、[TestSessionRunRollbackAndVersionedDelete](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/session_runs_recovery_test.go) | 重复提交、重启、旧版本回滚 | L3 | 输入证据同事务，受理与执行分离，不重复 | `queue_recovery` | 通过 | 通过 | 通过 | [P09-R01](evidence/P09-R01.md) | 硬 |
| HITL-002 | [P09](phases/09-runtime-subagents.md) | [TestQuestionRecoveryProcessCrashes](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/questions_restart_test.go) | 各收答与提交点真实强停 | L3 | 重启工具计数正确，未知不重做 | `process_crash` | 通过 | 通过 | 通过 | [P09-R01](evidence/P09-R01.md) | 硬 |
| ASYNC-001 | [P09](phases/09-runtime-subagents.md) | [TestAsyncCrashRecovery](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/asynctask/recovery_test.go)、[TestNativeCodingDelegation](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/codingagent/subagent_test.go) | 编码任务、关能力、重启 | L3 | 后台不唤醒，父子ID和终态可恢复 | `coding_task` | 通过 | 通过 | 通过 | [P09-R01](evidence/P09-R01.md) | 硬 |
| SUB-001 | [P09](phases/09-runtime-subagents.md) | [TestDetectBrowserPrefersEdgeOverChrome](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/browseragent/browseragent_test.go)、[TestSubagentModelRoutingAndFallback](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/harness/subagent_models_test.go) | 假浏览器、主聊引导与子压缩 | L1 | 控制租约、模型路由、缓存及用量隔离 | `browser_scope` | 通过 | 通过 | 通过 | [P09-R01](evidence/P09-R01.md) | 硬 |
| SUB-002 | [P09](phases/09-runtime-subagents.md) | [TestValidateSubagentCLIArgs](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/computeragent/computeragent_test.go)、[TestNormalizeScreenshotArgs](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/computeragent/computeragent_test.go) | 假控制器与取消 | L1 | 调用参数、截图归属和清理正确 | `computer_scope` | 通过 | 通过 | 通过 | [P09-R01](evidence/P09-R01.md) | 硬 |
| SNAP-001 | [P09](phases/09-runtime-subagents.md) | [TestWorkspaceSnapshotFreezesPromptAndSkillsUntilCompactionOrRootChange](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/workspace/callbacks_test.go)、[TestFilesPersistenceIsolationAndRecovery](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/usermemory/service_test.go) | 工作区、记忆更新后重启 | L3 | 快照仅按约定刷新，作用域隔离 | `snapshot_scope` | 通过 | 通过 | 通过 | [P09-R01](evidence/P09-R01.md) | 硬 |
| WORK-001 | [P09](phases/09-runtime-subagents.md) | [TestWriteReadArtifactAndIndependentTodos](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/work/work_test.go)、[TestCompactedWorkReplay](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/adkbridge/compaction_test.go) | 分叉、压缩与回滚 | L3 | 文档版本可见性及Todo归属正确 | `work_view` | 通过 | 通过 | 通过 | [P09-R01](evidence/P09-R01.md) | 硬 |
| MEDIA-002 | [P09](phases/09-runtime-subagents.md) | [TestSessionRunStaleLeaseAndMissingMedia](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/session_runs_recovery_test.go) | 媒体缺失和租约过期 | L3 | 关联不串会话，不用失效数据重新执行 | `media_lease` | 通过 | 通过 | 通过 | [P09-R01](evidence/P09-R01.md) | 硬 |

### P10 · 候选 daemon 与双端契约（D3）

| ID | 阶段 | Go 锚点 | 输入或故障 | 层 | 必须满足 | 拟测 | Go | Rust | 差分 | 证据 | 级别 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| API-001 | [P10](phases/10-daemon-clients.md) | [TestSessionRunContract](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/sessionrun/contract_test.go)、[projection.go](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/projection.go) | 同端脚本、队列、侧聊、模型与历史 | L4 | 事件顺序、快照、版本、功能声明一致 | `client_projection` | 通过 | 通过 | 通过 | [P10-R01](evidence/P10-R01.md) | 硬 |
| API-002 | [P10](phases/10-daemon-clients.md) | [TestSessionRunStaleRemoteAndDowngrade](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/session_runs_recovery_test.go) | 拆包、断线、错实例、旧游标 | L4 | 只读重连，旧端兼容，未授权访问拒绝 | `stream_cursor` | 通过 | 通过 | 通过 | [P10-R01](evidence/P10-R01.md) | 硬 |
| API-003 | [P10](phases/10-daemon-clients.md) | [TestQuestionResumeParallelBridge](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/questions_bridge_test.go) | Desktop提问、重启后Android答复 | L4 | 两端对账一致，各自保留原渲染粒度 | `cross_client` | 通过 | 通过 | 通过 | [P10-R01](evidence/P10-R01.md) | 硬 |

### P11 · 渠道、运维、平台与性能

| ID | 阶段 | Go 锚点 | 输入或故障 | 层 | 必须满足 | 拟测 | Go | Rust | 差分 | 证据 | 级别 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| CH-001 | [P11](phases/11-channels-operations.md) | [TestSessionRunFeishuQueue](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/channels/feishu/session_runs_test.go) | 飞书路由、重传、问答恢复 | L4 | 只发原目标，不因未知回执重发 | `feishu_route` | 通过 | 通过 | 通过 | [P11-R01](evidence/P11-R01.md) | 硬 |
| CH-002 | [P11](phases/11-channels-operations.md) | [TestSessionRunWeixinBatch](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/channels/weixin/session_runs_test.go) | 微信分段图片与重复入站 | L4 | 顺序、去重、绑定和投递状态一致 | `weixin_route` | 通过 | 通过 | 通过 | [P11-R01](evidence/P11-R01.md) | 硬 |
| CH-003 | [P11](phases/11-channels-operations.md) | [TestSessionRunOccurrences](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/scheduletask/session_runs_test.go)、[TestSessionRunLateAndFailedSchedule](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/scheduletask/session_runs_test.go) | 时区边界、漏跑、重启 | L4 | 触发次数和任务归属一致 | `schedule_time` | 通过 | 通过 | 通过 | [P11-R01](evidence/P11-R01.md) | 硬 |
| OPS-001 | [P11](phases/11-channels-operations.md) | [TestAppShutdownWithOpenStreams](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/harness/shutdown_test.go)、[TestRemoteListenerTunnelAuthFailureAndStatusEventScope](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/harness/remote_listener_tunnel_test.go) | 启停、配对、远程隧道 | L4 | 作用域正确，停机释放资源 | `remote_scope` | 通过 | 通过 | 通过 | [P11-R01](evidence/P11-R01.md) | 硬 |
| OPS-002 | [P11](phases/11-channels-operations.md) | [TestRuntimeReuseAndSearchDependencies](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/harness/runtime_builder_test.go) | 配置热更失败、代理与目录切换 | L4 | 旧配置可用，模型和权限无串用 | `reload_failure` | 通过 | 通过 | 通过 | [P11-R01](evidence/P11-R01.md) | 硬 |
| OPS-003 | [P11](phases/11-channels-operations.md) | [TestUploadMediaMultipartPNG](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/media_test.go)、[TestMCPProviderWire](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/harness/mcp_provider_test.go) | 宿主媒体上传、MCP重连 | L4 | 能力、元数据和错误可见性正确 | `media_mcp` | 通过 | 通过 | 通过 | [P11-R01](evidence/P11-R01.md) | 硬 |
| TERM-001 | [P11](phases/11-channels-operations.md) | [TestPTYRoundTrip](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/terminal/pty_unix_test.go)、[TestTerminalShutdownDrainsHTTPBeforeCancel](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/harness/shutdown_test.go) | 终端断连、恢复、宿主退出 | L4 | 输入输出归属、清理与退出顺序一致 | `terminal_close` | 通过 | 通过 | 通过 | [P11-R01](evidence/P11-R01.md) | 硬 |
| OBS-001 | [P11](phases/11-channels-operations.md) | [TestMCPExportDropsContent](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/telemetry/mcp_test.go)、[TestSpanKindProcessorUsesCanonicalRunIdentityAttributesOnly](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/telemetry/spans_test.go) | 合成敏感标记与错误 | L4 | 只有允许字段，无正文、参数、鉴权和密钥 | `trace_filter` | 通过 | 通过 | 通过 | [P11-R01](evidence/P11-R01.md) | 硬 |
| PLAT-001 | [P11](phases/11-channels-operations.md) | 补：[bootstrap.go](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/harness/bootstrap.go) | 平台矩阵、无头与桌面托管 | L4 | 加密启动、依赖发现、停止与能力均可验证 | `native_start` | 通过 | 通过 | 通过 | [P11-R01](evidence/P11-R01.md) | 硬 |
| PERF-001 | [P11](phases/11-channels-operations.md) | [TestSessionRunProfile](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/session_runs_profile_test.go) | 等量脚本、冷/热和长稳 | L4 | 对事先冻结的噪声及预算判定 | `profile_budget` | 通过 | 通过 | 通过 | [P11-R01](evidence/P11-R01.md) | 硬 |

### P12 · 切换评审与逆向演练（D4）

| ID | 阶段 | Go 锚点 | 输入或故障 | 层 | 必须满足 | 拟测 | Go | Rust | 差分 | 证据 | 级别 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| CUT-001 | [P12](phases/12-cutover-decision.md) | 补：[bootstrap.go](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/harness/bootstrap.go) | 更换基准或漏测平台 | L4 | 过期证据和未跑项不能放行 | `gate_review` | 通过 | 通过 | 通过 | [P12-R01](evidence/P12-R01.md) | 门 |
| CUT-002 | [P12](phases/12-cutover-decision.md) | [TestSQLiteBidirectionalFixture](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/adkbridge/compat_sqlite_test.go) | 模拟切换与持续新增后回退 | L3 | 队列、附件、工具和外发新增事实全保留 | `reverse_drill` | 通过 | 通过 | 通过 | [P12-R01](evidence/P12-R01.md) | 门 |

## 证据边界

- [P01](evidence/P01-R01.md) 固定可重复导出的 13 组轨迹。后续宿主测试逐项核对断言，完整请求、编码样本和历史按组比较。不能从 13 个种子推断后续 66 项全部有完整序列化轨迹。
- [P02–P05](evidence/P05-R01.md) 覆盖内存控制、历史、预算、写屏障和压缩。API-002 复验游标，HITL-002 复验进程中断。新编排有[独立断言](evidence/P05A-R01.md)，既有后台行为另走原版差分。
- [P06–P07](evidence/P06-R01.md) 对照本地 HTTPS、代理、模型选择和[工具效果](evidence/P07-R01.md)。[P08–P09](evidence/P08-R01.md) 以持久化和[进程强停](evidence/P09-R01.md)补齐反向增量及手工核对边界。
- [P10](evidence/P10-R01.md) 和 [P11](evidence/P11-R01.md) 区分真实客户端、控制器、模拟渠道和原生平台。Windows 和 Linux x64 的[原生复验](evidence/P11-x64.txt)使用与仿真相同的程序。见 [P12](evidence/P12-R01.md) 的真实 gate 结果和复审条件。

<a id="commands"></a>

## 运行手册

以下从仓库根执行，属 P01 以后。确认所选 Go 快照原生依赖已备好；使用临时数据和测试目录，清除 live 选择及真实凭据来源，禁用真实服务，不能继承指向真实库的 `TUKA_COMPAT_DB`、`TUKA_COMPAT_MODE`。macOS 可用 `TMPDIR=/private/tmp`。用 `-v` 或 `-json` 核对命中测试名、数量与跳过情况；退出码为零但目标未跑不能算通过。

```sh
(cd daemon && go test -gcflags="all=-N -l" -count=1 -v ./internal/model/adkbridge ./internal/api -run '^Test(StreamRetryRetractsPreviewEndToEnd|ResponsesEmptyContinuation|DoubaoSearchContinuation|FullRewriteCacheSafeForkMatchesMainPrefixAndHostedTools|SQLiteBidirectionalFixture)$')
(cd daemon && go test -gcflags="all=-N -l" -count=1 -v ./internal/model/provider/... -run '^Test(OpenAIOAuthProfileWireCompatibility|OAuthMixedToolResultReplay|SignedPartBoundariesSurviveStreamReplay|ResponsesRequestDecodingAndStatelessReplay|EncryptedOnlyReasoningReplayOmitsOutputStatus)$')
(cd daemon && go test -gcflags="all=-N -l" -count=1 -v ./internal/api ./internal/hitl ./internal/sessionrun ./internal/asynctask ./internal/codingagent -run '^Test(QuestionRecoveryProcessCrashes|QuestionResumeParallelBridge|SessionRunContract|SessionRunCrashMatrix|NativeCodingDelegation|AsyncCrashRecovery)$')
(cd daemon/adkcontextcompact && go test -gcflags="all=-N -l" -count=1 ./...)
(cd daemon && go test -gcflags="all=-N -l" -race -count=1 ./internal/sessionrun ./internal/api ./internal/hitl -run 'SessionRun|QuestionRecovery')
(cd daemon && go test -gcflags="all=-N -l" -count=1 ./...)
(cd crates/tuka-harness && cargo test --locked --workspace)
```

不同包可能有同名测试，以矩阵链接的包路径为准。Windows 用 [构建驱动](../../../scripts/build-tukad.py) 保留 `CGO_ENABLED=1`、锁定的 Zig 与测试 gcflags，例如 `python scripts/build-tukad.py test --target windows-amd64 -- ./internal/sessionrun -run '^TestSessionRunContract$' -count=1`。`daemon/adkcontextcompact` 是独立模块，不由父级 `./...` 覆盖。

常规案例使用两个入口。`python3 scripts/harness-parity.py compare --suite <phase> --case <ID>` 仅用于 `oracle=go` 对照；`python3 scripts/harness-parity.py check --suite <phase> --case <ID>` 用于 `oracle=spec` 新能力。后者必须检查预期不变量、实际轨迹、终止条件及定向反例，缺一项或误用入口均失败。按阶段表中每行调用，不仅跑各页示例。比较模式只读，基线导出独立，变异样本写临时目录。缺少脚本、预期、实际、平台证据或子样本时保持未运行或阻塞，不自动生成通过记录。报告放 `crates/tuka-harness/docs/evidence/Pxx-Rnn.md`，原始大文件只放本 crate 的 `target/`。`Go/Rust/差分` 各自记录通过、失败、未运行、跳过及原因；评审项的对应列引用实际清单和评审报告。

<a id="platforms"></a>

## 客户端与性能

- [Desktop 分级规范](../../../desktop/references/desktop-app-testing.md)：`python3 scripts/test-desktop.py smoke` 和 `python3 scripts/test-desktop.py regression`。macOS UI/性能只用 `ssh macmini` 并由 `caffeinate -diu` 保持唤醒；Windows 用 `ssh windows` 的交互桌面。正式验收前确认候选二进制和客户端版本配对；离线 UI、dry-run 和本机脚本自测均不能替代联调。
- [Android 测试规范](../../../android/references/android-app-testing.md)：`(cd android && bash gradlew testProdDebugUnitTest assembleProdDebugAndroidTest)`，再在隔离设备执行测试。按[问答跨端步骤](../../../docs/hitl-question-recovery.md)验证同实例跨重启，不改变用户实际目标或绑定。
- [队列测量](../../../docs/session-run-controller.md)：`(cd daemon && TUKA_RUN_PROFILE=1 go test -gcflags="all=-N -l" -count=1 -v ./internal/api -run '^TestSessionRunProfile$')` 只提供单项观测。性能比较另用相同优化等级的候选和 Go 构建，不拿禁优化 Go 单测和 Rust release 比。按 Q06 冻结条件后成对记录中位数、尾延迟和资源曲线。
