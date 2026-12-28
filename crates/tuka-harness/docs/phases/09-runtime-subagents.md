# P09 · 多会话运行时、后台与子代理

**目标**：验证实际持久化、调度和崩溃恢复。只用临时数据库、受控子进程和模拟控制器，不操纵用户桌面或已登录的浏览器。

## 前置与设计

依赖 [P07](07-tools-coding-agent.md)、[P08](08-storage-compat.md)。对照 [共享队列](../../../../docs/session-run-controller.md)、[后台任务](../../../../docs/async-tasks.md)、[编码代理](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/codingagent/README.md)、[问答恢复](../../../../docs/hitl-question-recovery.md) 和 [工作产物](../../../../docs/work-artifacts.md)。

候选宿主 `runtime/` 持 `.runner.lock`，按 `(app,user,sid)` 认领，主侧聊独立、每会话至多一项在跑。参考 `sessionrun/{controller,evidence,recovery}.go`、`controlrun`：受理回执、输入落历史及结算是三个时刻；输入和证据同事务，执行 I/O 不占用事务。恢复核对版本和持久证据，不按最后正文猜测。

`tasks/` 保存意图、状态和终态投递证据；`subagents/` 关联父调用、子会话与后台任务但不假设 ID 相同。先接 Coding，再通过测试控制器验证 Browser 和 Computer。模型、缓存、会话、引导归属分开，文件系统仍可能共享。后台回执不表示成功，旧后台和 Detached 完成不唤醒空闲主聊；Attached 只允许恢复匹配的等待段。工作区、记忆和文档快照按分支及压缩边界投影。

## [P05A 编排衔接](05a-orchestration.md) · T02–T05 · 从内存模拟到真实强停

宿主对外部命令与内置子代理统一登记任务，不假定它们都可重启。按 `run + epoch + join + generation` 认领一次父段恢复；强停后先核对终态和已有证据。未完成的子进程按现有规则中断，不自动重跑不明副作用。

用临时库在最后一个子结果到达、恢复标记提交、父结果已消费但 ACK 未写时分别强停。复验无丢失、无双重生成、取消联动、Detached 不唤醒和不同用户间通知隔离。等待时允许用户引导，但不放行普通 FIFO。

## 交付清单

- [x] P09-T01 对照 RUN-001：重复提交、取消先到、领取、旧 epoch、编辑、前置失败、丢帧与回滚，含队列开关和侧聊；候选 UX 行为独立注明版本。
- [x] P09-T02 真子进程在题目落盘前后、收答、认领、确认、工具结束和终态处强停（HITL-002）；以外部计数文件证实未知结果不重做。
- [x] P09-T03 验同步/后台默认值、能力降级、取消清理、重启中断与终态可见性；主子引导与 usage 不串（ASYNC-001、SUB-001、SUB-002）。
- [x] P09-T04 覆盖工作区、Skill、记忆、Artifact、Todo、媒体在压缩、分叉和回滚后的可见性（SNAP-001、WORK-001、MEDIA-002）。
- [x] P09-T05 重跑 P08 双向验证，将新队列、任务、答题事实纳入反向对账，交付端到端恢复报告。

## 复现与退出

从根运行 `python3 scripts/harness-parity.py compare --suite P09 --case HITL-002`，按[手册](../GO-PARITY.md#commands)复验 Go race 和各行。故意把未确认回执当已完成或自动重放一次写入，断言必须失败。内存模拟不能替代强停，多实例竞争和回退后续写均通过才交接。

**回退**：冻结候选调度，停止测试工作进程并保全待核对项，不能强删锁或让 Go 同时接管。

## 交接

[当前进度](../STATUS.md)。[P09-R01](../evidence/P09-R01.md) 核对队列、过期租约、问答和后台终态。投影、能力及候选 UX 以 [P10](../evidence/P10-R01.md) 的客户端配对版本为限。
