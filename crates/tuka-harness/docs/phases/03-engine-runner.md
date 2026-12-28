# P03 · 无外部副作用的执行闭环

**目标**：脚本模型接收用户消息，发起工具调用，读取结果后再次生成并结束。不执行真实 Shell、模型请求或数据库操作。

## 前置与设计

依赖 [P02](02-protocol-replay.md)。对照 [流重试](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/stream_retry_e2e_test.go)、[重试与重复保护](https://github.com/arloor-dev/tuka/tree/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/resilience) 和 [Go 模型桥](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/adkbridge/bridge.go)。使用[执行边界](../ARCHITECTURE.md)的 `advance`，而非复制内部调用栈。

`src/state.rs` 记录执行段、尝试代次、批次和就绪屏障；`engine.rs` 消费增量、完整输出、工具结果、提交 ACK 与取消，给出有先后条件的动作；`runner.rs` 驱动受限缓冲流和内存提交器；`tool.rs` 区分宿主工具与厂商已执行工具。先完整解析、再提交调用、确认后允许调度，收齐并提交结果再生成第二请求。只有显式允许并行的工具可并发，结果按声明关联回放。预算和超时由宿主传入，不引入默认整轮上限。

失败时先区分可撤退的预览与不可撤销的动作。流中断的参数片段不是调用。撤销旧尝试预览时先发 reset；旧 ACK 和迟到结果不能解锁新批次。取消时停止派发，清理后发唯一终态。UI 慢读或消失不代表模型已取消。

## [P05A 编排衔接](05a-orchestration.md) · T01–T04 · 为并发留出转换边界

在转换表中保留 `SpawnChild`、`Join`、`CancelChild` 动作以及 `ChildSettled`、`Resume` 输入。Spawn 的受理回执不是工具工作的最终结果。派发依赖持久意图确认，父代理可继续处理无依赖工作。

先用假 Runner 证明子任务先完成、模型重试或取消都不会令一个动作派发两次。挂起是状态而非忙等的异步循环；此处不实现完整任务图。

## 交付清单

- [x] P03-T01 给状态/输入定义合法转换及错误表，注入 ID、时钟、模型流、工具结果和存储确认。
- [x] P03-T02 实现文本、零/单/多工具、混合托管工具，验证第二请求、终态、usage 与脚本样例（LOOP-003）。
- [x] P03-T03 覆盖串行屏障、并行乱序、坏参数、未知工具和可恢复工具错误；未完成参数绝不执行。
- [x] P03-T04 注入断流、重复、旧 ACK、写失败、背压和取消（LOOP-001、LOOP-004）；计数器证明没有额外执行。
- [x] P03-T05 提交脚本轨迹对照摘要及失败种子，特别标明哪些持久化只是内存模拟。

## 复现与退出

在 crate 内执行 `cargo test --locked --test engine --test stream --test tools`、`cargo run --locked --example minimal`；从根执行 `python3 scripts/harness-parity.py compare --suite P03 --case LOOP-001` 并覆盖[其余案例](../GO-PARITY.md)。删除 reset 或在 ACK 前记录一次调用均须检出。文本只有一次终态，工具链只在收到结果后产生下一请求；所有反例可重复才进入控制阶段。

**回退**：停止示例和 Runner，保留 P02 协议；不把未确认的工具动作交给真实宿主。

## 交接

[当前进度](../STATUS.md)。以拉取方式或有界通道提供背压，消费断开与停止分开处理。提交屏障见 [P03-R01](../evidence/P03-R01.md)，持久队列和不可确认的工具效果见 [P09](../evidence/P09-R01.md)。
