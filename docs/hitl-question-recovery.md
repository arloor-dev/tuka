# `ask_user`：等待、恢复与验收

`ask_user` 的用户交互仍是一轮，底层通常分两段运行。首次调用把题目和原调用锚点保存到实例自己的 SQLite，再由[执行驱动](../crates/tuka-runtime/src/question.rs)写入兼容原协议的确认请求。客户端使用 `requestId` 回答题目。服务端生成的 confirmation call ID 用于恢复调用，客户端不要构造或猜测它。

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

- [持久队列](../crates/tuka-store/src/queue.rs)：题目、答复和原渠道路由；渠道消息收据；按原事件/会话删除联动清理。答复提交与首次渠道消息收据在同一事务。只保存微信账号/peer 引用，不复制微信凭据。
- [问答状态](../crates/tuka-runtime/src/question.rs)：用原事件、invocation、作者、调用 ID、参数与 ADK 长运行标记验证断点。[Rust 恢复判定](../crates/tuka-harness/src/checkpoint.rs)根据已入库的确认、工具结果和后续执行事实选择恢复、结束或人工核对。[恢复入口](../crates/tukad-rs/src/api/recovery.rs) 在 daemon 内调度，取得会话运行锁后再次读历史；普通提问不占着执行锁等用户。进程退出后，新的监听实例才能取得数据库旁的 `.runner.lock` 并接管。
- 已收答但尚未写入会话历史的确认输入可自动补办；确认输入正好在历史尾部、内容完全一致时可复用该事件。最终 `ask_user` 结果已入库则**不再提交确认**。若没有完整终态或后续安全断点，保守转人工，即便实际上可能只剩一次模型总结。普通工具不承诺 exactly-once，未知结果不重放。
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
