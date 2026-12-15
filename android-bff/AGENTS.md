# android-bff

接口清单、环境变量和本地运行见 [README.md](README.md)。

## 当前 Tuka 代理

- `/api/agent/tuka/*path` 是 Android 默认云端 AI 入口。校验移动登录态后，由服务端使用 `TUKA_DEFAULT_URL` / `TUKA_DEFAULT_TOKEN` 并附带 `X-Tuke-User-ID`（移动端登录用户的 `user_id`）转发至 `tukad`。自定义目标由 App 直连。接口示例见 [README](README.md)。
- 当前 `tukad` 允许未绑定飞书的定时任务在本地运行。客户端能力不能从下方兼容路由的存在推断。

## 旧 `tuke` 兼容接口（不含 `/api/agent/tuka/*`）

- `/api/agent/*` 代理到 tuke（`/api/chat/*`），转发时附带 `X-Tuke-User-ID`（移动端登录用户的 user_id）以及 `TUKE_INTERNAL_API_KEY` 配置的内部 Bearer；上游地址用 `TUKE_AGENT_URL`，默认 `http://127.0.0.1:8080`。缺少内部密钥时拒绝启动。
- `GET /api/agent/skills`、`GET /api/agent/skills/:name` 只读转发到 tuke `/api/chat/skills*`。写接口在 `web/` 兼容层，当前 Web 设置页没有技能管理入口。
- `GET/DELETE /api/agent/feishu/bind` 转发到 tuke `/api/chat/feishu/bind`。绑定确认（POST + token）只在 Web：飞书私聊 /bind 打开确认页。
- `GET/POST /api/agent/schedules`、`GET/PUT/DELETE /api/agent/schedules/:id`、`POST /api/agent/schedules/:id/run` 转发到 tuke `/api/chat/schedules*`。绑定要求和执行行为由旧 `tuke` 上游决定。
- `GET /api/agent/memories`、`GET/PUT/DELETE /api/agent/memories/files/*path` 转发到 tuke `/api/chat/memories*`。路径只接受 `notes/<name>.md`（不含 `/ \ : 控制字符`、不以 `.` 开头、≤200 字节），用 `path_segments_mut().push` 重新编码，不能用表单编码（空格会变成 `+`）。
- `POST/DELETE /api/agent/sessions/:session_id/share` 转发到 tuke `/api/chat/sessions/{id}/share`。POST 按会话幂等返回 `{token,url,createdAt}`，`url` 指向 Web `/share/{token}`；DELETE 幂等 204。
- `POST /api/agent/run_sse` 为 SSE 流式转发。客户端断连后上游 run 仍继续，用 `GET /api/agent/sessions/:session_id/run_events?cursor=...` 增量恢复临时 event 流，结束后再 getSession 对齐持久结果。`POST /api/agent/sessions/:session_id/cancel` 取消当前 run（幂等 204）。
- `PATCH /api/agent/sessions/:session_id` 可更新 `title` 和/或 `starred`；`GET /api/agent/sessions?starred=true` 只返回已收藏会话。
