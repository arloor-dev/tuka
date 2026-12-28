# P08 · 双向历史兼容与加密存储

**目标**：用合成库证明 Go 历史可续聊、Rust 新写入可回到 Go。读到旧消息不是可逆证明。不接触真实数据或凭据，不在库中实现具体 SQL。

## 前置与设计

依赖 [P02](02-protocol-replay.md)、[P04](04-control-recovery.md)、[P05](05-context-compaction.md) 和 [D2](07-tools-coding-agent.md)。检查 [运行服务](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/runtime/services.go)、[localdb](https://github.com/arloor-dev/tuka/tree/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/localdb)、[兼容夹具](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/adkbridge/compat_sqlite_test.go) 和[加密恢复](../../../../docs/database-encryption.md)。

依据 [E02](../DECISIONS.md) 使用现有存储服务。先按表列出主键、关联、不可丢字段、事件排序、压缩范围与 excluded refs、状态变更、媒体、工作产物、队列和问答断点。先实现只读投影，再根据 Q04 选现表兼容写或离线转换。每个写入路径都要有反向读取或转换方案。系统凭据由宿主经约定通道传递，测试使用独立临时材料，不导出密钥或回退明文。

运行序列：Go 写入并停止 → 一致备份（库、WAL 和外部文件）→ Rust 读校验 → 在新副本续写 → 停机释放锁 → 如需转换则离线校验 → Go 复读、续聊与回滚。再反测 Rust 新建库。对账用事件 ID、分支、签名、排序、附件、状态和新增业务事实，不用数据库字节相同作判据。

## [P05A 编排衔接](05a-orchestration.md) · T01–T04 · 数据兼容包含任务收件箱

把任务图修订、父任务归属、结果引用、等待集合与代次、已消费游标和恢复标记纳入存储映射。用同一事务或等效条件提交保证登记等待不漏已到结果，重复通知不会重复开放父段。

按写结果、提交恢复意图、消费 ACK 三处中断。Go 无法理解的新等待状态，须先安全结算或提供可验证的离线转换；不把它伪装成普通待发或旧后台任务。否则阻止降级，保留原始数据。

## 交付清单

- [x] P08-T01 冻结存储字段表、格式决策、临时目录生命周期和升级中断策略，定义不可丢的增量。
- [x] P08-T02 明文/加密合成库验证正确、缺失、错误凭据和安全拒绝；验 WAL、一致读、单写锁与第二写者拒绝（DB-002）。
- [x] P08-T03 完成 DB-001 双向读写、含压缩历史与无压缩历史、旧库续写和新库回退；证明新增事实不丢失。
- [x] P08-T04 强停迁移、模拟磁盘和校验失败，保留源副本；验证读写竞争与覆盖窗冲突时不误提交（DB-003）。
- [x] P08-T05 在报告里给出逐表对账、不能反向转换的字段和必须阻止切换的条件，再交接宿主事务接口。

## 复现与退出

Go `TestSQLiteBidirectionalFixture` 未指定环境时只做自往返。后续隔离测试驱动仅指向新建的临时合成库，按 `TUKA_COMPAT_MODE=write`、`verify_continue`、`rollback` 分步执行，`TUKA_COMPAT_DB` 不能继承真实路径。从根运行 `python3 scripts/harness-parity.py compare --suite P08 --case DB-001`；参见[运行条件](../GO-PARITY.md#commands)。故意丢失 Rust 新写的事件必须使回退对账失败。

**回退**：停写、封存两个测试副本、核对差异；不能用旧备份覆盖新事实。不可逆则停在隔离环境，不接真实库。

## 交接

[当前进度](../STATUS.md)。[Q04](../DECISIONS.md) 沿用现表和 SQLCipher。临时密钥的故障矩阵见 [P08-R01](../evidence/P08-R01.md)。未验收系统凭据库。跨进程写入与恢复见 [P09](../evidence/P09-R01.md)。
