# `ask_user`：等待、恢复与验收

`ask_user` 的用户交互仍是一轮，底层通常分两段运行。首次调用把题目和原调用锚点保存到实例自己的 SQLite，再向 ADK 请求确认。`requestId` 是给客户端回答题目用的；ADK 生成的 confirmation call ID 是服务端恢复调用用的，客户端不要构造或猜测它。

| 查询得到的状态 | 含义 |
|---|---|
| `running=true`，有 `pendingQuestion` | 同一批还有工具在运行，可以提前答题。 |
| `running=false`，有 `pendingQuestion` | 等人，已释放执行名额。重开应用不需要重发提示词。 |
| `questionContinuation.status=accepted` | 第一份有效答案已写盘，可能还在等同批工具或空闲名额。 |
| `needs_review` | 不足以安全自动继续。查看 `lastRunError.message` 和已保存答复，核对后发送新指令，或停止。 |

答题 API 不变。同答重传成功，后到的不同答复返回 409；401/404 不应靠新建会话重试。`done` / `run_finished(status=waiting_for_user)` 结束的是这一段事件流，不是整个任务。不要因此删卡、清空草稿或发送排队消息；后续监听 `run_started`，用 `run_events` 和会话详情对齐。原 IM 发起的任务仍回原聊天，恢复段完成后发送最终文本；结果投递不确定时不自动重发。

## 数据与执行边界

- `daemon/internal/hitl/store.go`：题目、答复和原渠道路由；渠道消息收据；按原事件/会话删除联动清理。答复提交与首次渠道消息收据在同一事务。只保存微信账号/peer 引用，不复制微信凭据。
- `daemon/internal/hitl/checkpoint.go`：用原事件、invocation、作者、调用 ID、参数与 ADK 长运行标记验证断点。`api/question_resume.go` 在 daemon 内调度，取得会话运行锁后再次读历史；普通提问不占着执行锁等用户。进程退出后，新的监听实例才能取得数据库旁的 `.runner.lock` 并接管。
- 已收答但尚未写入 ADK 的确认输入可自动补办；确认输入正好在历史尾部、内容完全一致时可复用该事件。最终 `ask_user` 结果已入库则**不再提交确认**。若没有完整终态或后续安全断点，保守转人工，即便实际上可能只剩一次模型总结。普通工具不承诺 exactly-once，未知结果不重放。
- `dismissed` 是“跳过并继续”，不是 `cancelled`。显式停止关闭断点，不通过运行模型来取消。单纯停止服务不是停止任务。旧版本纯内存题无法迁移。

## 可重复验证

在 `daemon/` 执行（macOS 使用 `TMPDIR=/private/tmp` 避免临时目录别名干扰不相关的路径断言）：

```sh
TMPDIR=/private/tmp go test -gcflags='all=-N -l' ./internal/api -run 'TestQuestionRecovery|TestQuestionResume' -v
TMPDIR=/private/tmp go test -race -gcflags='all=-N -l' ./internal/api ./internal/hitl -run 'Question|AskUser'
TMPDIR=/private/tmp go test -gcflags='all=-N -l' ./...
```

`TestQuestionRecoveryProcessCrashes` 在临时 DB 上启动并强制终止测试子进程，不关闭真实 daemon。检查等待、收答、认领、确认输入、工具结果、最终输出、后续写操作和显式取消。未知结果用跨进程计数文件验证确实没重做。`TestQuestionResumeParallelBridge` 检查并行工具未结束时可答、三类 provider 适配请求里的工具配对、最终答案及提示词前缀。`TestQuestionRecoveryIncompleteBatchAndHistoryMutations` 覆盖缺断点、消息收据、线程隔离、fork 和回滚清理。

### 三端交叉验收（单独运行）

1. 在独立临时目录设置 `TUKA_HITL_FIXTURE_DIR`，运行 `go test -gcflags='all=-N -l' ./internal/api -run '^TestQuestionClientFixture$' -timeout 12m`。端口写在目录的 `port` 文件里。夹具只监听 loopback，只装配合成模型和 `ask_user`；不要指向真实数据或凭据。
2. 在原生桌面测试机将 `TUKA_HITL_FIXTURE_PORT` 设为该端口，于 `desktop/` 单跑 `cargo test --locked start_cross_client_question_fixture -- --ignored`。这是实际 Desktop HTTP 客户端的联调用例，不是离线 Driver 套件。取临时 DB 中 `tuka_hitl_questions.sid` 供末步使用。
3. 结束**该夹具进程**，用同一目录重启并重新读取端口。仅对隔离模拟器执行 `adb -s <serial> reverse tcp:24685 tcp:<新端口>`；运行 `ComposerMenuTest#answerQuestionFromRestartedFixture`，instrumentation 参数 `hitlPort=24685`。它用 `AgentRepository` 读取原题、Compose 卡片答题并 POST；不改应用本身的目标配置。`ComposerMenuTest#restoredQuestionCanBeAnsweredWithoutAnActiveRun` 可独立测试离线题卡界面。
4. 在 `web/` 设置 `TUKA_HITL_FIXTURE_PORT`（必要时用 loopback SSH 转发）、`TUKA_HITL_FIXTURE_SESSION`，运行 `node --import tsx --test app/lib/tuka-client-questions.test.ts`。断言 Web 客户端读取到同会话的一份最终正文、无待题、无活动 run。未提供环境变量时跳过联调用例，普通单测无需服务或网络。
