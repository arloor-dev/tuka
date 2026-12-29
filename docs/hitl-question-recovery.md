# `ask_user`：等待、恢复与验收

`ask_user` 对用户仍是一轮交互。[工具](../crates/tuka-tools/src/questions.rs)返回 `Outcome::Question`，并行批次可以提前展示问题。客户端用 `requestId` 回答；同批工具结果提交并建立等待断点后，Runtime 才能把答案作为工具结果接续。无需构造内部确认调用 ID。

| 查询得到的状态 | 含义 |
|---|---|
| `running=true`，有 `pendingQuestion` | 同一批还有工具在运行，可以提前答题。 |
| `running=false`，有 `pendingQuestion` | 等人，已释放执行名额。重开应用不需要重发提示词。 |
| `questionContinuation.status=accepted` | 第一份有效答案已写盘，可能还在等同批工具或空闲名额。 |
| `needs_review` | 工具结果不明，队列暂停。先核对已经发生的操作。可新建会话继续，或确认后回滚本轮。回滚会移除本轮起的对话和待发消息，保留已发生的工具操作。 |

全局流 `user_question_requested` 在 `payload.question` 携带完整问题，并保留扁平字段。并行工具提前显示的问题在转入等待时不重复提醒。用户从任一客户端或原 IM 会话答题后，服务端会在答案持久化时发送 `user_question_resolved`。接收端按会话和 `requestId` 收起卡片。重连时用 `GET /api/chat/questions` 核对等待列表。

重复提交相同答案会成功，后到的不同答案返回 409。此时刷新问题列表，不自动覆盖另一端的答案。第一题的迟到响应不得清掉第二题或改变另一会话的提交状态。同批有多次提问时，按原工具调用顺序逐题恢复。只在本批答案齐全后把结果交给模型。

`done` 或 `run_finished(status=waiting_for_user)` 只结束这段事件流。保留当前问题、草稿和待发队列，监听后续 `run_started`，用 `run_events` 和会话详情对齐。IM 发起的任务仍回原聊天。结果投递不确定时先核对原渠道。

## 数据与执行边界

[问题工具](../crates/tuka-tools/src/questions.rs)注册为 `InteractiveFirst`。[ToolBatch](../crates/tuka-runtime/src/agent/batch.rs) 只把首个此类调用提前，其余调用保持相对顺序。只有实际返回 `Outcome::Question` 才形成待答项。回执按原序提交，遇到缺口时保留连续的已知前缀。

[BatchFacts](../crates/tuka-runtime/src/session/recovery.rs) 先处理缺失或中断的调用，再处理已返回的问题，之后才判断结束或继续生成。模型事件已写入、工具回执还未写入时，重启需要核实效果。运行中的临时状态由 Engine 驱动，队列不会提前把它发布成人工核对请求。

- [持久队列](../crates/tuka-store/src/queue.rs)：题目、答复和原渠道路由；渠道消息收据；按原事件/会话删除联动清理。答复提交与首次渠道消息收据在同一事务。只保存微信账号/peer 引用，不复制微信凭据。
- [队列转换](../crates/tuka-store/src/queue/transition.rs)在核实写入的原事务内，根据同一会话、运行、前驱修订号和目标事件判断是否还有问题。提前答复在结算前只作暂存，只有 `Resolved` 进入有效历史。
- [Session::record_question](../crates/tuka-runtime/src/session.rs)：只在 `Recovery::Waiting` 时追加 `Change::Question`，保存本批待答调用 ID。答复通过 `Change::Resolved` 关联问题，历史投影将答案合并回原工具批次。只凭工具调用 ID 不足以去重，后续轮次可以复用它。
- [Host::recover_questions](../crates/tukad-rs/src/worker.rs)：重启后按会话取得执行权，复核运行、问题锚点和调用，再领取已持久化的答案或完成取消。等待用户期间不占执行名额。[人工核对入口](../crates/tukad-rs/src/api/recovery.rs)与普通答题分开，答题不能消除其他工具的未知副作用。
- [桌面兼容层](../crates/tuka-store/src/legacy/interchange/desktop.rs)和[旧等待恢复](../crates/tuka-store/src/legacy/handoff.rs)共同处理 `tuka_hitl_questions` 和 `adk_request_confirmation`。这个名字属于旧数据格式，不表示运行时调用 Google ADK。已确认的工具结果不能重复执行，缺少安全恢复依据时转人工核对。
- `dismissed` 表示“跳过并继续”。共享队列的 `cancel_question` 使用当前 `targetQuestionId`，也可带 `targetRunId`。服务端先持久化停止意图，并行工具仍运行时先中止该轮，已停在问题上时直接关闭断点。取消无需再次请求模型。普通服务重启保留等待状态。
- 前台命令只有在进程已回收且输出已读完时才能确认为已停止。已经产生的工具副作用可能保留，结果不明时仍须人工核对。
- 同批工具结果不明时，服务端用 `user_question_resolved(status=needs_review)` 撤回尚未回答的提前提问。停止请求保留 `needs_review` 回执。本机所有者通过 `/recovery` 检查并通过 `/review` 补交已验证的结果后，若仍需答题，客户端按新的 `requestId` 处理。原消息的回执继续跟踪同一轮执行。

## 可重复验证

从仓库根运行下列用例，借助临时目录、模拟模型和真实 Rust 服务验证断点及进程重开。

```sh
python3 scripts/build-tukad.py test -- -p tuka-tools --test questions
python3 scripts/build-tukad.py test -- -p tukad-rs --test http local_daemon_parks_and_resumes_after_restart
python3 scripts/build-tukad.py test -- -p tukad-rs --test http cancelling_live_and_parked_questions
python3 scripts/build-tukad.py test -- -p tuka-store --test store
```

客户端交接使用[隔离的原生客户端](session-run-controller.md#可复现验证)。原有双端问答夹具的验证记录见 [E85](../crates/tuka-harness/docs/DECISIONS.md)，旧夹具的手动命令只适用于历史版本。
