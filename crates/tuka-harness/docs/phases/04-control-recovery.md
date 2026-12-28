# P04 · 引导、续答、人工答复与恢复

**目标**：证明四类输入不会串轮，即使答复、取消和工具结果同时到达。断点先用内存日志模拟，不声称已通过跨进程恢复。

## 前置与设计

依赖 [P03](03-engine-runner.md)。核查 [desktopTurn.events / closeSteering](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/turn_loop.go)、[问答锚点](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/hitl/checkpoint.go)、[恢复调度](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/question_resume.go)、[续答流程](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/adkcontextcompact/continuation/flow.go)和[恢复说明](../../../../docs/hitl-question-recovery.md)。

`src/control/` 把用户待发留给宿主，区分 `Steer`、`Answer`、内部 `Continue` 和停止。用同一仲裁点关闭引导并预留提问：已接受引导获胜，否则先关闭再发布问题。问题未安全落盘不能对外可答，提前答案可记账但不越过同批工具屏障。`src/checkpoint.rs` 保存版本、运行/问题/原调用、确认输入和结果证据，不以正文搜索位置。

收答 → 核对原调用 → 补交或复用一致的确认输入 → 等待可验证结果 → 再生成。等待答复终止本段流、释放名额，不发下一轮普通输入。跳过继续与显式停止分开。空答与搜索续答仅由当前完成事件触发，按当前 Go `maxContinuations=2` 及冻结版本的重置域验证，不能把它解释为整轮模型调用上限。

## [P05A 编排衔接](05a-orchestration.md) · T01–T03 · 等待不是关轮

将 `WaitingForChildren(group, generation)` 与等用户、空闲、最终完成分开。模型名额可释放，原 run 仍持有会话；注册等待并复查已到消息。消费确认和恢复资格都绑定当前代次。

用引导、停止、待答问题分别与终态通知交错。引导让旧等待失效但保留结果；子消息不能代答。断连不取消任务，旧通知不能恢复新轮。此处只测试控制状态，汇合策略另验。

## 交付清单

- [x] P04-T01 列出在生成、工具、提问预留、关轮各同步点前后插入控制输入的预期表。
- [x] P04-T02 实现 CTL-001：接受的引导恰好消费一次；关轮后拒绝；普通待发保持原序，取消后旧结果不能重启。
- [x] P04-T03 实现 HITL-001：早答、同答重传、冲突拒绝、跳过、停止、断点缺失和结果不明进入人工核对。
- [x] P04-T04 实现 LOOP-002：空答与托管搜索有界续跑，历史旧标记和临时材料不触发下一轮。
- [x] P04-T05 保存内存故障矩阵与待 P09 真正强停复验的断点清单，禁止用模拟结果代填持久验收。

## 复现与退出

运行 `cargo test --locked --test control --test recovery`；从根运行 `python3 scripts/harness-parity.py compare --suite P04 --case HITL-001` 及[本阶段全部案例](../GO-PARITY.md)。构造有最终工具结果但无后续安全断点的记录，既不得再提交确认，也不得凭猜测认为已完成。每个交错都有明确判定、无重复工具和跨轮消费才退出。

**回退**：不启用不可靠的恢复路径，未知结果停在 `needs_review`，保留原证据。

## 交接

[当前进度](../STATUS.md)。[P04-R01](../evidence/P04-R01.md) 固定引导、显式停止和中断的不同处理。确认作用域及崩溃后重入由 [P09](../evidence/P09-R01.md) 复验。
