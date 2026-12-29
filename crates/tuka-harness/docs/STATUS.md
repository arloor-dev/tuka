# 阶段进度与交接

**第一阶段为 Rust 执行内核替换。** 此处 P00–P12 的结果对应混合宿主。独立 Agent Runtime 的实现与验收另见[第二阶段路线图](RUNTIME-ROADMAP.md)。2026-12-29 已正式移除 Go daemon 和临时 FFI，详见[移除记录](GO-REMOVAL.md)。

**当前源码默认通过 tuka-harness 驱动执行。** [Q01](DECISIONS.md) 固定两份旧版对照，P01 的预期保持不变。源码切换、平台验收和部署决定分别记录。详见[运行路径](ARCHITECTURE.md)、[真实会话回放](evidence/REPLAY-R01.md)与[切换评审](evidence/P12-R01.md)。

| Phase | 状态 | 已验收/总数 | 依赖 | 当前任务 ID | 最近验证日期 / 版本 / 报告 | 阻塞或下一步 |
|---|---|---|---|---|---|---|
| [P00](phases/00-scaffold.md) | done | 5/5 | — | — | 2026-12-27 / 0.1.0 文档 / [P00-R02](evidence/P00-R02.md) | 独立库脚手架与路线归档 |
| [P01](phases/01-go-baseline.md) | done | 5/5 | P00 | — | 2026-12-28 / [P01-R01](evidence/P01-R01.md) | 锁定 13 组合成种子 |
| [P02](phases/02-protocol-replay.md) | done | 5/5 | P01 | — | 2026-12-28 / [P02-R01](evidence/P02-R01.md) | 原位回放和修复通过 |
| [P03](phases/03-engine-runner.md) | done | 5/5 | P02 | — | 2026-12-28 / [P03-R01](evidence/P03-R01.md) | 内存屏障与断流通过 |
| [P04](phases/04-control-recovery.md) | done | 5/5 | P03 | — | 2026-12-28 / [P04-R01](evidence/P04-R01.md) | 控制及恢复判定通过 |
| [P05](phases/05-context-compaction.md) | done | 5/5 | P04 | — | 2026-12-28 / [P05-R01](evidence/P05-R01.md) | D1 通过离线决策门 |
| [P05A](phases/05a-orchestration.md) | done | 6/6 | P05、D1 | — | 2026-12-28 / [P05A-R01](evidence/P05A-R01.md) | 脚本调度通过，生产策略未启用 |
| [P06](phases/06-providers.md) | done | 6/6 | P02、P05、D1 | — | 2026-12-28 / [P06-R01](evidence/P06-R01.md) | 8 路本地 HTTPS 完整轮次一致 |
| [P07](phases/07-tools-coding-agent.md) | done | 5/5 | P05A、P06 | — | 2026-12-28 / [P07-R01](evidence/P07-R01.md) | D2 继续沿用现有工具适配层 |
| [P08](phases/08-storage-compat.md) | done | 5/5 | P02、P04、P05、D2 | — | 2026-12-28 / [P08-R01](evidence/P08-R01.md) | 正反向、强停及错钥拒绝通过 |
| [P09](phases/09-runtime-subagents.md) | done | 5/5 | P07、P08 | — | 2026-12-28 / [P09-R01](evidence/P09-R01.md) | 问答和后台强停、双向复读通过 |
| [P10](phases/10-daemon-clients.md) | done | 5/5 | P09 | — | 2026-12-28 / [P10-R01](evidence/P10-R01.md) | D3 通过现有协议，双端问答四种重启顺序通过 |
| [P11](phases/11-channels-operations.md) | done | 6/6 | P10、D3 | — | 2026-12-28 / [P11-R01](evidence/P11-R01.md) | 四个目标 32 组原生启动通过，四小时加密对照通过 |
| [P12](phases/12-cutover-decision.md) | done | 5/5 | P11 | — | 2026-12-28 / [P12-R01](evidence/P12-R01.md) | D4 证据齐备，建议申请分批切换，未发布 |

## 最近交接

- 2026-12-28 · [最低 Go 版本复验](evidence/P11-R01.md)通过。Go 1.26.12 和 1.27.5 的通过与跳过名单一致。另用最低版本重建，核对新旧服务的启动、会话和回退。
- 2026-12-28 · [E08](evidence/P10-R01.md) 在 Windows 与 Android 联调时发现，单独用同一套测试复现旧客户端崩溃并验证修复。macOS、Windows 与 Android 的新旧服务队列组合全部通过。修复后重新绑定四平台构建和性能样本。
- 2026-12-28 · 路线图 73/73 项已验收。矩阵 66/66 项满足适用列，含 14 项独立规范。原生 x64 复验解除 PLAT-001 阻塞，P12 真实门禁通过。开发构建默认链接新内核。D4 建议申请分批切换。现有安装和生产服务未变，详见 [评审及回退手册](evidence/P12-R01.md)。

- 2026-12-28 · [真实回放](evidence/REPLAY-R01.md)已支持 `--matrix --require-complete`。同一 SQLite 只读事务覆盖两份 Go 参照和两种历史顺序。最新一次 638 个有事件的会话、37,149 个事件对齐，22,275 个调用无遗漏。宿主配对每侧 203 个顶层测试，含 [4,096 个合成会话](evidence/P07-R01.md)。性能 30 项均在事先冻结的预算内。[四小时加密长稳](evidence/P11-R01.md#加密进程长稳)每版 5,765 轮、11,530 次本地模拟请求，全部完成。
- 2026-12-28 · [平台补测](evidence/P11-R01.md)在四个目标环境各运行 44 个同名 Rust 用例。Wine 下的两项符号链接失败在原生 Windows 11 上用同一批程序复测通过。x64 Linux 全系统仿真初次有两项超时，隔离复测通过。WSL2 再重复 80 次全部通过。仿真不计入原生验收。
- 2026-12-28 · P01–P05A 完成离线行为对照与新增编排不变量。P06–P10 使用同一宿主分别装配原 ADK 版和 Rust 内核版，验证请求、工具、持久化、强停和两端协议。P11、P12 见上表。
- 2026-12-28 · [偏差登记](DECISIONS.md) 覆盖混合宿主、源码默认路径、真实会话内存回放、控制回执与并发压缩。既有提示词、工具声明和用户数据库格式保持不变。
- 2026-12-27 · 最初脚手架与编排补充分别见 [P00-R01](evidence/P00-R01.md) 和 [P00-R02](evidence/P00-R02.md)。这些历史报告只覆盖当时的文档和最小库。

## 更新规则

本页是跨阶段状态的唯一来源。`planned → ready → in_progress → verifying → done`；最多一个主推进项。`blocked` 写原因与解除条件；`deferred` 引用决定。若基线改变影响既有结论或复验失败，回到 `verifying` 并重新核算。依赖中的 D 表示[决策门](ROADMAP.md#决策门)，阶段完成不代替批准。

每批结束在阶段页按证据勾任务，按实际勾选数更新本表，同步矩阵结果、[验收报告](evidence/README.md)和下一任务。任务、用例、证据使用不同编号，例如 `P05-T03` → `CTX-003` → `P05-R01`。写了设计、完成代码、跑通单测和达成阶段验收是四个不同事实。
