# 演进路线

**第一阶段为 Rust 执行内核替换。** 此处 P00–P12 的结果对应混合宿主。独立 Agent Runtime 的实现与验收另见[第二阶段路线图](RUNTIME-ROADMAP.md)。

[实际进度](STATUS.md) · [架构边界](ARCHITECTURE.md) · [验收矩阵](GO-PARITY.md) · [决策记录](DECISIONS.md)

先证明离线执行语义，再证明协议、产品、恢复和运维兼容。每个阶段可以独立停下。下表是交付依赖，不是自动执行指令。拟建路径中 `src/` 属本 crate，`crates/`、`daemon/`、`scripts/` 和 `testdata/` 从仓库根起算。Go 链接只作为导航，实际对照必须锁定版本。

| 阶段 | 完成前置 | 交付物与位置 | 现有参照 |
|---|---|---|---|
| [P00 脚手架](phases/00-scaffold.md) | — | 独立库、锁文件、实施手册、首份证据 | [仓库约束](../../../AGENTS.md) |
| [P01 基线](phases/01-go-baseline.md) | P00 | `testdata/harness/v1/`、`scripts/harness-parity.py`、Go 测试导出器 | [共享契约](../../../testdata/session-runs/v1)、[测试](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/sessionrun/contract_test.go) |
| [P02 回放协议](phases/02-protocol-replay.md) | P01 | `src/{message,event,model,error,usage}.rs`，消息往返 | [模型契约](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider.go)、[回放](../../../docs/model-provider-replay.md) |
| [P03 执行循环](phases/03-engine-runner.md) | P02 | `src/{engine,state,runner,tool}.rs`、脚本示例 | [重试](https://github.com/arloor-dev/tuka/tree/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/resilience)、[重置](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/stream_retry_e2e_test.go) |
| [P04 控制与断点](phases/04-control-recovery.md) | P03 | `src/control/`、`src/checkpoint.rs`，内存恢复 | [轮控制](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/turn_loop.go)、[问答](../../../docs/hitl-question-recovery.md) |
| [P05 上下文](phases/05-context-compaction.md) | P04 | `src/context/`，预算、回放、前缀和压缩，D1 | [压缩](../../../docs/context-compaction.md)、[桥接](https://github.com/arloor-dev/tuka/tree/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/adkcontextcompact) |
| [P05A 多 Agent 编排](phases/05a-orchestration.md) | P05、D1 | `src/orchestration/`，动态任务组、事件汇合、只读分工与脚本验收 | [后台语义](../../../docs/async-tasks.md)、[新增能力与兼容](GO-PARITY.md#orchestration) |
| [P06 协议适配](phases/06-providers.md) | P02、P05、D1 | `crates/tuka-provider/`，厂商 HTTP 录制与回放 | [现有 Provider](https://github.com/arloor-dev/tuka/tree/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider)、[模型装配](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/harness/models.go) |
| [P07 独立 Agent](phases/07-tools-coding-agent.md) | P05A、P06 | `crates/tuka-tools/`、隔离示例，D2 | [工具](https://github.com/arloor-dev/tuka/tree/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/tools)、[工作区](../../../docs/workbench-and-context.md) |
| [P08 数据兼容](phases/08-storage-compat.md) | P02、P04、P05、D2 | `crates/tukad-rs/src/storage/`，双向读写和离线恢复 | [数据库](../../../docs/database-encryption.md)、[运行服务](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/runtime/services.go) |
| [P09 运行时](phases/09-runtime-subagents.md) | P07、P08 | 候选宿主 `runtime/`、`tasks/`、`subagents/` | [持久队列](../../../docs/session-run-controller.md)、[后台任务](../../../docs/async-tasks.md)、[工作产物](../../../docs/work-artifacts.md) |
| [P10 服务与客户端](phases/10-daemon-clients.md) | P09 | 候选 `tukad-rs` 二进制与 `api/`，D3 | [现有 API](https://github.com/arloor-dev/tuka/tree/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api)、[架构](../../../docs/architecture.md) |
| [P11 全入口](phases/11-channels-operations.md) | P10、D3 | 宿主 `channels/`、独立构建和性能报告 | [渠道](../../../docs/feishu-and-schedules.md)、[启动](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/harness/bootstrap.go)、[本地开发](../../../docs/local-development.md) |
| [P12 切换评审](phases/12-cutover-decision.md) | P11 | `docs/evidence/` 决策包和演练手册，D4 | [部署](../../../docs/deployment.md)、[存储恢复](../../../docs/database-encryption.md) |

D1 保留在 P05 后。P05A 用脚本模型验证编排，P06 验证协议，二者可独立推进，在 P07 汇合。原有阶段与任务编号不变。P02 后可独立研究 P06 编解码，但不能绕过 P03–P05 的工具、续答、压缩验收。P08 可提前只读调查表结构，正式迁移工程还需 D2。外部适配器和宿主路径是建议，不是预创建的包。SQL、OAuth、平台权限、外部工具、HTTP/SSE 路由、渠道、客户端和产品提示词长期都不属于内核。

## 交付路径和原设计的区别

上表保留原计划，便于按任务回查。P06–P11 依据 [E01、E02](DECISIONS.md) 使用静态链接的 Rust 执行内核和现有 Go 宿主。协议和工具分别由 `daemon/internal/model/provider`、`daemon/internal/tools` 承担，存储、运行时、API 和渠道继续位于 `daemon/internal/`。第一阶段未创建平行的 `tuka-provider`、`tuka-tools`、`tukad-rs` 服务。P05A 的新增策略仅在独立库与夹具运行。源码默认使用新内核，已安装版本、生产数据和发布审批各自独立。入口及复现见[库说明](../README.md)，评审记录见[证据索引](evidence/README.md)。

## 决策门

| 门 | 评审输入与问题 | 不通过或暂缓 |
|---|---|---|
| D1 · P05 后 | P01–P05 离线对照、负样本和状态转换证据能否证明可确定性重放？ | 停在内核，不接产品链路 |
| D2 · P07 后 | 实际序列化请求、任务组收尾、独立复核、写入隔离和编码闭环是否值得投入新宿主？列剩余成本与缺口 | 保留库与演示，Go 独立运行 |
| D3 · P10 后 | 跨语言读写、崩溃、队列和两端联调是否支持扩大候选验证？ | 仅隔离数据，不进默认安装 |
| D4 · P12 | 功能、性能、平台证据与含新增数据的反向恢复能否支持申请切换？ | 继续默认 Go，列复审条件 |

门的结论写入 DECISIONS 并引用报告。阶段验收完成不自动通过决策门；D4 即使通过也不授权切换、发布或删除 Go。
