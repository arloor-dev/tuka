# 会话工作产物

桌面端、Web、Android 创建的普通 Tuka 会话提供三个独立的产品能力：**Plan 开关**、**方案卡片（含宽审阅区）**与**Todo 进度条**；底层不维护审批状态机，由单轮无状态参数与自然语言交互驱动。定时任务和子代理运行时不注册这组交互工具。

飞书、微信和定时任务会话（`source` 为 `feishu`、`weixin` 或 `schedule`）始终使用精简工具集，包括客户端通过 `run_sse` 续聊时。服务端不初始化 `work` 上下文；显式 `mode: "plan"` 或 `/plan` 请求返回 HTTP 400，不会降级为 Auto 执行。[渠道会话切换](feishu-and-schedules.md)只允许在同一用户的这三类会话之间进行，避免跨入口改变工具声明前缀。

- **Auto（默认）**：直接回答或执行，不为问答、查询、探索或 1–2 个文件的常规修改创建工作产物。仅在明确进入 ≥3 个实质阶段的多步执行时按需使用 `update_todos`；Auto 模式下默认不主动生成实施方案（除非用户明确要求出方案或设计文档），交付总结直接写在聊天回复正文中。
- **Plan（单轮无状态开关）**：点击输入框左侧「＋」→「计划模式」切换本地开关，或直接发送 `/plan 需求`。开启后仅在当轮 `POST /api/chat/run_sse` 请求体携带 `mode: "plan"`，并在单轮发送或加入队列后自动复位回 Auto（显式切换会话、新建对话或切换目标时同样复位）。排队消息保留发送时的模式；请求未被受理而恢复草稿时，同步恢复该消息的模式。服务端将界面开关转换为用户消息开头的独立命令 `/plan`，已有命令时不重复添加。自动添加的命令和用户消息一起保存，聊天正文与会话预览只展示原始输入。当轮用户事件带有不可变的 `mode: "plan"` 元数据，供标签、重试与回滚使用。关闭开关纯属客户端本地操作，无需服务端状态流转或额外接口调用；Plan 消息不能作为实时引导（steer）注入正在执行的 Auto 轮次。
- **方案卡片与宽审阅区**：模型通过 `write_artifact` 写入 `implementation_plan` 后，三端正文渲染方案摘要卡，点击打开宽屏/全屏审阅区（仅区分「当前版本」与「历史版本」）。
  - 「提出修改」：关闭审阅区并聚焦输入框，不自动开启 Plan 开关（若针对非最新方案且草稿为空，自动带入含 `artifact_id` 与版本号的修订提示），随后用户直接用自然语言提出修改意见。
  - 「按此方案执行 / 附注并执行」：将客户端切回 Auto 模式，并直接发送自然语言确认消息（如 `按实施方案《标题》(vN, artifact_id: <id>)开始执行。` 及可选草稿附注）；用户也可以不点按钮，直接在聊天里用自然语言确认执行。
  - 桌面端支持复制 Markdown、复制路径、定位文件与恢复副本；Web 支持引用选中文字、复制和导出 Markdown；Android 支持全屏审阅；仅在响应含 `file_path` 时显示「复制服务端路径」，默认云端和远程监听连接不提供该字段。
- **Todo 进度条**：与 Plan 完全解耦。同一轮内，每个执行过程分组展示截至该组最后一次成功的 `update_todos` 快照；后续分组继承该快照，失败的更新不会覆盖它。新用户消息开启新一轮，不继承上一轮清单。仅整个对话的最后一个执行过程在折叠栏外默认展开清单（包括全部完成或取消的清单），可手动收起。历史清单随对应执行过程折叠，展开该过程即可查看。阻塞项展示原因。

## 实现与约束

- `daemon/internal/work` 在 HTTP 交互回合中提供 `write_artifact`、`update_todos` 与 `read_artifact`：
  - `write_artifact`：写入版本化 Markdown 实施方案。传入 `id` 递增对应文档的版本号，留空 `id` 则新建文档。单次模型响应最多允许一次 `write_artifact`，避免 ADK 并行工具的状态增量互相覆盖。
  - `update_todos`：全量替换 1–24 项任务清单，校验 ID 唯一性与状态合法性（`pending`、`in_progress`、`completed`、`blocked`、`cancelled`；同时最多一项 `in_progress`；`blocked` / `cancelled` 须填 `reason`），单次模型响应最多允许一次 `update_todos`（与 `write_artifact` 独立计数），不与文档或工作模式互锁。
  - `read_artifact`：`read_artifact()` 读取当前会话最新方案，`id` 可搭配 `revision`，`page` 从 1 开始每页 8 份，`path` 读取已发布文件。
- 为保持 **Prompt Cache 前缀稳定**，Auto 与 Plan 共用相同的 `SystemInstruction` 和工具声明。`work.BeforeModel` 在系统指令中固定提供两种模式的规则。工具循环沿用原始用户消息，前台压缩保留当前调用的首条用户消息。实时引导中断后重新调用 Runner 时，新消息带上本轮的 Plan 标记。下一次独立请求重新判定模式。Plan 的只读要求由提示词约束，服务端不通过 `BeforeTool` 拦截工具调用。
- 正常续聊、工具循环和上下文压缩均不额外注入**任务清单或文档目录快照**，避免在请求末尾分叉或与较新进展冲突。未压缩历史通过 `update_todos`、`write_artifact` 调用及回执自然呈现最新状态；压缩后由摘要保留方案关键决策、约束、`artifact_id`/版本与未完成阶段，已有方案目录与正文按需通过 `read_artifact` 读取。

## 手动压缩上下文

「＋」菜单中的「压缩上下文」不会发送用户消息或消耗 Plan 开关。服务端通过 `features.manualCompaction` 声明支持，会话详情的 `canCompact` 表示有效历史中仍有可压缩的原始内容且没有未处理的交互请求，不保证当前模型支持压缩。无该字段时客户端按时间线估算。

`POST /api/chat/sessions/{sessionID}/compact` 仅受理空闲会话。返回 `202` 表示已开始，客户端通过 `run_events` 和最终会话详情同步结果。压缩期间普通消息可以排队，不接受实时引导。手动压缩不保留原始尾部轮次；若前后 Token 用量均可估算且未减少，返回 `no_compaction_savings` 终态错误，不写入新检查点。

## 跨会话复用与文件存储

- 在桌面端会话 A 打开所需版本，点「复制路径」；在同一本机 `tukad`、同一用户的会话 B 粘贴路径，即可通过 `read_artifact(path=...)` 跨会话读取，或通过 `write_artifact(source_path=...)` 显式导入为新文档。
- 仅非 Headless 的本机管理连接、默认用户可按路径读取；远程监听、共享代理不暴露本机路径。
- `<TUKA_DATA_DIR>/artifacts/v1/<owner-key>/<artifact-id>/<type>-v0001-<version-key>.md` 是 UTF-8 正文，旁边的 `.md.json` 是发布标记。先同步临时文件，再通过不覆盖的硬链接发布。
- `workArtifactVersionV1` 随事件保存版本引用，回滚自动同步回退会话目录，同一版本号再次保存也不会覆盖原文件。删除聊天不会删除正式文件；文件缺失或被外部修改时，读取会标记 `externally_modified`，本机桌面端可通过 `POST /api/chat/sessions/{sessionID}/artifacts/restore` 按已提交哈希恢复独立副本。
