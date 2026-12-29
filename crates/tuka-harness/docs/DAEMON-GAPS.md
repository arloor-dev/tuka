# Rust tukad 产品迁移差距

[路线图](RUNTIME-ROADMAP.md) · [取舍和联调证据](DECISIONS.md)

对照 [Go 主路由](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/server.go)、[共享运行路由](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/session_runs.go)、[Desktop](../../../desktop/src/api/client.rs)、[Android](../../../android/app/src/main/java/com/arloor/tuka/core/agent/AgentRepository.kt) 与 [Rust 路由](../../tukad-rs/src/api.rs)。按实际消费者分组，`/` 相对 `/api/chat`，明确列出的绝对路径除外。GET 包括已登记的 HEAD。① 独立实现 ② 模块验证 ③ 真实客户端 ④ 产品等价 ⑤ 可删 Go。数字只覆盖证据栏列明的范围。空缺表示尚无该层证据，③D 指现有 Desktop，③A 指现有 Android。本表归档 E105 前的证据和差异，未逐项签署④。按产品所有者批准的最终标准，⑤ 由[移除记录](GO-REMOVAL.md)独立判定，表中未单独验证的边界不再自动构成阻塞。

| 入口与能力 | 独立证据 | 原核对范围与边界 |
|---|---|---|
| `tukad` 进程、`GET /healthz`（绝对）、`GET /capabilities`、`POST /instance/restart` | ①②③D 托管启动、鉴权、EOF、重开、版本化信封、空配置、主动重启 | ①② 无头启动、实例鉴权、私有发现文件、数据库命令。① 配对及控制命令。E91–92 ①②③D 同目录托管、登录环境和 shell。E97 ①②③D 单横参数、配对 CLI。缺 Windows 环境、外部守护与授权边角 |
| `GET /models`、`GET /model-catalog`、`POST /settings/models`、`PUT /settings/model-choice` | ①②③D 第三方目录、同连接切换、会话及默认选择、重启、子模型 | ③A 已验证同连接切换与思考等级。E94 ①②③D 小窗口/图片历史拒绝与原模型重试。缺内置协议差异与多窗口热更新。E86 ①②③D 自定义目录离线双向复用已验 |
| `GET PUT /settings`、`GET /settings/opencode-go/usage` | ①②③D 从空配置增改删第三方连接、切换工作区、子代理与记忆设置。①② 修订冲突和凭据隔离 | ③D 搜索路由切换。E87 ①② 缺省顺序、环境覆盖和脱敏回显。仍缺各内置协议、渠道、远程管理、用量联调 |
| `GET /auth/openai/status`、`GET /auth/openai/usage`、`POST /auth/openai/{start,complete,switch,cancel,logout}` | ①② 本机与远程回调、OIDC、PKCE、按账号刷新、撤销和用量。③D 合成账号、取消、拒绝回调及切换 | 真实签发方、远程 Desktop、Windows ACL、对端撤销和真实额度未验 |
| `GET /mcp/servers`、`POST /mcp/servers/import`、`GET PUT DELETE /mcp/servers/{id}`、`GET …/tools`、`POST …/{enable,disable,test,refresh}`、`PUT …/disabled-tools` | ①② 工具发现、调用、脱敏。③D 管理 API、启用停用、按工具禁用、stdio 调用和进程回收 | E100 ①②③D 旧信任配置、冷缓存、两向续聊，2026-07-28 与旧协商。待主动订阅、远端授权联调 |
| `GET POST /projects`、`PUT DELETE /projects/{id}`、`GET /workspace`、`GET /workspace/{directories,files,file,git,diff}` | ①② 已授权根、项目、缩略图、普通 Git，② linked worktree 和子模块指针，③D 项目创建、Git 状态、Diff 与文本预览 | 大仓库、异常元数据、重命名与移动端 |
| `GET /events`、`POST /run_sse`、`POST /submissions`、`GET /pending-sessions`、`GET /operations/{op}`、`POST /operations/{op}/cancel` | ①②③D 共享提交与增量正文。③A E84 旧流、共享提交、未建会话重启恢复 | ③A 进程重启已验。E98 ③A③D Relay 同会话交替续聊。缺跨端并发与公网断流 |
| `GET /sessions/{id}/{run-state,run-stream,run_events}`、`POST …/{queue-actions,steer,cancel,compact}` | ①②③D 增量、流中取消、压缩续聊。③A 队列暂停恢复、取消、压缩 | E95–96 ③D 旧模式及共享模式流中引导、前台 Shell 打断。E99 ② 暂停队列手动压缩，③D 带运行中任务切换及压缩。仍需冷启动游标与跨端交互 |
| 原库历史续聊及回退 | ①② 原表事务、撤回、旁聊、旧快照。③D Go → Rust → Go 同库交接、工具往返、原有请求前缀相同、压缩续聊 | E90 ①②③D 合成 SQLCipher 4 双向续聊及原位改名、删除、维护。仍缺实际密钥保管、在途状态、③A 原库接手 |
| `GET /questions`、`POST /sessions/{id}/questions/{request}/answer` | ①②③D 模拟和真实模型选择题，E78 两向接手等待并回答，E79 已接受回答启动恢复 | ③A E85 停服重开、自定义回答已验。缺中途崩溃、批量问题 |
| `GET /sessions`、`GET PATCH DELETE /sessions/{id}`、`PATCH …/navigation`、`GET …/export`、`POST …/rollback`、`GET POST …/side-chats` | ①②③D 对话详情、重开、旁聊创建和列举，E88 异步标题、手工改名和迟到响应。③A E84 侧聊与历史回滚 | E90 ③D 标题搜索、删除与 Markdown 导出同样本一致。仍需核对其他历史格式 |
| `GET /sessions/{id}/async-tasks`、`GET …/async-tasks/{tid}/output[/raw]`、`POST …/async-tasks/{tid}/cancel`、`GET …/shell-output`、`GET …/subagent-sessions/{child}` | ①②③D Coding 调用回执、后台 Shell 与列表，E80 双向恢复 shell 输出和前台 Coding 子会话，E81 双向原始长日志、分页和导出 | ③A E85 同轮 3 任务、输出与终态已验。缺前后台切换、设备任务证据与压力回收 |
| `POST /sessions/{id}/artifacts/restore`、`GET /memories`、`GET /memories/search`、`GET PUT DELETE /memories/files/{path...}` | ①②③D 原布局、写入、外部编辑后恢复副本、旧记忆事务、重开及删除，E82 原库双向引用、修订、Todo 与回滚 | E97 ③D 写入暂停与 Todo 可用。缺早期状态字段、跨端路径隔离及多来源 |
| `POST /media`、`GET /media/{id}`、`POST /media-ticket`、`GET /image_proxy` | ①② 上传、引用、票据及图片代理。③D E83 原库图片导入、双向续聊及模型拒收 | E98 ③A Relay 上传及预览。E101 ①② v2 长边缓存、旧尺寸、图片与文档重开。E102 ② 路径鉴权。缺真实 PDF 与旧 EXIF 样本 |
| `POST /api/browser/tasks`、`POST /api/computer/tasks`（绝对）、`GET /control-runs` | ①② 可选进程控制器、截图转交。③D mac-ctl doctor、Edge 扩展对话和直接任务、运行列表、临时截图及重开后回读 | E102 ③D 断线重连与非读取重试。E103–104 ①②③D 执行日志、接管取消、无扩展附着及临时档案截图。缺系统写操作与授权、Windows |
| `GET POST /terminals`、`GET /terminals/{id}/stream`、`POST …/{input,resize}`、`DELETE /terminals/{id}` | ①②③D 远端 PTY V2、重连、输入、尺寸、退出及回放 | 与 Go 一致，V1 仅支持列表。待验证 Windows 实机与③A |
| `GET /remote/status`、`GET /remote/devices`、`DELETE /remote/devices/{id}`、`POST /remote/token/{reveal,rotate}` | ①③D LAN、令牌轮换、Relay V2 身份与隧道、一次性配对、重连、撤销、HTTP/2 | E98 ③A CLI 链接导入、内层 TLS、读写。缺全部管理边界和公网断流 |
| `GET /feishu/status`、`GET POST DELETE /feishu/bind` | ① 飞书长连接、账号授权、卡片、内容引用和去重。③D 模拟平台绑定、问答、群话题隔离、记忆、定时推送、解绑 | 外部平台及图片、多端卡片、旧库重启 |
| `GET /weixin/status`、`POST /weixin/login/start`、`GET /weixin/login/status`、`POST /weixin/login/verify`、`POST /weixin/reconnect`、`DELETE /weixin/account` | ①② iLink、账号、投递记录和定时推送。③D 隔离扫码验证码、长轮询、错发者与重复 ID、问答、冷却、重启、续聊、解绑 | 外部微信服务、媒体往返和断线交接 |
| `GET POST /schedules`、`GET PUT DELETE /schedules/{id}`、`POST …/run` | ①② 日、工作日、每周、时区、自动认领、来源权限、迟到结果、队列跳过。③D 创建、手动触发、开会话、飞书与微信模拟投递、删除 | E98 ③A Relay 日任务增改查删。待原库交接 |
| 可选 APMPlus 追踪和指标 | E89 ①② 隔离 OTLP/gRPC 接收器、内容关闭、退出导出 | 子代理、压缩、异常诊断与实际接收端，显式文件关闭正文和地址脱敏差异待审 |

## 移除结果

D04–D05 已完成。经用户确认，旧 Go 宿主和临时兼容层均已删除。静态资源、独立 Relay 和删除后的验证结果见[移除记录](GO-REMOVAL.md)。

## 行为审核记录

- E68 / E102 用户审核要求保留 Go 行为。扩展端瞬时 CDP 断连恢复控制权后重试一次，包括写操作。超时仅对读取重试，写操作返回原提示。保留原有响应丢失时可能重复执行的风险。
- E101 / E102 用户审核要求保持原版鉴权和路径范围。产品 HTTP 的 JSON 路径导入对已鉴权客户端接受宿主可读的普通文件（含绝对路径和相对路径），仍遵守大小和媒体类型校验。无头合成验证已通过，模型工具授权不变。
- E69 / E103 控制日志已接入工具、命令尝试、用量及结束记录，采用旧版敏感信息过滤并剔除 CDP 连接。宿主辅助指令、压缩统计细项尚待对齐。
