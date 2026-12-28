# 验收证据索引

报告名 `Pxx-Rnn.md`（插入阶段如 `P05A-R01.md`），同阶段按次递增。用例的 Go、Rust 和差分结果独立记载；上一次失败不要被后一次成功覆盖。更新[阶段清单](../ROADMAP.md)、[对照矩阵](../GO-PARITY.md)与[状态台账](../STATUS.md)时引用同一份报告。任务打勾要求证据，无对应运行的项目写未运行及原因。

## 2026-12-28 · 工作树验证

当前源码已改用 [Rust 执行内核](../../README.md)。[阶段进度](../STATUS.md) 和 [66 项矩阵](../GO-PARITY.md) 记录每项的判定。优先查看[真实会话离线回放](REPLAY-R01.md)、[实际构建与性能](P11-R01.md)、[评审结论及回退手册](P12-R01.md)和[可核对的指纹清单](review-v1.json)。

| 阶段 | 可核对的证据 |
|---|---|
| [P00 初版](P00-R01.md) / [补充](P00-R02.md) | 变更前的设计和脚手架范围 |
| [P01](P01-R01.md) | 冻结参考版本、13 组种子和 5 项变异 |
| [P02](P02-R01.md) / [P03](P03-R01.md) / [P04](P04-R01.md) | 历史与签名、模型提交及工具屏障、停止与问答断点 |
| [P05](P05-R01.md) / [P05A](P05A-R01.md) | D1、预算与压缩、已有后台语义和 14 项新能力规范 |
| [P06](P06-R01.md) / [P07](P07-R01.md) | 八条模拟协议、4,096 个多轮样本、实际工具与编码闭环、D2 |
| [P08](P08-R01.md) / [P09](P09-R01.md) | 事件双向读写、故障恢复、持久任务、边界与子代理 |
| [P10](P10-R01.md) | 路由权限、GPUI 与 Android Compose、四种问答重启顺序、D3 |
| [P11](P11-R01.md) | 渠道与运行环境、[x64 原生复验](P11-x64.txt)、[四小时加密对照](P11-soak.txt)、冻结性能预算 |
| [P12](P12-R01.md) | 正反向演练、分批准入与回退建议、D4 |

### 从根目录复验

以下使用已经准备好 Rust 目标、Go 模块和原生依赖的本地环境。阶段前后衔接、命令的具体环境和可选平台分别见上表。生产代码没有读取历史库或切换回旧实现的测试开关。

```sh
python3 scripts/build-tukad.py prepare
PYTHONPATH=scripts python3 -m unittest harness_parity.test_offline
python3 scripts/harness-parity.py self-test --suite P01
for suite in P02 P03 P04 P05 P05A
do
  python3 scripts/harness-parity.py compare --suite "$suite" || exit 1
done
python3 scripts/harness-parity.py check --suite P05A
for ref in dc175a5c8eb55b303aef4a8978e3b7ddb98839bb e2927508c5783653533458277fad8f294fad014e
do
  python3 scripts/harness-parity.py compare --suite host --reference "$ref" || exit 1
done
PYTHONPATH=scripts python3 -m harness_parity.link_check
PYTHONPATH=scripts python3 -m harness_parity.kernel_check
python3 scripts/harness-parity.py gate --suite P12
```

`host` 对每个 SHA 分别使用一份原始宿主和一份工作树候选。一侧 203 个顶层测试，含原有 13 组 52 项观察值。日志命中按包和测试名核对，不将编译成功或跳过计为通过。独立性能、平台、客户端及本地数据库回放按对应报告另行执行。最后一行是评审检查，证据完整时返回零。它不启用服务或执行发布。证据的复验边界见 [P12](P12-R01.md)。

## 报告模板

```text
阶段 / 报告 ID / 日期 / 任务 ID / 行为用例及观察层 / oracle（go 或 spec）：
版本：Go 完整 SHA、ADK/GenAI、Rust 基准 SHA、工作树是否干净、未提交内容指纹及算法、测试适配补丁版本
环境：OS、架构、工具链、构建选项、隔离方式、夹具版本/随机种子、平台限制
复现：工作目录、前置条件、精确命令、受控故障点、重复次数、如何确认选中目标测试
预期与实际：按用例记录 Go / Rust / 差分、关键字段或计数和结论
汇总：通过 / 失败 / 跳过 / 未跑，注明分母和不适用项。负样本应失败且命中预期路径
新能力：Go 和差分标“不适用”，单列 Rust 轨迹与预设不变量、变异样本结果，不能并入 Go 通过数
首个差异：case、步骤、字段路径、预期/实际摘要、复现种子，或“无”
风险与例外：未覆盖项、阻塞原因、决策记录和解除条件
交接：下一条任务、复验条件、是否需要独立授权
```

只保留合成数据和可复现摘要。不得提交真实对话、思考内容、私有回放项、凭据、请求头值、数据库、截图或用户目录。采集时就移除秘密；身份关系以合成别名表达。大轨迹放本 crate 的 `target/`，报告不能只有临时路径。计算未提交指纹时明确文件集合、顺序、分隔方式和自引用排除项；不能把工作树实验记为某个已提交版本的结果。
