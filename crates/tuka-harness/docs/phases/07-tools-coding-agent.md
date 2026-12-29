# P07 · 隔离工具与独立 Coding Agent（D2）

**目标**：在同源临时仓库可重复完成读取、定位、修改、验证与汇报，不接管 Go 的 `coding_agent`，不在真实工程试写。

## 前置与设计

依赖 [P05A](05a-orchestration.md) 与 [P06](06-providers.md)。参照 [工具实现](https://github.com/arloor-dev/tuka/tree/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/tools)、[工作区](https://github.com/arloor-dev/tuka/tree/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/workspace)、[MCP](https://github.com/arloor-dev/tuka/tree/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/mcpclient) 和 [编码代理契约](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/codingagent/README.md)。依据 [E02](../DECISIONS.md)，由[隔离夹具](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/harness/kernel_tools_test.go)驱动既有工具。宿主维护根目录、执行身份、授权、并发、进程清理和输出可见性。工具声明恒定，不能从工具存在推断可执行。

脚本模型对两个新建的临时样本分别发同一调用序列：搜索已知问题 → 读取并确认旧文本 → 编辑/补丁 → 运行隔离验证命令 → 收集文件差异。比较相对路径、输出字节、退出码、错误分类、工具结果与下一请求。用本地假 MCP/Web 服务，后台管理先模拟回执，不能代替 P09 的持久后台任务。

## [P05A 编排衔接](05a-orchestration.md) · T01–T05 · 并行编码和独立复核

将示例扩成两条路径：只读分工无需写权限；编码路径只在合成授权下执行。协议实现和契约验证均通过后才并行两个不相交的写任务，模拟冲突时串行或拒绝。对任意命令验证真实隔离，不以字符串路径声明代替。

记录开始时基准与既有修改、各自写入、外部变动，并把 diff 和依赖版本交给全新只读 Reviewer。审查中改动某受审文件，应只作废受影响的结论。主代理核实、修复、重测，D2 报告必须区分脚本成功与生产自动策略批准。

## 交付清单

- [x] P07-T01 列工具支持表：声明顺序、参数、执行前授权、失败类型、模型和 UI 各自可见的字段。
- [x] P07-T02 实现文件、搜索、编辑、补丁和受控命令；两份样本文件 diff、调用计数和验证结果相同（TOOL-001）。
- [x] P07-T03 注入越界路径、符号链接、旧文本变化、原子替换失败、补丁冲突、超时和取消，拒绝后无写入，子进程无残留（TOOL-002）。
- [x] P07-T04 覆盖 MCP 大数、Schema、错误、图片对比、Web 回包和后台回执（MCP-001、MEDIA-001、TOOL-003）；报告逐工具缺口。
- [x] P07-T05 D2 对照协议和编码闭环证据，估算真实宿主剩余差距、依赖与维护成本，记录继续/收缩/停止的决定。

## 复现与退出

从根运行 `python3 scripts/harness-parity.py compare --suite P07 --case TOOL-001`。编码用例只生成临时样本。让一次失败的编辑仍写入一个字节，差分必须失败。仅在[本阶段案例](../GO-PARITY.md)达标且 D2 选择继续后进入宿主开发。

**回退**：停止样例和测试进程，保留脱敏轨迹与独立库；Go 仍是唯一实际宿主。

## 交接

[当前进度](../STATUS.md)。D2 采用 [E02、E03](../DECISIONS.md) 的宿主和工具契约。[P07-R01](../evidence/P07-R01.md) 记录权限、失败边界和样本。真实外发未启用，存储与恢复在 [P08](../evidence/P08-R01.md) 复验。
