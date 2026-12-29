# 三方模型 Provider 多厂商回放指南与接入规范

面向维护 `tukad` 模型适配器、接入新网关和排查工具续接失败的开发者。连接配置见[三方 Responses API](local-development.md#三方-responses-api)和 [OpenCode Go](local-development.md#opencode-go)。

**回放的验收点是工具执行后发给模型的第二个请求。** 第一个请求能流式输出、工具能执行、界面能显示思考摘要，都无法证明上游收到了续接所需的状态。对比第一轮的输出项和第二轮的输入项，逐项核对顺序、签名位置和工具结果归属。

当前链路：[流式解码](../crates/tuka-provider/src/stream.rs) → `Generation.blocks` → [Runtime 提交模型和工具事件](../crates/tuka-runtime/src/agent.rs) → [Session::project_range](../crates/tuka-runtime/src/session/projection.rs) → [message::replay_owned](../crates/tuka-harness/src/message.rs) → [协议编码](../crates/tuka-provider/src/lib.rs)。旧版 Go 桥接层只适用于[迁移前的历史版本](../crates/tuka-harness/docs/GO-REMOVAL.md)。

[Route::replay_policy](../crates/tuka-runtime/src/contract.rs) 从现有 `signed_parts` 导出 `Standard` 或 `RequireSignedCalls`。前者按原规则补配孤立回执，后者将其标为历史数据，不伪造缺少签名的调用。两种策略都按连接筛选私有块。即使无需重排，仍会校验消息并清除不属于当前连接的回放数据。已拥有的临时历史可直接移动给 `replay_owned`，借用入口 `replay_with_policy` 保留调用方的原消息。

[原生适配器](../crates/tuka-provider/src/gemini.rs)和[旧消息读取](../crates/tuka-store/src/legacy/content.rs)共用 `message::args_or_empty`。仅缺失或 JSON null 转为空对象。非空参数仍由协议适配器校验。

## 1. 先确认走哪条协议

同一个 Gemini 模型可以通过 Google 原生接口或第三方网关调用。先看实际请求路径和返回的 JSON 结构，再选择适配策略。模型名、连接显示名和 `GET /models` 的思考档位都不能确定签名格式。

| Tuka 接入路径 | 首轮应检查的字段 | 下一轮如何处理 |
| --- | --- | --- |
| 三方 Responses API、OpenCode Go | `output[]` 中的 `reasoning`、`message`、`function_call` | 按原始顺序补回推理项、正文与调用。签名按原字段路径回填到对应调用 |
| 内置 Gemini（Vertex AI、AI Studio） | `candidates[].content.parts[].thoughtSignature` | 优先回放带签名的原始 Part，保留空文本签名和 Part 边界 |
| 内置 OpenAI Responses | `reasoning.encrypted_content`、消息 `phase`、工具调用位置 | 使用 OpenAI 自己的有序回放配置。自定义 OpenAI Base URL 仍然走该配置 |
| 内置 DeepSeek | 带 ID 的明文推理项，如 `content[].text` | 使用明文推理配置，保留可回放的原始推理项 |
| 内置 Grok | 加密推理项、摘要、托管工具项 | 保留无摘要的密文，移除推理项的输出态 `status`，按 Grok 能力回放托管工具 |

表中描述的是 [Tuka 的适配配置](../crates/tuka-provider/src/lib.rs)，不保证同名模型在所有网关上都返回相同字段。三方连接要求流式 `POST /responses`。若端点只接受 `/chat/completions` 或只返回 `choices[].message.tool_calls`，需要单独适配该协议。

### Gemini 签名放在哪里

[Google 的签名示例](https://docs.cloud.google.com/gemini/platform/models/capabilities/thinking/thought-signatures)分别展示了原生 Part 和 OpenAI 兼容工具调用。原生 `streamGenerateContent` 的签名与 `functionCall` 在同一层。并行调用可能只有第一个 Part 带签名，后续步骤也可能各自获得新签名。

```json
{
  "functionCall": {"id": "c1", "name": "lookup", "args": {"key": "A"}},
  "thoughtSignature": "c2lnLTE="
}
```

通过 Responses 网关时，Tuka 识别 `function_call` 项上的三个字符串路径。必须保留上游实际返回的路径和值，不要将一份签名复制到三个位置，也不要将第一个调用的签名分发给其他调用。

- `thought_signature`
- `thoughtSignature`
- `extra_content.google.thought_signature`

这三个路径是网关适配器的白名单。其他扩展字段需要单独验证。原生 Gemini 的实现见 [gemini.rs](../crates/tuka-provider/src/gemini.rs)。

## 2. 用两个请求核对回放

以下是合成的 Responses 夹具，展示同一轮中加密推理、明文摘要和工具签名共存的情况。示例只截取与续接有关的数组，签名和密文均为占位值。

第一轮 `response.completed.response.output` 如下。

```json
[
  {"type":"reasoning","id":"r1","status":"completed","summary":[],"encrypted_content":"fixture-cipher"},
  {"type":"message","id":"m1","role":"assistant","status":"completed","phase":"commentary","content":[{"type":"output_text","text":"正在查询。","annotations":[]}]},
  {"type":"reasoning","id":"r2","summary":[{"type":"summary_text","text":"查询 A"}]},
  {"type":"function_call","id":"fc1","call_id":"c1","name":"lookup","arguments":"{\"key\":\"A\"}","extra_content":{"google":{"thought_signature":"fixture-sig"}}}
]
```

第二轮 `input` 保留此前的指令和用户消息，末尾追加以下内容。

```json
[
  {"type":"reasoning","id":"r1","summary":[],"encrypted_content":"fixture-cipher"},
  {"type":"message","id":"m1","role":"assistant","status":"completed","phase":"commentary","content":[{"type":"output_text","text":"正在查询。","annotations":[]}]},
  {"type":"reasoning","id":"r2","summary":[{"type":"summary_text","text":"查询 A"}]},
  {"type":"function_call","call_id":"c1","name":"lookup","arguments":"{\"key\":\"A\"}","extra_content":{"google":{"thought_signature":"fixture-sig"}}},
  {"type":"function_call_output","call_id":"c1","output":"{\"value\":42}"}
]
```

核对时注意三个细节。

1. `r1` 的摘要为空仍须保留密文。网关配置只去掉推理项的 `status`，保留消息的 `phase` 和原有顺序。
2. `fc1` 是输出项 ID，`c1` 才是工具调用和结果的关联键。调用名称和参数由历史中的 `Content::Call` 重建，签名随 `c1` 恢复。
3. 第二轮只有一份正文、一次调用和一份对应结果。若历史过滤掉了 `c1`，签名也必须随之消失，禁止从保存的调用位置重新生成该调用。

## 3. Responses 网关回放规范

### 请求参数

- [产品配置](../crates/tukad-rs/src/settings.rs)把三方 Responses 与 OpenCode Go 分别映射为 `Profile::Compatible` 和 `Profile::OpenCode`。两者均发 `store=false`，依靠本地历史续接。前者发送非空 `prompt_cache_key`；后者使用 `x-opencode-session` 请求头。
- [编码器](../crates/tuka-provider/src/responses/mod.rs)在 `preserve_reasoning` 开启时为这两种协议请求 `include: ["reasoning.encrypted_content"]`。这与请求展示摘要不同：两者默认不主动设置 `reasoning.summary`，但仍能展示上游实际返回的内容。「自动」省略 `reasoning`，显式选择强度时发送 `reasoning.effort`。
- [HTTP 处理](../crates/tuka-provider/src/lib.rs)将 400 / 422 交给错误分类逻辑，不会像旧网关适配器那样自动删参数重发。遇到参数拒绝先核对实际请求和错误类别；切换思考强度不会补回历史中缺失的签名。

### 思考展示与用量统计

「思考 201」来自上游报告的用量，不代表收到了可展示文字。[Decoder](../crates/tuka-provider/src/responses/decoder.rs) 分开处理流式预览、终态正文和私有回放项。

| 输入 | 三方 Responses 与 OpenCode Go 的处理 |
| --- | --- |
| `response.reasoning_text.delta` 或 `response.reasoning_summary_text.delta` | 每个输出项选先到的非空来源预览，忽略另一种来源。输出位置或摘要段号改变时分段。 |
| 终态 `reasoning` 项 | 优先用 `summary[].text`；没有摘要且没有非空密文时可用 `content[].text`。相邻思考块的展示分隔符不改变原始回放数据。 |
| 仅有 `encrypted_content`、签名或用量 | 不推断文字。只有展示增量也不能据此合成私有推理项。 |

### 流式归并与工具绑定

- `Decoder::resolve` 用 `output_index` 与已知的项 ID 对齐；终态无已知 ID 时可用数组位置。`Item::merge` 补齐前一帧有而新帧缺失的字段，**缺失和显式空值不同**。ID、类型、调用 ID、名称冲突或已完成的参数发生变化时拒绝该响应。
- `Decoder::finish` 按输出位置生成块。重复推理项按非空 ID（否则用密文）识别，后一个快照替换第一个位置上的内容。未闭合的函数调用不能执行；[wire::finish](../crates/tuka-provider/src/wire.rs) 拒绝同一批次的重复调用 ID。
- `call_item` 从当前调用重建名称和参数，核对回放项的 `call_id` 与名称，再按白名单恢复签名。消息有原生回放项时可保留 `phase`。来源附注 `Content::SourceNote` 暂存到工具结果之后，不能插在调用和回执之间。

### 持久化、隔离与预算

1. [wire::replay](../crates/tuka-provider/src/wire.rs) 将厂商数据和来源身份保存为块上的 `Replay`，随 `Change::Model` 提交。正文、思考展示和原始续接材料不是同一份数据。旧桌面记录由[存储兼容层](../crates/tuka-store/src/legacy/)处理，不是新请求的构造入口。
2. [Message::for_model](../crates/tuka-harness/src/message.rs) 在副本中清除展示引用，剥离不属于目标 `Route.provider` 的回放数据。展示用 `Content::Reasoning` 不能直接当作下一轮输入；只保留有对应私有回放数据的部分。普通文本仍能存在。不要按模型名或连接显示名推断私有数据可以共用。
3. `Message::for_ui` 去掉 `Replay` 与 `Content::Private`。不得向客户端或诊断日志直接转发原始请求、签名、密文或凭据。
4. [预算估算器](../crates/tuka-provider/src/estimate.rs) 对编码后的请求计数，为不透明数据与媒体预留空间。需要缩短历史时走[上下文压缩](context-compaction.md)，不要原地删改已提交事件或重排工具声明。

## 4. 工具调用与结果回放

先检查发给主模型的工具声明、首轮输出类型和实际执行方。同一个 `web_search` 在不同连接上走不同协议。OpenCode Go 与未启用服务端搜索的三方 Responses 通过 Tuka 的函数调用搜索，即使用另一家模型执行搜索，主模型也只收到这次函数的结果；启用了连接级 `hostedTools: ["web_search"]` 的三方 Responses 与内置 OpenAI、Grok 的主模型可以直接使用托管搜索。见[搜索装配](../crates/tukad-rs/src/settings/search.rs)和[模型配置](../crates/tukad-rs/src/settings.rs)。

| 执行方与类型 | 首轮记录 | 后续请求 |
| --- | --- | --- |
| Tuka 运行的普通函数，含命令、文件操作、借用搜索 | Responses 的 `function_call` | 相同 `call_id` 的 `function_call_output`。纯文本使用字符串，含附件时使用有序内容数组 |
| Codex OAuth 的自定义补丁工具 | `custom_tool_call`，原始补丁放在 `input` | `custom_tool_call_output`，保留 `call_id` 和执行结果。按 OAuth 路由、`apply_patch` 名称和补丁参数识别，回执按调用 ID 配对 |
| 原生 Gemini 的客户端函数 | 模型的 `functionCall` Part | 用户侧的 `functionResponse`，保留名称、ID、结构化 `response` 和有序 `parts` |
| 厂商托管工具 | 搜索、代码执行等厂商输出项或 Part | 保存厂商返回的调用与结果状态，禁止再执行或追加本地函数结果 |

### 同步函数的配对与中断恢复

以同名并行函数 A、B、C 为例，实际调用顺序是 A、B、C。结果 B 先返回，随后收到 A 和重复的 B，C 因中断没有结果。第二轮应包含下列连续记录。

```json
[
  {"type":"function_call","call_id":"a","name":"lookup","arguments":"{}"},
  {"type":"function_call","call_id":"b","name":"lookup","arguments":"{}"},
  {"type":"function_call","call_id":"c","name":"lookup","arguments":"{}"},
  {"type":"function_call_output","call_id":"a","output":"{\"value\":42}"},
  {"type":"function_call_output","call_id":"b","output":"{\"error\":\"failed\"}"},
  {"type":"function_call_output","call_id":"c","output":"{\"error\":\"aborted: tool call has no recorded result (interrupted turn or expired confirmation)\"}"}
]
```

- [内核历史对齐](../crates/tuka-harness/src/message/history.rs)按调用 ID 配对，允许结果跨多个事件。先放完同批调用，再按调用顺序放结果，之后保留用户补充文本、图片等内容。失败结果也占一个位置。同一次调用只取第一份真实结果。后续新调用显式复用 ID 时重新配对。
- 缺项只在请求副本中补 `aborted`。真实结果优先于 Tuka 自己的中断占位。已正确配对的历史保持原样，修复不修改 Session 事件。以上规则仅用于当前同步工具，未来接入异步或流式多段工具时需单独实现生命周期。
- 上游 SSE 的完成顺序可能与 `output_index` 不同。Responses 在还原调用位置后，再按实际出站调用顺序排列同批结果。Gemini 保持签名在原 Part 上。详见 [Google 并行函数规则](https://docs.cloud.google.com/gemini/platform/models/capabilities/thinking/thought-signatures)、[DeepSeek 工具配对](https://api-docs.deepseek.com/guides/tool_calls/)和 [OpenAI 函数调用](https://developers.openai.com/api/docs/guides/function-calling)。
- 压缩后只剩结果时，Responses 沿用最小历史调用恢复 ID 和名称。原生 Gemini 无法恢复原签名，改用带 `[tool_result]` 标记的历史数据保留原结果，避免伪造签名。孤立结果不得插入另一批调用与结果之间。
- `Output.media` 中的附件随所属调用传递。Responses 先写 `input_text`，再依次写 `input_image` 或 `input_file`。Codex 补丁结果只支持文本。图片与文件单独预留上下文预算。子代理临时截图不作为持久附件回放。

### 托管工具的状态与厂商边界

| 路径 | 需要保留的状态与约束 |
| --- | --- |
| [OpenAI Responses](https://developers.openai.com/api/docs/guides/conversation-state) | 无状态续接保留可回放输出项。Tuka 支持的 `web_search_call` 保留 ID、`action`、来源和位置。界面上的引用链接无法替代搜索项 |
| [DeepSeek Responses](https://api-docs.deepseek.com/guides/responses_api/) | 原样传回已收到的 `web_search_call` 以便上游恢复搜索结果。是否能声明托管搜索取决于实际模型 |
| [Grok](https://docs.grok.com/developers/tools/advanced-usage) | 保留 Web、X 搜索和代码解释器的调用项、已返回的密文与结果。部分 X 搜索和视觉工具以 `custom_tool_call` 返回，由 Grok 执行。只接收适配器认识的托管类型 |
| [Gemini 原生 Part](https://docs.cloud.google.com/gemini-enterprise-agent-platform/reference/rest/Shared.Types/Content) | 即使整轮没有签名也保存 `toolCall`、`toolResponse`、`executableCode`、`codeExecutionResult`，保留相邻文本边界。[Gemini 编码器](../crates/tuka-provider/src/gemini.rs)在 Developer 路由回放原始 Part；Vertex 路由出站时排除前两种，保留代码和结果，历史封装不变 |
| [Claude 原生 Messages](https://platform.claude.com/docs/en/agents-and-tools/tool-use/web-search-tool) | 新增原生适配器时需按原顺序保留 `server_tool_use`、`web_search_tool_result`、加密内容和引用索引。当前仓库未实现原生 Messages 接入，Claude 经网关时按实际 Responses 契约验收 |

### 空答与托管搜索续跑

[wire::finish](../crates/tuka-provider/src/wire.rs) 根据**本次生成**分类：有非空正文或本地调用时为 `Answer`；否则优先识别托管工具 `Search`，其次是纯思考 `Thought`，最后是 `Empty`。这与传输失败后重试同一次请求不同。

- [Engine](../crates/tuka-harness/src/engine.rs) 在模型事件提交后才决定续跑。`Empty` 和 `Search` 共享连续两次续跑额度，第 3 次仍属于这两类则返回 `Exhausted`。连续纯思考有独立保护。续跑不领取下一条普通输入，也不会重做上一批工具。
- 三方连接实际声明 `web_search` 且 `sources` 仅为 `doubao` 时，[来源解析](../crates/tuka-provider/src/responses/sources.rs)还会检查托管搜索后正文为空、终条含有效 URL 引用等条件。满足条件时使用临时检索材料续答，不能从过去的来源附注重新触发。
- [Agent::finish_request](../crates/tuka-runtime/src/agent/generation.rs) 只在配置了续写提示、没有其他尾部消息或上下文且历史以 Assistant 消息结束时追加通用续写提示，不把它写成用户输入。

## 5. 新增厂商或字段时如何验收

1. 用本地模拟网关构造首轮 SSE 和第二轮请求预期。记录字段路径、事件阶段、空值和 ID 关系，用合成值替换真实输入与凭据。先证明当前实现会漏掉哪一项。
2. 在 [Profile](../crates/tuka-provider/src/lib.rs) 核对连接身份与协议，在 [Decoder](../crates/tuka-provider/src/responses/decoder.rs) 检查采集和归并，在 [Responses 编码器](../crates/tuka-provider/src/responses/mod.rs) 检查出站过滤。新增字段同时验证 `for_ui` 不泄露私有数据。
3. 对照上面的两个数组，断言第二个 HTTP 请求的实际 JSON。再测试并行调用、下一次工具调用、下一条用户消息和子代理。至少验证一种失败路径，例如过滤已签名调用或拒绝跨连接回放。
4. 分开记录本地夹具和真实端点的验证结果。实测时使用无副作用的工具及合成输入，只记录模型、协议、字段是否存在、顺序和结果。不要提交真实密钥、签名、密文或会话记录。

在仓库根目录执行以下定向回归。

```bash
python3 scripts/build-tukad.py test -- -p tuka-provider
cargo test --locked --manifest-path crates/tuka-harness/Cargo.toml --test replay
```

| 症状 | Rust 回归入口 |
| --- | --- |
| 并行结果错位、迟到结果替换了真实回执 | [replay.rs](../crates/tuka-harness/tests/replay.rs)：`mixed_blocks`、`late_real_result_replaces_only_an_abort` |
| 缺签名、跨连接泄漏、OAuth 缓存键不一致 | [stream.rs](../crates/tuka-provider/src/stream.rs)：`signed_and_stateless_replay_stays_with_the_connection` |
| 增量重复、摘要段落错位或稀疏终帧串用参数 | [decoder.rs](../crates/tuka-provider/src/responses/decoder.rs)：`gateway_previews_use_one_source_per_reasoning_item`、`summary_boundaries_match_live_and_committed_display_without_changing_replay`、`sparse_stream_never_rebinds_call_arguments` |
| 搜索来源或原生 Part 丢失 | [Responses](../crates/tuka-provider/src/responses/decoder.rs)：`completed_search_keeps_only_bounded_sources`；[Gemini](../crates/tuka-provider/src/gemini.rs)：`empty_estimate_and_grounded_call_replay` |
