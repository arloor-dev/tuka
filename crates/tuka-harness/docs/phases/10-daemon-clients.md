# P10 · 候选 daemon 与双端契约（D3）

**目标**：让同版本客户端针对两套隔离服务完成同一脚本。候选二进制单独构建，使用新端口、实例 ID 和目录，不改产品默认启动入口、配对或数据。

## 前置与设计

依赖 [P09](09-runtime-subagents.md)。以 [Go 启动](https://github.com/arloor-dev/tuka/tree/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/cmd/tukad) 和 [API](https://github.com/arloor-dev/tuka/tree/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api) 的 `server.go`、`projection.go`、`run_stream.go`、`session_runs.go`、`question_resume.go` 枚举路由。逐条标注鉴权/实例约束、HTTP 状态、错误体、能力标志、流事件、取消与恢复。对照 [Desktop API](../../../../desktop/src/api)、[Sidecar](../../../../desktop/src/sidecar.rs)、[数据库交接](../../../../desktop/src/database.rs) 和 [Android 连接层](../../../../android/app/src/main/java/com/arloor/tuka/core/agent) 的 `AgentRepository.kt`、`AgentModels.kt`、`SessionRuns.kt`。

依据 [E02](../DECISIONS.md)，仍由 `daemon/internal/api/` 将运行事实投影到 HTTP/SSE。先重放[共享样本](../../../../testdata/session-runs/v1)，再跑真实请求。按实例、boot、run 和 cursor 识别过期帧，缺终帧时从快照和历史恢复，不重新提交。Desktop 以 Part 严格交错，Android 以 Event 聚合；分别比对各自的 Go 表现，不要求两个客户端视觉一致。

## [P05A 编排衔接](05a-orchestration.md) · T01–T04 · 用户看到的并行任务树

上层 Todo 保留一个当前阶段；下层以实际任务事件展示角色、父子关系、状态、耗时、阻塞与结果入口。客户端按任务版本合并，断流通过快照补齐。单独停止要核对任务与父轮归属，不停止无关兄弟分支。

双端脚本覆盖三个分支中两个已完成、等待中重连、重复终态和单独取消。老客户端无能力时不暴露会被误判为空闲的等待状态；扩展协议前复核两端投影和能力协商，不改写原有工具历史。

## 交付清单

- [x] P10-T01 建带版本的路由与权限清单，完成候选启动、能力探测、旧 `run_sse` 和未实现能力降级。禁止虚报支持。
- [x] P10-T02 同一客户端脚本分测提交/重试、停止、侧聊、模型切换、压缩、回滚、历史和任务卡片（API-001）。
- [x] P10-T03 注入 SSE 拆包、重复/过期游标、重启、断连、跨实例及跨用户访问，核对拒绝与只读恢复（API-002）。
- [x] P10-T04 用隔离目标完成真实 Desktop 提问、服务重启、Android 回答及两端队列对账（API-003），保留独立平台证据。
- [x] P10-T05 D3 汇总路由覆盖、P08 反向读写、P09 强停和客户端联调报告，明确残余缺口。

## 复现与退出

从根运行 `python3 scripts/harness-parity.py compare --suite P10 --case API-001`。按[跨端问答夹具](../../../../docs/hitl-question-recovery.md)建立对照，把客户端测试分别指向隔离 Go 和候选目标；[平台限制](../GO-PARITY.md#platforms)同样适用。错误实例能读到另一实例的会话即阻断。只有存储、恢复、客户端必测全绿才建议通过 D3，离线测试或编译 APK 不算联调。

**回退**：停止候选、解除测试目标映射，只保留隔离诊断；不改默认安装，也不将候选数据移入现用目录。

## 交接

[当前进度](../STATUS.md)。D3 已在 [P10-R01](../evidence/P10-R01.md) 记录。只确认参与实测的客户端组合。其他历史客户端和未测试设备不计入通过项。平台清单和缺口见 [P11](../evidence/P11-R01.md)。
