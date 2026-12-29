# 执行架构与重放边界

## 现行源码路径

产品的调用时序和模块分工见[一轮对话如何执行](../../../docs/architecture.md#一轮对话如何执行)。[Runtime](../../tuka-runtime/src/agent.rs) 直接调用 [Engine](../src/engine.rs)，不经过 Go、C ABI 或库内的独立 Runner。`Engine` 通过 `Ticket` 校验运行身份和动作代次；模型请求、工具执行和数据库写入都在内核之外。

| 内核契约 | 产品中的调用方 |
| --- | --- |
| [状态与动作](../src/state.rs) | `Agent::drive` 执行 `Action`，将生成结果、工具回执、写入确认作为 `Input` 交还内核。[存储](../../tuka-store/src/lib.rs)提交成功后才推进修订号。 |
| [消息投影](../src/message.rs) | [Session::project_range](../../tuka-runtime/src/session.rs) 从持久事件构造模型历史，在副本上配对工具结果并隔离私有回放项。详见[回放指南](../../../docs/model-provider-replay.md)。 |
| [压缩状态和窗口](../src/context/compact.rs) | [Runtime](../../tuka-runtime/src/agent/summary.rs) 负责选择安全边界、生成草稿和写入检查点。详见[压缩流程](../../../docs/context-compaction.md)。 |
| 等待与恢复 | [会话](../../tuka-runtime/src/session.rs)记录待答调用和结果，[宿主](../../tukad-rs/src/worker.rs)恢复已接受的回答。未确认的外部效果不能自动重做。 |

产品的子代理由 [tuka-agent](../../tuka-agent/src/tasks.rs) 管理。下文的任务组和附属等待是内核设计，不代表客户端支持自动委派或后台完成后唤醒主聊。

## 第一阶段宿主设计归档

**从此处至文末为第一阶段归档，不是当前接入指南。** 宿主、C ABI 和 SDK 路径对应历史提交 `320b9ce`。当前交付范围及验收记录见[移除记录](GO-REMOVAL.md)。

由 [runtimeBuilder](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/harness/runtime_builder.go) 装配的 `tukad` 在进程内使用 [tuka-harness](../src/engine.rs)。[构建脚本](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/scripts/build-tukad.py)先生成目标平台静态库，再把散列写入平台专属的 Go 文件以刷新链接缓存。启动不依赖 Cargo 或独立的 Rust 服务。原版从固定 Git 快照单独构建。两套运行时不会竞争同一份会话写权。

1. [Runner](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/adkcontextcompact/runner/runner.go) 取得写入会话，校验控制输入，保存用户事件，运行宿主回调。普通模型描述符也通过 `Adapt` 接入同一个执行器。外部命令型任务继续交由宿主执行。
2. [Go 驱动](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/adkcontextcompact/continuation/flow.go) 为每段调用分配独立的 [Rust 句柄](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/crates/tuka-harness/ffi/src/lib.rs)。只有得到动作才执行生成、写入或工具调用。传给内核的是标识、阶段、用量、调用槽位和回执状态。模型请求、工具参数、图片和密钥仍留在 Go 侧。历史对齐另用相对位置和本次投影内的整数标识。
3. SDK 的会话、事件、上下文、请求处理器和工具类型保留在兼容模块。版本锁定为 ADK Go 2.11.0。升级时必须核对[请求处理器清单](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/adkcontextcompact/continuation/model.go)、回调顺序、确认格式及历史重放。守护进程的依赖树不包含上游 `google.golang.org/adk/v2/runner`，也不运行其模型循环。
4. [工具执行](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/adkcontextcompact/continuation/tools.go) 在模型事件写入成功后启动。提交前后核对调用身份，分批运行并按声明顺序收齐。工具结果也须持久化后才能生成下一请求。确认恢复校验原始调用、请求标识、分支和隔离域，已持久化的用户回答只复用一次。
5. 数据库、通道、模型后端、管理端权限及跨端协议由 Go 维护。独立 Rust 的 `Host` 示例和 [P05A](phases/05a-orchestration.md) 任务组验证边界条件。当前没有向生产客户端投影新的附属等待状态，未开启自动委派。详见[决定与偏差](DECISIONS.md)、[实测范围](STATUS.md)和[离线回放](evidence/REPLAY-R01.md)。

下列设计约束也包含尚未启用的扩展。已交付范围以阶段证据为准。

## 责任与身份

| 层 | 唯一负责 | 不负责 |
|---|---|---|
| Engine | 一段执行的合法输入、阶段、先决条件、待确认动作 | 系统时钟、随机数、网络、SQL、文件、后台队列 |
| 编排器 | 同一业务轮的任务依赖、就绪条件、收件箱投影和汇合判定 | 自行发起规划模型调用、持有宿主权限或取代持久 FIFO |
| Runner | 驱动模型流、工具并发、取消和背压，向 Engine 回送结果 | 判定真实用户权限、认领下轮输入或自行修改历史 |
| Provider | 请求序列化、协议增量、厂商回放数据和错误映射 | 确认工具已执行、决定 UI 布局 |
| 宿主 | 会话写权、持久队列、凭据、工具授权与实现、存储、客户端和渠道 | 重新实现一套内核决策，或让客户端终帧决定出队 |

[私有绑定](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/adkcontextcompact/native/engine.go)只与同次构建的静态库配套使用。GPUI、Android 与无头模式沿用既有进程边界。

- `operationId` 去重一次命令，`itemId` 锚定待发项，`runId` 标识一次业务尝试。`(app,user,sid)` 决定串行域，`epoch` 防历史分叉前的旧写入，`revision` 防快照过期。
- 一个 `runId` 可跨多个 `invocationId`。`responseId` 定位一次模型输出，`callId` 连接调用与结果；`requestId`（问题）、确认调用、`task_id` 和子会话 ID 各自独立。`bootId` + 游标只用于该启动实例的流重放。
- `effect_id` 关联一个逻辑动作，`attempt` 区分尝试。所有回执先检查运行身份、动作、代次和状态；迟到回执不能解除新屏障。持久化索引和工具幂等键不能依赖进程内指针。

## 从输入到可执行动作

`Engine::advance(&mut self, ticket: &Ticket, input: Input) -> Result<Transition>` 检查执行身份、代次和动作编号，返回下一项就绪动作。工具批次可包含多个槽位，重试后上一次尝试的回执失效。时间推进和 ID 分配来自显式输入。

```text
准备 → [预算检查 → 可选摘要 → 核对并提交 → 重组] → 生成
生成 → 可撤销预览 → 完整输出 → 持久化屏障
  ├─ 已提交的调用 → 授权/调度 → 收齐结果 → 提交 → 准备
  ├─ 提问 → 保存断点 → 等待答复 → 校验/恢复 → 准备
  ├─ 受理的实时引导或内部续答 → 准备（当前业务轮）
  └─ 关轮成功 → 清理 → 结算（宿主才可领取下一条）
```

| 输入竞争 | 线性化点与处理 |
|---|---|
| 普通提交 / 实时引导 | 普通输入由宿主持久 FIFO 管理；关轮与接收引导在同一仲裁点决定胜者。已接受的引导优先，关闭后拒绝新引导，不把待发降格为引导 |
| 答题 / 工具仍运行 | 答案可先落盘；必须有同批工具和问题锚点的安全证据才继续。`waiting_for_user` 结束流段，不等于完成业务 |
| 模型断流 / 重试 | 先撤回当前尝试的预览；半条调用不执行。已提交结果不因重试被覆盖。断开 SSE 不是 Cancel |
| Cancel / 迟到完成 | 先撤销派发资格，取消在途工作并收集已有证据；不将迟到结果用于下一尝试，不因取消丢弃已发生的外部事实 |
| 空答 / 搜索续答 | 仅当前模型完成原因可触发有界续答；历史标记不能触发新调用，不消费下条用户输入 |

Runner 要有受限缓冲和明确背压策略。UI 可按协议重同步预览；提交、工具结果、reset 和终态不能悄悄丢弃。按调用声明顺序关联并发结果，不按完成顺序重写模型历史。

## 提交屏障和恢复

`Persist(intent, expected_revision)` → 匹配 `Committed(effect_id, attempt, revision)` → 开放依赖 I/O → `Persist(result)` → 确认后继续。写失败先核对持久化事实，不直接重用可能已变更的内存对象。I/O 和等待取消不占用 SQL 事务。

| 重启时可证明的事实 | 可做什么 |
|---|---|
| 仅存在提交请求，不确定是否写入 | 按稳定 ID 重读；若已提交则复用，不能重复追加 |
| 有执行意图，外部工具或渠道结果不明 | 停在 `needs_review` 或明确中断；不能承诺 exactly-once，不能自动重发 |
| 完整工具结果已入库 | 不重复执行；仍须核对整个批次和后续安全断点才能推进 |
| 旧分支、已取消或已结算 | 不恢复。只展示授权的持久事实 |

[Go 输入证据](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/sessionrun/evidence.go)与[问答检查点](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/hitl/checkpoint.go)是可观察参照。先用内存故障注入验证，再以真实子进程和合成库证明重启；两份结果不能相互替代。

## 数据寿命与模型输入

持久事件分别投影到有序 `Message/ContentBlock` 和 UI `EventView`，不要从 UI 文本反推厂商输入。现有 [Go 模型契约](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider.go)有 `json:"-"` 字段，默认序列化不构成完整交换格式。

| 内容 | 处理方式 |
|---|---|
| 已提交正文、调用和结果 | 保存顺序、角色、位置、关联、媒体引用与版本；历史修复只作用于投影副本 |
| 厂商回放项 | 保留原字节、属主、协议版本、块边界；只交回原 Provider，不进入公开事件、日志或通用 Debug |
| 显示型思考摘要、诊断与 usage | 仅按可见性输出；诊断不可拼回提示词。重试预览与实际计费用量分开结算 |
| 临时图片、搜索续答材料、未提交增量 | 仅用于目标请求或尝试，不持久化、不跨分支泄漏；持久附件另有独立引用 |

请求由固定 `Tools + HostedTools + SystemInstruction`、追加式历史、一次性尾注组成。Auto/Plan、权限、Skill、记忆或 Artifact 变化都不重排声明或原地改写前缀，权限在执行时校验。主、子身份独立，摘要复用自己的身份。按组装后预算选窗，摘要请求保留工具声明但禁用调用。核对覆盖事件、分支和隔离域，**摘要提交成功**才换边界，不能仅凭生成完成更新历史。最终用真实序列化请求对比，不把服务端缓存命中率作为确定性断言。

<a id="orchestration"></a>

## 主代理与附属任务

一个主 Agent 可以一边审查公共契约，一边派两个独立的 Research 角色调查客户端。**模型决定怎样分工，编排器判断什么能运行，宿主负责实际授权和持久化。** 没有额外的常驻 Supervisor 模型，也不要求一次提交完整依赖图。[P05A](phases/05a-orchestration.md) 定义详细转换和反例。

```text
父 Engine 提议 SpawnChild ─→ 编排器检查依赖、范围、预算 ─→ Runner 执行
   │ 继续本地工作                                         │
   └→ Join ─→ WaitingForChildren ←── 收件箱 ←── 已提交的子结果
                    │ 满足条件或需要介入
                    └→ 恢复原 run 一次 → 核实证据 → 继续、重排或结算
```

不要混淆三个维度：

| 维度 | 取值与约束 |
|---|---|
| 能力与职责 | `Research / Coding / Browser / Computer` 表示能力集合，动态 `role` 描述这一次的职责；Reviewer 是只读角色而非权限升级。外部命令可以是任务但没有 Agent 会话 |
| 执行方式 | 同步返回或并发运行并立即返回回执。回执证明受理，不证明成功。旧 `background` 不直接映射为新的父子依赖 |
| 归属与生命周期 | `Attached` 属于当前 run，父等待时可恢复，停止时联动取消，未结算禁止成功关轮。`Detached` 仍按既有后台策略处理，结束不唤醒空闲主聊。未显式选择新增语义的旧后台调用保持原样 |

编排状态是可重放的数据，物理队列和写锁只在宿主。一个父轮最多一个有权继续生成的执行段。等待注册要覆盖提前完成，结果与恢复意图提交后再通知；重送不重复生成。汇合只决定何时交还控制权，不把分支终态等同于目标达成。新的工作可以动态追加，但不能偷偷扩大已经登记的等待集合。停止、引导、提问或断连不能把子结果变成新的普通输入。

每个子代理独立上下文、模型选择、缓存身份和用量。向父代理默认投影摘要、发现、阻塞和可授权读取的完整结果引用；历史中已承诺完整的返回值不改成截断版。聚合指标用任务与尝试去重。只读权限、作用域和预算由宿主校验，不能依赖提示词实现隔离。跨执行者共享目录时保留变更归属证据。

用户可见 Todo 仍是单一当前阶段，其下可以投影多个真实并行任务。任务树由执行事件更新，不依赖模型反复改 Todo。单独停止子任务只影响该分支和依赖它的后继；父任务决定如何收尾，不能隐式取消其他分支。
