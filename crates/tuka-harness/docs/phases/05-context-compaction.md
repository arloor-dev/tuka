# P05 · 请求预算、缓存前缀和压缩（D1）

**目标**：用模型真正将收到的内容作预算决定；能说明每次压缩保留了什么、为何提交或丢弃。此阶段不以服务端命中率作硬断言，不接真实供应商或 SQLite。

## 前置与设计

依赖 [P04](04-control-recovery.md)。对照 [估算](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/contextusage/estimate.go)、[请求组装](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/adkbridge/bridge.go)、[选窗桥](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/adkcontextcompact/compaction.go)、[摘要服务](https://github.com/arloor-dev/tuka/tree/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/contextcompact) 和 [Cache-Safe Fork](../../../../docs/context-compaction.md)。

`src/context/assemble.rs` 冻结工具和指令；`replay.rs` 投影本分支事件；`budget.rs` 计算输入上限；`cache.rs` 维护身份及前缀诊断；`compact.rs` 管理选窗、提交与刷新。顺序如下：

1. 快照与历史按追加顺序组装，模拟 Provider 的输入投影计入签名、媒体、工具和尾部。独立输入、共享窗口、显式上限取已知有效值的较小者，不再减最大输出。切小窗口先预检；拒绝时不落新绑定或用户输入、不先压缩旧历史。
2. 估算达到配置阈值才尝试自动压缩。保存选窗身份、事件范围、排除项和分支；保护 `liveHead`，不额外保留尾部。前台摘要保留同一前缀及 HostedTools，尾部追加合成摘要指令，`ToolChoice=none`；不带一次性图片。子代理使用自己的缓存身份。
3. 提交前在同一原子操作中复核覆盖范围；出现未知或重叠事件就丢弃。提交后重新加载，按前台/手动/闲时约定刷新快照并再估算。仍超限走显式错误，不无限压缩。生成成功不等于已提交。
4. 同一调用、代理、分支和隔离域内失败或丢弃后抑制再次触发；无窗口不算失败，下次调用仍可尝试。已提交后回调失败不能再写第二个摘要。

## [P05A 编排衔接](05a-orchestration.md) · T02–T04 · 压缩期间的并行任务

不同会话各自复用本身份缓存前缀。摘要不承载调度事实；用独立快照恢复任务组、等待代次和未读引用。子结果摘要与完整报告引用只追加到新请求尾部，不改写既有工具历史和原有完整返回约定。

以摘要生成期间一个子结果到达为反例：重组后须能看到一次结果、不再派发，父子用量按任务与尝试各计一次。D1 验单轮接口，完整并发交错在下一阶段验证。

## 交付清单

- [x] P05-T01 用阈值前一单位、恰好阈值、后一单位和未知预算验证 CTX-001；含无窗口、媒体、再估算与切换预检。
- [x] P05-T02 验证模式、权限、工作区、记忆和文档变更都不改写旧 Tools/指令/历史，临时图仅一次；核对主子缓存身份（CTX-002）。
- [x] P05-T03 并发插入覆盖窗、重叠摘要、提交失败、提交后回调失败时，原始记录仍可回放且无双写（CTX-003）。
- [x] P05-T04 分测前台、手动、闲时和子代理的活跃轮保护、跨分支选窗、失败域复位和续写副本（CTX-004）。
- [x] P05-T05 汇总 P01–P05 全部必测和负样本，在[决策记录](../DECISIONS.md)写 D1 结论及剩余线上/真实库风险。

## 复现与退出

在 crate 内执行 `cargo test --locked --test context --test compaction --test prompt_cache`，从根执行 `python3 scripts/harness-parity.py compare --suite P05 --case CTX-003`，补齐[其余行](../GO-PARITY.md)。将覆盖窗内插入事件的时间戳设成与原事件相同，仍须识别冲突。D1 要求所有离线必测通过、差异均有解释；真实序列化留 P06，真实库竞争留 P08/P09。

**回退**：丢弃未提交候选摘要，不删除原历史；未过 D1 不接生产路径。

## 交接

[当前进度](../STATUS.md)。[P05-R01](../evidence/P05-R01.md) 给出 D1、预算和并发压缩证据。厂商实际计量仍需真实服务，不从离线估算推断。按[编排](../evidence/P05A-R01.md)与[传输](../evidence/P06-R01.md)分别复验。
