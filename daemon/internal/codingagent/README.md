# coding_agent 客户端契约

下列 JSON 使用短 ID 示意。子会话 ID 是 UUID。外层 `sessionId`、`invocationId`、`callId` 定位父会话工具卡片，内层 `event.invocationId` 属于子会话。任务操作用 `task_id`，历史查询用 `subagent_session_id`，客户端无需假设两者相等。

## 启动与停止

普通交互会话的工具声明在 Auto 和 Plan 中一致。只有 Auto 能执行。启用 `asyncTasksV1` 时默认立即返回后台回执。显式 `background:false` 同步等待结果，不自动转后台。旧客户端省略 `background` 会同步执行。同一工作区的编码任务直接并行，共享文件系统，分工时应避免同时写入同一文件。任务不设总时限。仍支持取消，单次模型请求与 shell 命令保留各自的超时。

```json
{
  "task_id":"R","subagent_session_id":"R","status":"running",
  "background":true,"completed":false,"reason":"background_requested",
  "elapsed_ms":0,"revision":1,
  "note":"Subagent is still running in background. It will NOT wake an idle session after your turn ends. Call await_task(task_ids=[...]) when you need its final result and screenshots, or call cancel_task(task_id=...) to stop it."
}
```

- 单独停止后台任务用 `POST /api/chat/sessions/{sessionID}/async-tasks/{taskID}/cancel`。
- 重连后用 `GET /api/chat/sessions/{sessionID}/async-tasks?subagentIds={taskID}` 修复卡片，返回 `{"updates":[...]}`。每项同下文的 `subagent_task_updated.payload`，已过期的任务可能缺少关联字段。

## 只读详情

`GET /api/chat/sessions/{sessionID}/subagent-sessions/{subagentSessionID}` 使用主会话鉴权。仅查询 `tuka_coding_subagent`，父会话或用户不匹配返回 404。子会话在发布首条后台回执前已创建，启动时 `running` 为 true，`events` 可以为空。Daemon 重启后，未结束的子会话（包括未转后台的任务）会标记为 `running:false`、`status:interrupted`、`stopReason:daemon_restarted`，不会自动重跑。

```json
{
  "session":{
    "id":"R","title":"修复解析器","model":"selected","workspaceRoots":["/project"],
    "updatedAt":"2026-12-26T05:00:00Z","eventCount":1,"preview":"Task 修复解析器"
  },
  "running":false,
  "events":[{"id":"E","invocationId":"I2","responseId":"A","author":"tuka_coding_subagent","timestamp":"2026-12-26T05:00:00Z","parts":[{"type":"text","text":"已修复"}]}],
  "usage":{"inputTokens":100,"outputTokens":20,"totalTokens":120,"cacheHitInputTokens":100},
  "subagent":{
    "parentSessionId":"S","invocationId":"I","callId":"C","tool":"coding_agent",
    "taskId":"R","status":"succeeded","stopReason":"completed",
    "subagentAppName":"tuka_coding_subagent","changedFiles":["/project/main.go"]
  }
}
```

沿用主会话的 `session` 和 [EventView](../api/projection.go)。`preview`、`workspaceRoots`、`changedFiles` 可能省略，`usage` 无数据时为 null。未使用任务管理器时 `taskId` 为空字符串。运行时 `stopReason` 为空字符串。仅后台任务有可取消的任务卡片。

## 全局 SSE

`GET /api/chat/events` 按用户隔离。SSE 的 `event` 等于 JSON 的 `type`，`data` 为完整对象。以下各行分别是一条 data。

```jsonl
{"type":"coding_agent_progress","timestamp":"2026-12-26T05:00:00Z","payload":{"sessionId":"S","invocationId":"I","callId":"C","subagentSessionId":"R","step":0,"action":"running"}}
{"type":"coding_agent_event","timestamp":"2026-12-26T05:00:01Z","payload":{"sessionId":"S","invocationId":"I","callId":"C","subagentSessionId":"R","event":{"id":"E","invocationId":"I2","responseId":"A","author":"tuka_coding_subagent","timestamp":"2026-12-26T05:00:01Z","partial":true,"parts":[{"type":"thinking","text":"检查解析器"}]}}}
{"type":"coding_agent_usage","timestamp":"2026-12-26T05:00:02Z","payload":{"sessionId":"S","invocationId":"I","callId":"C","subagentSessionId":"R","usage":{"inputTokens":100,"outputTokens":20,"thinkingTokens":5,"cachedTokens":60,"totalTokens":120,"cacheHitInputTokens":100,"cacheHitCachedTokens":60}}}
{"type":"coding_agent_compaction","timestamp":"2026-12-26T05:00:03Z","payload":{"sessionId":"S","invocationId":"I","callId":"C","subagentSessionId":"R","compaction":{"count":1,"status":"completed","budgetBefore":90000,"budgetAfter":12000,"threshold":85000,"eventCount":30}}}
{"type":"subagent_task_updated","timestamp":"2026-12-26T05:00:00Z","payload":{"sessionId":"S","invocationId":"I","callId":"C","subagentSessionId":"R","tool":"coding_agent","taskId":"R","status":"running","completed":false,"revision":1,"result":{"task_id":"R","subagent_session_id":"R","background":true,"completed":false,"status":"running","revision":1}}}
```

- `progress` 的第 0 步为 `running`，同一步可多次推送。按步骤号更新。工具参数、结果和压缩卡片使用 `event.parts`，按主时间线的 `partial`、`reset`、`responseId` 规则合并。终态复拉详情校准。
- `usage`、`compaction` 是累计快照。可选字段见 [SubagentUsage、SubagentCompaction](../contracts/usage.go)。压缩状态为 `compacting`、`completed` 或 `failed`。
- `subagent_task_updated` 按 `taskId` 和 `revision` 合并，运行中 `result` 还可携带 `action`、`steps`、`step_records`、`usage`、`compaction`。终态 `completed:true` 时的 `result` 示例如下。同步工具事件不带任务管理器字段。下例是客户端数据；主模型通过同步返回、`await_task` 或后台通知接收的终态报告保留完整 `summary`、非空的 `changed_files` 和 `blockers`，异常结束时保留 `partial:true`、具体 `stop_reason` 和错误信息，不附逐步操作、Shell 命令、运行标识或用量统计。

```json
{
  "task_id":"R","revision":5,"background":true,"completed":true,"status":"succeeded",
  "summary":"已修复","changed_files":["/project/main.go"],
  "verification":[{"command":"check","exit_code":0}],"blockers":[],
  "steps":2,"step_records":[{"step":1,"action":"Edit /project/main.go"},{"step":2,"action":"shell: check"}],
  "partial":false,"stop_reason":"completed","run_id":"R",
  "subagent_app_name":"tuka_coding_subagent","subagent_session_id":"R",
  "usage":{"inputTokens":100,"outputTokens":20,"totalTokens":120,"cacheHitInputTokens":100},
  "compaction":null
}
```

`changed_files` 记录成功的 Write、Edit 和 apply_patch，包含移动前后的路径。shell 的文件副作用不做推断。`verification` 记录所有 shell 命令，可能有 `timed_out:true` 或 `error`，没有退出码时省略 `exit_code`。达到调用上限或底层请求超时时 `partial:true`，`stop_reason` 分别为 `max_llm_calls` 或 `timeout`。失败、取消、中断时可能只收到部分字段及错误信息。
