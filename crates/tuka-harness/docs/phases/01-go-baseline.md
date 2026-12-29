# P01 · 确立 Go 参照和可证伪的比较器

**目标**：给两个实现相同的输入，能指出第一处行为差异。先用 Go 自身和故意损坏的轨迹验证比较器，不写 Rust 引擎、不接生产流量。

## 前置与版本选择

依赖 [P00](00-scaffold.md)。调研及建库时的 `98bfa50faf18c215ef96794fca1ff1e676f02847` 只是定位点。两份 go.mod 当时为 ADK v2.11.0、GenAI v1.82.0。建库时 `daemon/internal/{sessionrun,api,channels,scheduletask}`、Desktop、Android 另有工作树修改，例如 `sessionrun/ux_test.go` 和 `api/session_runs_ux_test.go`。不能假定它们属于该提交。

第一步在仓库根目录只读核对：

```sh
git rev-parse HEAD
git status --short -- daemon desktop android testdata/session-runs/v1
git log -1 --format='%H %s' -- daemon
git diff --stat 98bfa50faf18..HEAD -- daemon desktop android testdata/session-runs/v1
```

在 [Q01](../DECISIONS.md) 记录确认的**完整** SHA、受影响客户端组合、模块版本与选择理由。用独立干净快照和临时数据目录，适配器作为可审查的测试补丁单独记指纹，不能混入业务变更。未提交行为只能导到 `candidate` 的隔离输出，不得通过清理、回滚或提交用户改动来制造干净基线。若新增 Go 行为成为正式契约，新建修订和差异表，保留旧预期。

## 设计与种子输入

在 `testdata/harness/v1/` 拟建 `manifest.json`、`cases/<id>.json` 和 `expected/<id>.json`。`manifest` 标注格式、来源、测试名、观察层、样本摘要和修订。每例明确 `case_id / initial_state / scripted_inputs / fault_points / observations / expected / invariants`。使用合成模型、冻结时钟、预分配 ID、临时文件和显式同步点；不以 sleep 制造竞态。`expected` 引用独立输出，输入不预填实现答案。

| 种子 | 从哪里提取（相对 daemon/internal） | 导出证据 |
|---|---|---|
| 纯文本 | [api/session_runs_fixture_test.go](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/session_runs_fixture_test.go) 的可控 Agent；补单轮脚本 | 事件顺序、一次终态、零工具 |
| 工具后第二请求 | [backend_apply_patch_test.go](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/openairesponses/backend_apply_patch_test.go) 的 `TestOAuthMixedToolResultReplay` | 调用归属、签名、工具计数、两次请求 |
| 断流重置 | [api/stream_retry_e2e_test.go](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/stream_retry_e2e_test.go) | 尝试边界、reset 与最终正文 |
| 关轮引导 | [api/questions_bridge_test.go](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/questions_bridge_test.go) 的 `TestQuestionReservationLosesToQueuedSteer` | 入队、关轮或预留的先后和下一次输入 |
| 恢复 | [api/questions_restart_test.go](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/questions_restart_test.go) | 提问、答复、断点位置、工具副作用计数 |
| 压缩 | [adkbridge/compaction_test.go](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/adkbridge/compaction_test.go) 的 CacheSafeFork 和 Worker 场景 | 前缀、主子身份关系、提交后回放 |

这些是素材，不是已存在的共享轨迹。[现有队列夹具](../../../../testdata/session-runs/v1)只复用快照与游标语义，不改写。在对应 `daemon/internal/...` 包的 `_test.go` 里导出显式字段，外部 Python 不导入 Go internal。不要把 `json:"-"` 隐藏的回放归属或续答状态误判为不存在。采集时对敏感内容只输出合成别名和存在性。

## [P05A 编排衔接](05a-orchestration.md) · T02–T04 · 扩展基线格式

为 `manifest` 增加 `oracle=go|spec` 与观察层。原六个种子之外，另从 [异步任务管理](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/asynctask/manager.go) 和 [投递确认](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/asynctask/delivery.go) 提取同域并发、任务归属、取消、完成与下一次投递的事件序列。补一个受控主轮结束后后台完成的测试，记录更新卡片、模型调用计数仍不变。旧 Go 不具备的父等待恢复不能导出伪基线。

`compare` 要有冻结 Go 输出，`check` 要有评审过的不变量、反例和实际轨迹；禁止缺少 Go 输出时自动转 `spec`。在工具自测中故意混用入口或漏掉反例应失败。记录等待代次、操作身份、可观察偏序和副作用，但不录制私人会话。

## 交付清单

- [x] P01-T01 完成 Q01 版本选择和变更审查，冻结干净快照、工具链与候选变化列表。
- [x] P01-T02 定义共享清单、种子和观察格式，实现六类 Go 测试导出；断言实际选中测试，跳过或空输出立即失败。
- [x] P01-T03 在 `scripts/harness-parity.py` 分离导出与只读比较；同一输入两次独立导出按白名单规范化相等（BASE-001）。
- [x] P01-T04 构造顺序互换、签名丢失、重复副作用、删除 reset、子复用父缓存键五个单点变异（BASE-002），验证每个错误路径。
- [x] P01-T05 审查脱敏、清单摘要与输出只读性；登记首轮证据和[矩阵](../GO-PARITY.md)状态，Rust 行为项仍为未运行。

## 复现与退出

从仓库根按[公共运行手册](../GO-PARITY.md#commands)选择 Go 测试。拟建 CLI 的验收调用如下，P00 并未创建这些脚本：

```sh
python3 scripts/harness-parity.py self-test --suite P01
python3 scripts/harness-parity.py compare --suite P01 --case BASE-001
```

比较器需返回首个 `case / step / field / expected / actual / seed`；相同轨迹为零，单个损坏样本非零。自测只有在每个反例**因指定字段失败**时才通过。基线为空、未匹配测试、跳过、证据不稳定、敏感数据或规则吞掉变异时停止；不得用另一侧刷新 expected。报告写到 `docs/evidence/P01-R01.md`，大轨迹放本 crate 的 `target/`。

**回退**：停用测试补丁与导出命令，继续使用上一份已审查样本；无线上改动。

## 交接

[当前进度](../STATUS.md)。[Q01](../DECISIONS.md) 锁定基准及流式节流改动后的第二份对照。种子、摘要和负例见 [P01-R01](../evidence/P01-R01.md)。候选队列 UX 单列在 [P10](../evidence/P10-R01.md)，未写回旧预期。
