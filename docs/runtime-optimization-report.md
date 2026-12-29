# Agent Runtime 优化验收

2026-12-29，以 `125c7e245465` 为基线，对照实施 P1–P3 十个工作包后的工作区。以下数字来自本机合成基准，不代表模型响应或整轮会话提速。

## 性能结论

- **长历史投递**：10,000 条历史、128 个未确认任务，投递 p95 从 229.88 降至 30.54 µs（−86.7%），其中累计持锁从 229.73 降至 9.44 µs（−95.9%）。保留已提交事件的位置索引和按任务锚点读取回执；只把完整历史扫描搬到锁外没有降低总耗时。
- **历史投影**：10,000 条混合工具历史，投影 p95 从 2.340 降至 1.018 ms（−56.5%）。保留临时历史的原地回放。投递和投影在轮换次序复测中分别下降 86.2% 和 57.9%。
- **并发写入**：没有稳定的整体提速。64 B 摘要、16 名写者与领取者竞争时，扩大到每轮 2,400 批后，序列化 p95 仍增加 8.0%，写者持锁 p95 增加 1.4%，吞吐中位数增加 0.2%。不排除小幅回退；放弃复用 1 MiB 缓冲区，保留锁内修订号比较和同步持久化。

[复测命令](#性能复测) · [指标汇总](benchmarks/runtime-125c7e2.csv) · [逐轮记录](benchmarks/runtime-125c7e2-rounds.csv) · [候选实现对照](benchmarks/runtime-125c7e2-stages.csv)

## 行为与边界

| 工作包 | 原职责与现在的入口 | 验收证据 | 保留的限制 |
| --- | --- | --- | --- |
| P1.1 恢复与调度 | 原先 Session 和 Queue 都解释结果。[恢复事实](../crates/tuka-runtime/src/session/recovery.rs)统一处理未知效果、待答、结束和继续生成。[Queue](../crates/tuka-store/src/queue.rs)在原事务内验证前驱，用[状态转换](../crates/tuka-store/src/queue/transition.rs)设置门禁。[操作](../crates/tuka-store/src/queue/actions.rs)和[旧记录接管](../crates/tuka-store/src/queue/handoff.rs)复用转换。 | [恢复矩阵](../crates/tuka-runtime/tests/recovery_matrix.rs)与[两种存储](../crates/tuka-store/tests/store.rs)覆盖问题与中断混排、部分答复、错误前驱、事务失败、重试和回滚。 | 未知外部效果仍需人工核实。提前答案必须等 Results 屏障。 |
| P1.2 模型循环 | [drive](../crates/tuka-runtime/src/agent.rs)保留 Engine 推进、提交和报告。[接纳](../crates/tuka-runtime/src/agent/admission.rs)、[重进](../crates/tuka-runtime/src/agent/recovery.rs)、[生成](../crates/tuka-runtime/src/agent/generation.rs)和[批次](../crates/tuka-runtime/src/agent/batch.rs)分别管理预检、用量、重试和调用顺序。 | [生命周期](../crates/tuka-runtime/tests/lifecycle.rs)与恢复矩阵验证拒绝、工具 panic、无结果时禁止确认、模型切换失败无残留输入、预览重置与提交顺序。 | 已启动的外部工具可能产生副作用，取消不能撤销写入。 |
| P1.3 任务契约 | [task_contract](../crates/tuka-store/src/task_contract.rs)统一存档名、子代理映射和元数据读写。[状态](../crates/tuka-agent/src/tasks/state.rs)、[桌面任务](../crates/tuka-store/src/desktop/tasks.rs)、[兼容写入](../crates/tuka-store/src/legacy/interchange.rs)和[分叉复制](../crates/tuka-store/src/desktop/bridge.rs)共用契约。 | [投递测试](../crates/tuka-agent/src/tasks/tests/delivery_cases.rs)核对竞争领取、模型锚点、复用调用 ID、提前完成和未确认重开。公开库测试核对四种工具指纹、子代理索引、未知字段和通知归属。 | 显式领取以 Results 提交为准，自动投递以承载上下文的模型事件提交为准。旧记录缺字段时不推断成功。 |
| P2.1 任务生命周期 | 从 [Tasks](../crates/tuka-agent/src/tasks.rs) 拆出 [Book](../crates/tuka-agent/src/tasks/book.rs)、[执行器](../crates/tuka-agent/src/tasks/executor.rs)、[子会话](../crates/tuka-agent/src/tasks/child.rs)、[Shell](../crates/tuka-agent/src/tasks/shell.rs)、[工具](../crates/tuka-agent/src/tasks/tools.rs)与[投影](../crates/tuka-agent/src/tasks/projection.rs)。仅 Book 直接取得内部锁。 | [并行与重绑](../crates/tuka-agent/src/tasks/tests/workers.rs)、[合成控制器](../crates/tuka-agent/tests/control_children.rs)和 HTTP 夹具验证单停、同级继续、撤权、临时截图、旧日志和写入冲突。 | 在途任务保留启动时的配置。子会话只隔离上下文，仍在同一进程中。 |
| P2.2 宿主 | 原来的 Host 与 Worker 共同持有调度细节。现在每个所有者有独立[协调器](../crates/tukad-rs/src/run/coordinator.rs)、[Slot](../crates/tukad-rs/src/run/slot.rs)和[事件流](../crates/tukad-rs/src/run/events.rs)。[绑定](../crates/tukad-rs/src/run/binding.rs)和[输入接纳](../crates/tukad-rs/src/run/turn.rs)只用明确传入的资源。[Worker](../crates/tukad-rs/src/worker.rs)负责宿主适配。 | [同名会话](../crates/tukad-rs/src/channels/feishu/mod.rs)、[连续两轮与饱和容量](../crates/tukad-rs/src/idle.rs)、[HTTP/SSE](../crates/tukad-rs/tests/http.rs)覆盖取消、结束通知先于下轮、重连、闲时摘要失效、任务表复用、关闭回收。 | 共享 16 个执行名额。渠道走本地模拟和存储故障注入，未调用真实聊天服务。 |
| P2.3 会话职责 | 从 [Session](../crates/tuka-runtime/src/session.rs) 分离[校验](../crates/tuka-runtime/src/session/validation.rs)、[推进](../crates/tuka-runtime/src/session/recovery.rs)、[历史投影](../crates/tuka-runtime/src/session/projection.rs)和[压缩边界](../crates/tuka-runtime/src/session/checkpoint.rs)。[摘要规划](../crates/tuka-runtime/src/agent/summary.rs)沿用原模板和预算。 | [逐前缀对照](../crates/tuka-runtime/src/session/tests.rs)比较实时追加、序列化重开和物理扫描。覆盖引导、核实、待答、压缩、分叉及相同修订号换事件。旧窗口另有 [Store 投影夹具](../crates/tuka-store/src/legacy/projection.rs)。 | 位置索引仅属于本次打开的 Session。恢复依然校验完整日志。 |
| P3.1 交互优先级 | [Registry](../crates/tuka-runtime/src/tools.rs)新增本地调度属性。[问题工具](../crates/tuka-tools/src/questions.rs)显式注册优先派发，批次无需比较工具名。 | 普通同名工具、其他名称的优先工具、问题位于首中尾和中断缺口的测试通过。声明指纹与基线匹配。 | 旧记录仍按协议检查 `ask_user`。优先调度本身不会触发等待。 |
| P3.2 回放能力 | [Route](../crates/tuka-runtime/src/contract.rs)从 `signed_parts` 选择 [ReplayPolicy](../crates/tuka-harness/src/message.rs)。[原生适配器](../crates/tuka-provider/src/gemini.rs)与[旧参数](../crates/tuka-store/src/legacy/content.rs)共用空参数处理。 | [回放矩阵](../crates/tuka-harness/tests/replay.rs)和[第二次请求](../crates/tuka-provider/src/stream.rs)核对相同模型不同连接、重复 ID、孤立回执、签名、加密项、原始参数和 OAuth 缓存身份。 | 只验证本地编解码与模拟上游。原布尔回放入口保留，仓库内部 `gemini_args` 已迁移到 `message::args_or_empty`。 |
| P3.3 旧数据 | [旧等待](../crates/tuka-store/src/legacy/handoff.rs)、[冻结上下文](../crates/tuka-store/src/legacy.rs)和[历史任务视图](../crates/tuka-store/src/desktop/tasks/history.rs)解释旧记录。[接管](../crates/tuka-agent/src/tasks/saved.rs)按已核对视图恢复。 | [公开表夹具](../crates/tuka-store/tests/desktop.rs)覆盖续写、回滚、旧确认卡、缺失证据、任务过期及两种渠道发送中断后连续重开。 | 对缺失或矛盾的私有证据保守处理。未迁移生产数据库。 |
| P3.4 性能 | 原先在 Book 锁内遍历全部历史，回放还会复制完整临时投影。现由[投递扫描](../crates/tuka-agent/src/tasks/delivery/timeline.rs)在锁外读取候选记录，[最终选择](../crates/tuka-agent/src/tasks/delivery.rs)在锁内核对实时任务。临时历史移交给 `replay_owned`。 | [慢速参照](../crates/tuka-agent/src/tasks/delivery/reference.rs)与优化路径做 1,280 次固定种子差分。合成基准和取舍见下文。 | 事件位置占用随会话增长。投递仍需检查有关的结果和上下文。没有跨会话缓存或持久化索引。 |

## 回归与协议

| 运行范围 | 原版 Debug 通过 | Debug 通过 | Release 通过 |
| --- | ---: | ---: | ---: |
| Rust 工作区 | 114 | 143 | 143 |
| 独立 `tuka-harness` | 44 | 47 | 47 |
| 合计 | 158 | 190 | 190 |

常规测试没有失败。工作区默认忽略 4 项 `runtime_perf_` 基准，全部在 release 下单独执行。独立 harness 没有忽略项。数字按每次全量运行统计，不累计重复轮次。测试使用临时目录、本地回环模拟服务与合成控制器，未操作实际浏览器、移动设备或原生桌面。未进行真实模型、真实 IM、Windows 或跨平台 UI 验收。

- **并发与归属**  同批写入使用 8 方屏障，首个调用等待第 9 个调用补位，按原序提交。跨会话 HTTP 测试用文件和输出计数确认首个会话的多个命令已启动，验证第二个会话先完成，再定向取消第一个。两个 Coding 工作者同时挂起，重绑后取消其中一个，另一个提交到自己的子会话。Browser 与 Computer 的前台调用互等，后台调用与父模型三方会合。数据库测试在写事务未提交时同时保持两个独立只读快照，再比较提交前后的新读者。
- **通知与接收**  两个所有者在相同会话 ID 下分别拥有队列、取消信号和广播。普通输入在取得共享容量后才领取，饱和时仍可编辑。已预约运行先注册取消。结束时依次结算、写入 Tape 终帧、发布变更与问题通知，再发布 `run_finished`。授权与外发失败均以持久证据为准。
- **模型与工具**  主代理与三类子代理的声明和顺序使用基线 SHA-256 断言。覆盖[交互](../crates/tuka-agent/tests/interactive.rs)、[编码](../crates/tuka-agent/tests/tasks.rs)和[两类控制器](../crates/tuka-agent/tests/control_children.rs)的固定配置。二次请求检查开发者消息位置、`session_id`、调用 ID、原始参数文本、函数输出以及同连接的私有回放。调用重试不会再次消费任务。临时图片最多两张，失败后可重试，成功提交后从下一请求移除。
- **客户端字段**  核对 [Desktop](../desktop/src/ui/app_shell.rs)、[通知](../desktop/src/notifications.rs)、[Android 事件读取](../android/app/src/main/java/com/arloor/tuka/core/agent/AgentRepository.kt)与[状态处理](../android/app/src/main/java/com/arloor/tuka/feature/agent/AgentViewModel.kt)。运行通知保留 `sessionId/runId/bootId/historyEpoch/revision/source/status` 及按条件出现的错误、父会话等字段。问题保留 `question` 嵌套卡片和原有平铺字段。异步任务仍用 `payload.task`，前台 Shell 保留 `invocationId/callId/stdoutBytes/stderrBytes`。两端渲染粒度保持原状。
- **依赖与数据格式**  Cargo 清单和锁文件、提示词、工具声明资源、SQL 表定义、存档版本及客户端代码均未修改。harness 仍为纯逻辑，Runtime 没有引入具体 Provider 或 Store。模型事件持久化失败会阻止工具派发，结果写入不明确时会话必须重新打开。主工作区和独立 harness 的格式、编译、差异检查见下文。
- **进程重启对照**  从基线归档和工作区分别构建 release `tukad`。在现有 `local_daemon_parks_and_resumes_after_restart` 测试的临时副本中切换两次启动使用的二进制，覆盖旧→旧、旧→新、新→旧、新→新。每组使用独立的临时 SQLCipher 数据库，在问题处停止进程，保留原会话，另建一条只有模型事件、没有工具回执的记录。验证原会话回答、排队、手动压缩和第二条会话人工核实后续跑。
- **样本比对**  初次并行运行中，随机工作目录使预算相差 1–2。手动压缩与核实续跑的订阅时机也会改变游标帧数。改用相同路径，每组重建临时库，模拟上游在这两个请求中等到客户端收到实时游标再返回。保留每一帧、字段缺失与空值、数组顺序，用一一对应的标识映射保留 UUID 引用关系，归一化时间及路径。逐个检查会话、用户、应用、模型、Agent 推算的缓存键。最终四种组合连续执行 10 轮，40 次重启对照全部通过。开场流、游标重放、重启重置、问答通知、历史与 Markdown 导出、压缩预算及核实续跑、每组 6 个出线请求均相符。完成后再次读取压缩流，除仅在实时连接出现的游标外，会话、事件与终帧逐字节相同。
- **重复运行**  并行启动生命周期、恢复矩阵、任务、控制器、Store、桌面公开表、HTTP 和 Agent、Store、守护进程的库测试，共 10 个目标。每个目标连跑 5 次，最终一组 95 × 5 项全部通过。性能测量与重复回归分时运行。

## 基准方法

在 Apple M6、macOS 27.3、`aarch64-apple-darwin`、Rust 和 Cargo 1.101.0 上使用相同的锁文件及默认 release 配置。基线通过 `git archive 125c7e245465` 在临时目录展开，添加同等的测试夹具和测量点，使用旧版投递、回放和持久化实现。没有对用户库做压力测试。测试只输出计数和耗时。

[全部指标与离散范围](benchmarks/runtime-125c7e2.csv) 按场景、指标、单位列出单轮样本数和重复轮数。每轮先预热 3 次。每组先计算本轮的 p50 和 p95（最近秩），再取各轮中位数，并给出各轮 p95 的最小值和最大值。百分比为相对基线的变化，基线为零时留空。耗时和字节越小越好，吞吐看每秒写入次数的 p50。不同阶段的分位数不能直接相加。

- [投递基准](../crates/tuka-agent/src/tasks/tests/benchmarks.rs)与[历史基准](../crates/tuka-runtime/tests/support/runtime_perf.rs)各场景每轮采集 30 次。历史用内存 Journal，100 / 1,000 / 10,000 分别表示合成历史规模，另加当前输入或摘要。任务按多轮创建，16 个一批。投递耗时包括两次读锁之间的只读计算，持锁指标累计两段实际占用。编码独立使用已准备的请求。
- 任务写入使用临时 SQLite、实际 `Store::put`、64 B 或 16 KiB 的报告摘要，1 / 8 / 16 路写者和一个列表读取者同一屏障起跑。多写者中的一个提交取消，其余写入 Coding 报告。`persistence` 在写完后领取并确认，`overlap` 增加一个同时领取并确认此前终态任务的线程。每轮 120 批，写者样本为批数乘以写者数。读、领取、吞吐各批一次。领取的锁内时间和序列化字节累计两次写入。
- 主对照两组各 5 轮，交换新旧执行顺序，共 10 轮。固定创建顺序为写者、读者、领取者。复测 `rotated/` 两组各 6 轮，在每个写入批次中轮换线程创建次序，使各角色都有机会最后到达屏障。所有参与者同时放行。每次只运行一个基准进程，测试内部的并发度保持原值。`peak/` 使用 macOS `/usr/bin/time -l`，每进程一次，报告多轮峰值中位数和范围。

## 对照结果

### 投递

| 10,000 条历史 | 原 p50 → 现 p50（µs） | 原 p95 → 现 p95（µs） | p95 变化 |
| --- | ---: | ---: | ---: |
| 无任务 | 0.125 → 0.125 | 0.125 → 0.125 | 0% |
| 16 个任务 | 160.79 → 8.92 | 167.90 → 9.10 | −94.6% |
| 128 个任务 | 220.96 → 29.83 | 229.88 → 30.54 | −86.7% |
| 同上，仅持锁 | 220.81 → 9.25 | 229.73 → 9.44 | −95.9% |
| 已确认 128 个任务 | 219.19 → 33.58 | 228.00 → 34.88 | −84.7% |
| 压缩后 128 个任务 | 220.88 → 29.96 | 229.31 → 30.42 | −86.7% |
| 导入 128 个任务 | 307.25 → 29.85 | 320.79 → 30.56 | −90.5% |
| 分叉隔离 | 17.50 → 4.13 | 18.08 → 4.25 | −76.5% |

128 个任务的未确认场景，旧版每次扫描 10,001 个事件，新版访问 8 个有关记录，均解析 128 个启动回执。总耗时 p95 的各轮范围从 225.33–238.75 µs 降至 30.13–36.83 µs。轮换复测下降 86.2%。16 个任务的完整请求编码 p95 从 4.618 ms 到 4.767 ms（+3.2%），复测 +0.8%。投递只占请求准备的一部分，模型服务和网络耗时未测。

### 历史

| 10,000 条历史 | 原 p50 → 现 p50（ms） | 原 p95 → 现 p95（ms） | p95 变化 |
| --- | ---: | ---: | ---: |
| 纯文本投影 | 1.042 → 0.359 | 1.379 → 0.532 | −61.4% |
| 混合工具投影 | 1.902 → 0.818 | 2.340 → 1.018 | −56.5% |
| 签名投影 | 2.152 → 0.943 | 2.664 → 1.200 | −54.9% |
| 跨连接投影 | 2.214 → 0.988 | 2.698 → 1.327 | −50.8% |
| 图片引用投影 | 1.192 → 0.432 | 1.561 → 0.619 | −60.3% |
| 摘要后投影 | 0.185 → 0.064 | 0.195 → 0.069 | −64.5% |
| 混合工具单独回放 | 1.009 → 0.289 | 1.156 → 0.301 | −74.0% |
| 混合工具重开 | 2.875 → 2.480 | 2.942 → 2.562 | −12.9% |

混合工具投影 p95 的各轮范围为 2.198–3.306 ms 和 0.932–1.913 ms，轮换复测下降 57.9%。在单独回放已经对齐的临时消息时，按输出中仍存在的文本、调用、回执、媒体引用和私有回放缓冲区指针统计，复制的有效载荷由 5,250,000 B 降为 0 B。统计排除容器、分配器和构造输入的开销，整条请求路径仍需物化历史。投影已经包含回放，单独计时只用于归因。

历史与重开基准进程的峰值 RSS 中位数由 373.1 MiB 降到 124.9 MiB，任务基准进程由 146.1 MiB 降到 104.2 MiB。数值包含夹具和测量本身，无法据此推断日常守护进程常驻内存。

### 任务写入与争用

16 KiB 摘要、16 个写者的主对照中，写者持锁 p95 为 1.461 → 1.444 ms，序列化 0.184 → 0.183 ms，数据库写事务 1.296 → 1.278 ms，吞吐中位数 1,629 → 1,637 次/秒。写完再领取并确认的 p95 为 2.541 → 2.493 ms。总成本主要来自事务，保持原来的锁、修订号比较、失败关闭和通知协议。

发现两处需要复测的长尾。固定线程创建顺序时，与写者同时起跑的领取和确认 p95 增加 29.9%，各轮范围从 0.90–5.26 ms 到 1.28–5.96 ms，累计序列化字节的 p95 也从 721,548 B 变成 820,531 B。写完再领取的场景中，并发列表读取 p95 增加 28.4%。领取线程越晚取得锁，已完成的报告越多，持久化的整份快照越大。以下同一列内比较两个版本。轮换顺序改变了竞争分布，不能把不同列的绝对时间当作优化收益。

| 16 KiB × 16，p95（ms） | 固定次序，旧 → 新 | 轮换次序，旧 → 新 |
| --- | ---: | ---: |
| 同时领取和确认 | 3.274 → 4.253 | 13.327 → 13.317 |
| 同时领取时的列表读取 | 7.238 → 7.519 | 12.566 → 12.292 |
| 同时领取时的写者持锁 | 1.511 → 1.504 | 1.634 → 1.632 |
| 写完再领取时的并发列表读取 | 1.895 → 2.433 | 10.815 → 10.719 |

轮换次序后，同时领取的序列化字节 p95 两边均为 1,514,851 B，等待锁 p95 为 11.130 → 11.057 ms，持锁 p95 为 2.693 → 2.648 ms。原先的大幅上升未稳定复现，争用下整表写入仍是风险。

**加大样本后的限制。** 选出 5 组波动较大的场景，每轮 1,200 批，再做 12 轮（`extended/`）。64 B 报告、写完再领取时，1 / 8 / 16 路写者持锁 p95 分别变化 −0.5% / −0.6% / −1.2%。其中另两项出现更大的偏差，继续扩至每轮 2,400 批、12 轮（`sizecheck/`）。

- **一名写者与一个领取者竞争，16 KiB 报告。** 每轮 1,200 批时领取和确认 p95 为 324.94 → 355.60 µs（+9.4%）。2,400 批时为 356.58 → 364.83 µs（+2.3%），但 p50 从 97.50 变为 251.56 µs。写者先完成时，领取和确认都需写入更大的快照，轮内两种顺序占比接近一半，p50 容易落入不同组。按两次合计写入字节分组，保留所有并发和原始未分组结果。
- **16 名写者与一个领取者竞争，64 B 报告。** 序列化是仍有疑点的子步骤。它的 p95 在 1,200 批时增加 5.6%，2,400 批时从 15.13 增至 16.33 µs（+8.0%），各轮范围 14.50–23.46 和 14.38–23.38 µs。12 对中有 6 对超过 5%。整个写者持锁 p95 增加 1.4%，列表读取增加 0.9%，领取和确认增加 0.7%，吞吐中位数增加 0.2%。保留原序列化和写入实现，未将该子步骤判为性能改善，尚不能排除小幅回退。

| 16 KiB 单写者，按两次领取写入量分组 | 旧 / 新样本数 | 旧 → 新 p50（µs） | 旧 → 新 p95（µs） |
| --- | ---: | ---: | ---: |
| 写者后完成，5,159 B | 15,287 / 14,358 | 79.02 → 79.31 | 96.71 → 97.98 |
| 写者先完成，104,297 B | 13,498 / 14,425 | 278.71 → 279.46 | 399.33 → 397.33 |

写者在两次写入之间完成的情况仅 15 / 17 次，单轮不足 30 个样本，保留在总体内，不单列分位数。按字节分组只用于诊断这两个主峰，样本数随竞争变化。[19,040 条逐轮记录](benchmarks/runtime-125c7e2-rounds.csv)包含这两组结果。[汇总表](benchmarks/runtime-125c7e2.csv)仅收录 855 项固定样本数的指标。

## 性能改动取舍

以主要路径 p95、复制字节或持锁时间稳定改善约 20% 为采用依据。其他关键路径波动超过 5% 时先检查数据量、复测和离散范围。[候选实现的 90 条记录](benchmarks/runtime-125c7e2-stages.csv)每组有三轮，只在同一 `phase` 内比较，不能将百分比逐项相加。中间实现未全部保留在 Git，数据仅供核对取舍，复测脚本不重建这些版本。

表中 `variant` 的含义：`pre` 为原版，`restorebase` 为补齐计时点的原版，`structure` 只拆分职责。`owned` 在回放实验中移交临时历史，在写入实验中还复用了序列化缓冲区。`scan`、`index`、`anchored`、`selected` 依次对应锁外扫描、位置索引、创建者锚点和选择性解析。

| 尝试 | 观测 | 决定 |
| --- | --- | --- |
| 只把历史扫描搬出 Book 锁 | 10,000 条历史、128 个任务时，持锁约降 96%，整体 p95 却从 236.1 到 251.8 µs | 放弃单独全扫。保留锁外读取和锁内复核，与位置索引配合。 |
| 使用已提交事件位置 | 同规模 p95 从 222.5 到 64.4 µs，持锁从 222.3 到 7.1 µs | 采用。索引随 Session 的校验与接纳维护。重开、导入、分叉和回滚时从对应历史建立，无需猜测不同历史是否连续。 |
| 按创建者过滤并借用启动字段 | 全部批次都是创建者时，筛选自身没有稳定收益。无关大回执夹具中跳过 16 个 64 KiB 的输出。选择性解析使同规模 p95 从 69.2 到 31.3 µs | 采用。仍按锚点、调用、run、工具和任务 ID 复核，显式领取单独检查。重复键、缺字段与错误类型按原兼容规则处理。 |
| 复用 1 MiB 序列化缓冲区 | 16 KiB × 16 写者，序列化 p95 为 182.8 → 181.8 µs，持锁 1.439 → 1.465 ms，吞吐中位数 1,628 → 1,626 次/秒 | 放弃。没有移出写事务、改为异步合并或改变通知次数。没有充分证据说明跳过一次写入不会改变 revision 和订阅语义。 |
| 把临时历史所有权交给回放 | 10,000 条混合历史，基线、只调整结构、复用临时投影的 p95 依次为 2.443、2.490、1.642 ms | 采用。先校验并按连接过滤，确认没有配对编辑才复用。需要编辑时继续走完整路径。没有缓存历史正文、活动输入或媒体字节。 |

## 性能复测

在仓库根目录用 Python 3.9+ 执行[复测脚本](../scripts/runtime-bench/bench.py)，不依赖第三方 Python 包。`verify` 不编译 Rust，从逐轮分位数重算汇总，检查按字节分组及候选实验的轮次完整性。它不能从单次采样重新估计分位数。

```bash
python3 scripts/runtime-bench/bench.py verify
```

`compare` 需要本地 Git 历史包含 `125c7e245465f4b324e27253b3b3c6321411e45c`，并能用 Cargo 构建两个版本。脚本用 `git archive` 展开基线，只在临时目录应用[基线测试和计时补丁](../scripts/runtime-bench/baseline.patch)，不切换分支或修改索引。基线和当前工作区并行构建 Release 测试，使用独立构建目录。每轮分别运行两个版本的四项基准，逐轮交换先后顺序。默认 3 轮，快速检查可用 2 轮；正式复测按下表配置，避免同时运行其他负载。

```bash
out=$(mktemp -d)
python3 scripts/runtime-bench/bench.py compare "$out/quick" --rounds 2
```

| 存档场景前缀 | `compare` 参数（输出目录之后） | 写入场景环境变量（放在 `python3` 之前） |
| --- | --- | --- |
| 无，主对照 | `--rounds 10 --fixed-order` | 默认 120 批 |
| `rotated/` | `--rounds 12` | 默认 120 批 |
| `extended/` | `--rounds 12` | `TUKA_PERF_BATCHES=1200 TUKA_PERF_CASES=persistence/64/1,persistence/64/8,persistence/64/16,overlap/64/16,overlap/16384/1` |
| `sizecheck/` | `--rounds 12` | `TUKA_PERF_BATCHES=2400 TUKA_PERF_CASES=overlap/64/16,overlap/16384/1` |

每次指定一个不存在的输出目录，生成 `rounds.csv` 和 `summary.csv`，不覆盖存档。新结果使用原始场景名，不附加表中前缀。脚本以 `--fixed-order` 控制线程创建次序，默认轮换。`TUKA_PERF_BATCHES` 最少 30 批，`TUKA_PERF_CASES` 仅筛选写入场景；比较后两组时只取相应写入指标。macOS 额外用 `/usr/bin/time -l` 采集测试进程峰值，其他平台不生成 `peak/`。跨机器或工具链应比较同一次运行中的新旧差异，而非要求绝对耗时一致。

## 回归与单版本复验

从仓库根目录执行。主工作区与独立 harness 的格式检查、全部目标编译、Debug 与 Release 测试以及 `git diff --check` 均通过。两边的 Clippy 运行成功，主工作区尚有 8 条既有警告，涉及宿主、工具、调度、渠道、输出和路由，独立 harness 无警告。本次未顺带改写无关代码。

```bash
cargo fmt --manifest-path crates/Cargo.toml --all -- --check
cargo fmt --manifest-path crates/tuka-harness/Cargo.toml -- --check
cargo check --locked --manifest-path crates/Cargo.toml --workspace --all-targets
cargo check --locked --manifest-path crates/tuka-harness/Cargo.toml --all-targets
cargo test --locked --manifest-path crates/Cargo.toml --workspace
cargo test --locked --manifest-path crates/tuka-harness/Cargo.toml
cargo test --release --locked --manifest-path crates/Cargo.toml --workspace
cargo test --release --locked --manifest-path crates/tuka-harness/Cargo.toml
cargo clippy --locked --manifest-path crates/Cargo.toml --workspace --all-targets
cargo clippy --locked --manifest-path crates/tuka-harness/Cargo.toml --all-targets
git diff --check
```

以下命令每次运行一轮。仅为避免不同基准互相干扰，将测试框架内的基准用例分开运行。内部工具、读写和领取仍并发执行。第一条使用默认轮换顺序，第二条复现原始固定线程创建次序。

```bash
cargo test --release --locked --manifest-path crates/Cargo.toml -p tuka-runtime -p tuka-agent --lib runtime_perf_ -- --ignored --nocapture --test-threads=1
TUKA_PERF_FIXED_ORDER=1 cargo test --release --locked --manifest-path crates/Cargo.toml -p tuka-agent --lib runtime_perf_persistence -- --ignored --nocapture
TUKA_PERF_BATCHES=1200 TUKA_PERF_CASES=persistence/64/1,persistence/64/8,persistence/64/16,overlap/64/16,overlap/16384/1 cargo test --release --locked --manifest-path crates/Cargo.toml -p tuka-agent --lib runtime_perf_persistence -- --ignored --nocapture
TUKA_PERF_BATCHES=2400 TUKA_PERF_CASES=overlap/64/16,overlap/16384/1 cargo test --release --locked --manifest-path crates/Cargo.toml -p tuka-agent --lib runtime_perf_persistence -- --ignored --nocapture
```
