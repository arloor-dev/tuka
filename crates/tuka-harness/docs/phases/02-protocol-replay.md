# P02 · 消息协议、可见性与历史回放

**目标**：同一批持久事实可以独立生成模型视图和 UI 视图，无损保留厂商续接材料。本阶段不发 HTTP，不做工具调度，也不把 ADK 的存储结构固化为 Rust API。

## 前置与设计

依赖 [P01](01-go-baseline.md) 已冻结的交换格式。检查 [Message / StreamEvent](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider.go)、[normalizeToolHistory](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/adkbridge/history.go) 及[多厂商指南](../../../../docs/model-provider-replay.md)。从第二次请求所需字段反推保存策略，不以第一次显示正确为准。

拟建 `src/message.rs` 表示强类型 ID、角色、有序 `Vec<ContentBlock>`（正文、推理、媒体、调用、结果、托管工具、私有项）；`event.rs` 区分流预览、提交事实和展示；`model.rs` 定义输入输出；`error.rs` 和 `usage.rs` 明确错误、计量范围及未知值。持久记录携带版本，私有项另有 owner、版本、原字节和块位置。展示型摘要不能替代回放项。临时搜索材料或截图只有目标请求能看到，不进入历史或 Debug。

先验证记录版本和 ID，再建立调用索引，最后按**原块顺序**投影；原始记录只读。缺签名、重复 ID、孤立结果或未闭合批次要按 Go 的实际分支分类，修复只发生在副本，不能伪造一次工具成功。未知必需版本拒绝；可透传的扩展只给原 Provider，切换时不得错发。

## [P05A 编排衔接](05a-orchestration.md) · T01–T02 · 身份和消息

分离 `TaskId`、`TaskGroupId`、`JoinId`、`MessageId` 和子会话 ID。任务可来自外部命令，不保证有子会话。消息信封带父 run、epoch、尝试、序号、种类和结果引用；去重不能靠正文或角色名称。

进度、可回放终态和面向用户的任务卡片分开。完整公开报告可按授权读取，摘要不可代替持久结果。用父子同名角色、同文不同消息、伪造发送者和旧代回执验证身份校验。

## 交付清单

- [x] P02-T01 写字段寿命表，逐项映射 `ReplayProvider`、`ToolMedia`、`RawItems`、`SearchContinuation`、`EmptyContinuation` 与来源注释。
- [x] P02-T02 实现消息、事件、错误和 usage 的版本化往返；区分无数据与 0、字节与文本，工具参数不经浮点重构。
- [x] P02-T03 完成 MSG-001：推理→正文→调用→推理→调用，空文本签名、有序附件和多个调用的结果关联不变。
- [x] P02-T04 完成 MSG-002：注入损坏历史、错厂商与未知版本，确认错误/修复分支、日志脱敏和历史未修改。
- [x] P02-T05 对照两侧记录并附字段级差异，登记未支持的可选块与 P03 需要的事件类型。

## 复现与退出

在 crate 内运行 `cargo test --locked --test protocol --test replay`，从根运行 `python3 scripts/harness-parity.py compare --suite P02 --case MSG-001`，其余同[矩阵](../GO-PARITY.md)。应逐块比较包括空块与签名，交换两个工具结果的调用归属必须失败。所有支持类型往返无损，负样本无泄露才放行。

**回退**：保留 P01 原始输入，拒绝不兼容版本，先修正投影再启用执行器。

## 交接

[当前进度](../STATUS.md)。未知版本拒绝续聊。历史只读展示由既有宿主负责，修复时不得触发工具执行。位置、签名和异常路径见 [P02-R01](../evidence/P02-R01.md) 和[真实会话核验](../evidence/REPLAY-R01.md)。
