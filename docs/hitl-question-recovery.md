# `ask_user`：等待、恢复与验收

`ask_user` 的用户交互仍是一轮，底层通常分两段运行。首次调用把题目和原调用锚点保存到实例自己的 SQLite，再由[执行驱动](../crates/tuka-runtime/src/question.rs)写入兼容原协议的确认请求。客户端使用 `requestId` 回答题目。服务端生成的 confirmation call ID 用于恢复调用，客户端不要构造或猜测它。

| 查询得到的状态 | 含义 |
|---|---|
| `running=true`，有 `pendingQuestion` | 同一批还有工具在运行，可以提前答题。 |
| `running=false`，有 `pendingQuestion` | 等人，已释放执行名额。重开应用不需要重发提示词。 |
| `questionContinuation.status=accepted` | 第一份有效答案已写盘，可能还在等同批工具或空闲名额。 |
| `needs_review` | 不足以安全自动继续。查看 `lastRunError.message` 和已保存答复，核对后发送新指令，或停止。 |

答题 API 不变。同答重传成功，后到的不同答复返回 409；401/404 不应靠新建会话重试。`done` / `run_finished(status=waiting_for_user)` 结束的是这一段事件流，不是整个任务。不要因此删卡、清空草稿或发送排队消息；后续监听 `run_started`，用 `run_events` 和会话详情对齐。原 IM 发起的任务仍回原聊天，恢复段完成后发送最终文本；结果投递不确定时不自动重发。

## 数据与执行边界

- [持久队列](../crates/tuka-store/src/queue.rs)：题目、答复和原渠道路由；渠道消息收据；按原事件/会话删除联动清理。答复提交与首次渠道消息收据在同一事务。只保存微信账号/peer 引用，不复制微信凭据。
- [问答状态](../crates/tuka-runtime/src/question.rs)：用原事件、invocation、作者、调用 ID、参数与 ADK 长运行标记验证断点。[Rust 恢复判定](../crates/tuka-harness/src/checkpoint.rs)根据已入库的确认、工具结果和后续执行事实选择恢复、结束或人工核对。[恢复入口](../crates/tukad-rs/src/api/recovery.rs) 在 daemon 内调度，取得会话运行锁后再次读历史；普通提问不占着执行锁等用户。进程退出后，新的监听实例才能取得数据库旁的 `.runner.lock` 并接管。
- 已收答但尚未写入会话历史的确认输入可自动补办；确认输入正好在历史尾部、内容完全一致时可复用该事件。最终 `ask_user` 结果已入库则**不再提交确认**。若没有完整终态或后续安全断点，保守转人工，即便实际上可能只剩一次模型总结。普通工具不承诺 exactly-once，未知结果不重放。
- `dismissed` 是“跳过并继续”，不是 `cancelled`。显式停止关闭断点，不通过运行模型来取消。单纯停止服务不是停止任务。旧版本纯内存题无法迁移。

## 可重复验证

从仓库根运行下列用例，借助临时目录、模拟模型和真实 Rust 服务验证断点及进程重开。

```sh
python3 scripts/build-tukad.py test -- -p tuka-tools --test questions
python3 scripts/build-tukad.py test -- -p tukad-rs --test http local_daemon_parks_and_resumes_after_restart
```

客户端交接使用[隔离的原生客户端](session-run-controller.md#可复现验证)。原有双端问答夹具的验证记录见 [E85](../crates/tuka-harness/docs/DECISIONS.md)，旧夹具的手动命令只适用于历史版本。
