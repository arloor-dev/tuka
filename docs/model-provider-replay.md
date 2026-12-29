# 三方模型 Provider 多厂商回放指南与接入规范

面向维护 `tukad` 模型适配器、接入新网关和排查工具续接失败的开发者。连接配置见[三方 Responses API](local-development.md#三方-responses-api)和 [OpenCode Go](local-development.md#opencode-go)。

**回放的验收点是工具执行后发给模型的第二个请求。** 第一个请求能流式输出、工具能执行、界面能显示思考摘要，都无法证明上游收到了续接所需的状态。对比第一轮的输出项和第二轮的输入项，逐项核对顺序、签名位置和工具结果归属。

现行代码见 [Responses](../crates/tuka-provider/src/responses/mod.rs)、[Gemini](../crates/tuka-provider/src/gemini.rs)和 [Runtime](../crates/tuka-runtime/src/agent.rs)。下文的 Go 代码链接固定在历史版本，用于解释已有会话的协议来源。

## 1. 先确认走哪条协议

同一个 Gemini 模型可以通过 Google 原生接口或第三方网关调用。先看实际请求路径和返回的 JSON 结构，再选择适配策略。模型名、连接显示名和 `GET /models` 的思考档位都不能确定签名格式。

| Tuka 接入路径 | 首轮应检查的字段 | 下一轮如何处理 |
| --- | --- | --- |
| 三方 Responses API、OpenCode Go | `output[]` 中的 `reasoning`、`message`、`function_call` | 按原始顺序补回推理项、正文与调用。签名按原字段路径回填到对应调用 |
| 内置 Gemini（Vertex AI、AI Studio） | `candidates[].content.parts[].thoughtSignature` | 优先回放带签名的原始 Part，保留空文本签名和 Part 边界 |
| 内置 OpenAI Responses | `reasoning.encrypted_content`、消息 `phase`、工具调用位置 | 使用 OpenAI 自己的有序回放配置。自定义 OpenAI Base URL 仍然走该配置 |
| 内置 DeepSeek | 带 ID 的明文推理项，如 `content[].text` | 使用明文推理配置，保留可回放的原始推理项 |
| 内置 Grok | 加密推理项、摘要、托管工具项 | 保留无摘要的密文，移除推理项的输出态 `status`，按 Grok 能力回放托管工具 |

表中描述的是 [Tuka 的适配配置](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/openairesponses/backend.go)，不保证同名模型在所有网关上都返回相同字段。三方连接要求流式 `POST /responses`。若端点只接受 `/chat/completions` 或只返回 `choices[].message.tool_calls`，需要单独适配该协议。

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

这三个路径是网关适配器的白名单。其他扩展字段需要单独验证。原生 Gemini 的实现见 [gemini.go](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/gemini/gemini.go)。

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
2. `fc1` 是输出项 ID，`c1` 才是工具调用和结果的关联键。调用名称和参数由 ADK 历史重建，签名随 `c1` 恢复。
3. 第二轮只有一份正文、一次调用和一份对应结果。若历史过滤掉了 `c1`，签名也必须随之消失，禁止从保存的调用位置重新生成该调用。

## 3. Responses 网关回放规范

### 请求与参数协商

- 三方连接与 OpenCode Go 使用 `store=false`，由客户端发送有效历史。主会话和多步子代理开启 `PreserveItems`。思考强度控制本次生成，切换到自动或关闭时仍需保留历史签名。
- [OpenAI 的无状态回放说明](https://developers.openai.com/api/docs/guides/reasoning)指出，当前官方接口在无状态模式下默认返回加密推理。为兼容仍需显式请求的网关，Tuka 会发送 `include: ["reasoning.encrypted_content"]`。标题等不保存续接项的任务无需请求该字段。
- 主会话明确选择低、中、高等思考强度时，同时发送 `reasoning.effort` 和 `reasoning.summary: "auto"`。「自动」省略整个 `reasoning` 对象，「关闭」只发 `effort: "none"`。标题、上下文压缩和子代理不主动请求展示摘要。
- 流开始前收到非上下文溢出的 HTTP 400 或 422 时，网关适配器一次性移除已发送的 `reasoning.summary`、`include: ["reasoning.encrypted_content"]` 和 `prompt_cache_key`，保留思考强度、历史和工具。没有这些可选参数就不重试。仅在重试成功后，当前后端实例才按模型记住降级结果。
- 三方连接收到普通 400 时，不能仅凭用户选择了思考强度就归因于该参数。只有实际发送了强度且上游 `error.param` 指向 `reasoning.effort` 或 `reasoning_effort` 时，才建议改回自动。

### 思考展示与用量统计

「思考 201」来自 `usage.output_tokens_details.reasoning_tokens`。这个数字只说明上游报告的用量。要显示思考正文，还要有上游提供的可展示文本。旧会话缺少的展示事件不会从已保存的回放数据中补造。

| 上游事件或字段 | 三方 Responses 与 OpenCode Go 的展示行为 |
| --- | --- |
| `response.reasoning_text.delta` | 实时显示网关发来的明文思考增量 |
| `response.reasoning_summary_text.delta` | 实时显示摘要增量。对同一输出项，明文和摘要采用先到达的非空来源，避免重复 |
| `response.reasoning_summary_text.done`、`response.reasoning_summary_part.done` | 按 `summary_index` 核对已展示的摘要。完整文本以已展示文本开头时，只补缺少的后缀 |
| `response.output_item.done` 或 `response.completed` 中的 `reasoning.summary[]` | 未发增量也可展示摘要。多个摘要段落分开显示，重复快照不重复追加。终态改写已展示的前缀时保留先前文本 |
| 仅有 `reasoning.content[]`、`encrypted_content`、工具签名或用量 | 不生成思考正文。不要从回放对象、密文或 Token 数推测文本 |

[网关适配器](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/openairesponses/gateway.go)按输出项独立去重。[ADK 桥接层](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/adkbridge/bridge.go)把展示增量写成 `Thought: true` 的 Part。[API 投影](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/projection.go)将其转换为 `type: "thinking"`，实时 SSE 提供增量，会话历史保留最终文本。`DisplaySafeThinkingSummaryMetadataKey` 只标记摘要，投影层不依赖这个标记来判断是否展示。因此适配器必须明确选择可展示字段。

### 流式归并与工具绑定

| 场景 | 必须满足的行为 |
| --- | --- |
| `response.output_item.added`、`.done` 和 `response.completed` 内容不齐 | 按 `output_index` 记录位置，用稳定的项 ID 关联终态快照。终态工具项缺少 ID 时，可按已完成的 `call_id` 找回原位置。签名可能只出现在其中一个阶段 |
| 同一推理项先有密文，后有摘要，或顺序相反 | 合并互补字段，保留已有的非空 `encrypted_content`、`summary` 和 `content`。两个不同的非空项 ID 不得合并 |
| 只有明文或只有密文 | 支持非空 `summary[]`、`content[]` 和单独的 `encrypted_content`。无 ID 的明文项按位置保留，即使两项内容相同 |
| 正文和调用交错，或并行调用乱序完成 | 按上游输出位置回放，保留消息 `phase`。相同 `call_id` 只执行一次。已完成的调用仍可接收终态补发的签名 |
| 同轮返回搜索来源和本地工具调用 | 保留原生 `web_search_call` 和正文的位置。Tuka 补充的 `SourceNote` 在整批工具结果排序完成后只发送一次，不插在调用和结果之间，否则方舟可能返回 `400 InvalidParameter`。见 [TestGatewaySearchSourcesAfterToolOutput](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/openairesponses/gateway_test.go) |
| 历史过滤、参数更新 | 回放时按 `call_id` 找到仍存在的 ADK 调用，只附加允许的签名字段。禁止用上游扩展覆盖调用名、参数或结果 |
| 只有 `reasoning_text.delta`，最终没有可回放的推理项 | 当前适配器不会从展示增量合成推理项或签名。若网关要求回传这类数据，需要先明确其输入契约并补充夹具 |

### 持久化、隔离与预算

1. [Responses 适配器](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/openairesponses/backend.go)在 `EventResponseDone` 汇总 `OpaqueItems`。[ADK 桥接层](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/adkbridge/bridge.go)把连接身份和这些项封装到 `genai.Part.ThoughtSignature`，优先挂到首个工具调用。即使整轮没有正文，也要保留有效状态。这里的 `ThoughtSignature` 是 Tuka 内部存储载体，不能直接填入厂商的签名字段。
2. 下一次调用从历史还原 `Message.RawItems` 和 `ReplayProvider`。三方连接按持久连接 ID 隔离，发送前拒绝来源不匹配的历史。不得按模型名或显示名把历史转交给另一连接。旧会话缺失的签名无法从正文推导。
3. 只在请求副本上规范化历史，避免回写已发送的前缀。需要释放上下文时走[上下文压缩](context-compaction.md)。勿为兼容某个网关动态增删工具声明或改写系统提示词。
4. `ReplayReasoningText` 控制明文推理项的回放，`ExposeReasoningText` 控制明文增量的展示。只向客户端发送选定的展示文本，禁止直接转发 `OpaqueItems`、签名、密文或完整请求体。诊断日志和公开测试数据不得包含真实思考内容或凭据。
5. `PromptInput` 和出站请求共用回放规范化逻辑。明文摘要和推理正文计入文本预算，密文和保留调用的签名按不透明项预留，正文与工具参数只计一次。详见[预算估算器](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/contextusage/estimate.go)。

## 4. 工具调用与结果回放

先检查发给主模型的工具声明、首轮输出类型和实际执行方。同一个 `web_search` 在不同连接上走不同协议。OpenCode Go 与未启用服务端搜索的三方 Responses 通过 Tuka 的函数调用搜索，即使用另一家模型执行搜索，主模型也只收到这次函数的结果；启用了连接级 `hostedTools: ["web_search"]` 的三方 Responses 与内置 OpenAI、Grok 的主模型可以直接使用托管搜索。见[搜索装配](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/harness/runtime_builder.go)和[模型配置](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/cmd/tukad/config.go)。

| 执行方与类型 | 首轮记录 | 后续请求 |
| --- | --- | --- |
| Tuka 运行的普通函数，含命令、文件操作、借用搜索 | Responses 的 `function_call` | 相同 `call_id` 的 `function_call_output`。纯文本使用字符串，含附件时使用有序内容数组 |
| Codex OAuth 的自定义补丁工具 | `custom_tool_call`，原始补丁放在 `input` | `custom_tool_call_output`，保留 `call_id` 和执行结果。按实际调用类型匹配，不能仅凭名字把历史 JSON 函数改成自定义工具 |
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

- [桥接层](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/adkbridge/history.go)按调用 ID 配对，允许结果跨多个事件。先放完同批调用，再按调用顺序放结果，之后保留用户补充文本、图片等内容。失败结果也占一个位置。同一次调用只取第一份真实结果。后续新调用显式复用 ID 时重新配对。
- 缺项只在请求副本中补 `aborted`。真实结果优先于 Tuka 自己的中断占位。已正确配对的历史保持原样，修复不修改 Session 事件。以上规则仅用于当前同步工具，未来接入异步或流式多段工具时需单独实现生命周期。
- 上游 SSE 的完成顺序可能与 `output_index` 不同。Responses 在还原调用位置后，再按实际出站调用顺序排列同批结果。Gemini 保持签名在原 Part 上。详见 [Google 并行函数规则](https://docs.cloud.google.com/gemini/platform/models/capabilities/thinking/thought-signatures)、[DeepSeek 工具配对](https://api-docs.deepseek.com/guides/tool_calls/)和 [OpenAI 函数调用](https://developers.openai.com/api/docs/guides/function-calling)。
- 压缩后只剩结果时，Responses 沿用最小历史调用恢复 ID 和名称。原生 Gemini 无法恢复原签名，改用带 `[tool_result]` 标记的历史数据保留原结果，避免伪造签名。孤立结果不得插入另一批调用与结果之间。
- 显式提供的 `FunctionResponse.Parts` 随所属调用传递。Responses 先写 `input_text`，再依次写 `input_image` 或 `input_file`。DeepSeek 仅接收文本和图片，其他附件明确报错。Codex 补丁结果只支持文本。图片与文件单独预留上下文预算。子代理临时截图仍走原来的注入流程。

### 托管工具的状态与厂商边界

| 路径 | 需要保留的状态与约束 |
| --- | --- |
| [OpenAI Responses](https://developers.openai.com/api/docs/guides/conversation-state) | 无状态续接保留可回放输出项。Tuka 支持的 `web_search_call` 保留 ID、`action`、来源和位置。界面上的引用链接无法替代搜索项 |
| [DeepSeek Responses](https://api-docs.deepseek.com/guides/responses_api/) | 原样传回已收到的 `web_search_call` 以便上游恢复搜索结果。是否能声明托管搜索取决于实际模型 |
| [Grok](https://docs.grok.com/developers/tools/advanced-usage) | 保留 Web、X 搜索和代码解释器的调用项、已返回的密文与结果。部分 X 搜索和视觉工具以 `custom_tool_call` 返回，由 Grok 执行。只接收适配器认识的托管类型 |
| [Gemini 原生 Part](https://docs.cloud.google.com/gemini-enterprise-agent-platform/reference/rest/Shared.Types/Content) | 即使整轮没有签名也保存 `toolCall`、`toolResponse`、`executableCode`、`codeExecutionResult`，保留相邻文本边界。当前 Go SDK v1.77 的 AI Studio 接口可回传上述四种 Part。Vertex 输入不接受前两种，出站时排除它们，保留代码和结果，历史封装不变 |
| [Claude 原生 Messages](https://platform.claude.com/docs/en/agents-and-tools/tool-use/web-search-tool) | 新增原生适配器时需按原顺序保留 `server_tool_use`、`web_search_tool_result`、加密内容和引用索引。当前仓库未实现原生 Messages 接入，Claude 经网关时按实际 Responses 契约验收 |

流式归并时按原位置、类型和稳定标识核对快照。后发快照可以补充或更新非空字段，缺省或空的结果数组和密文不能覆盖已有内容。保留同一搜索动作先前给出的来源。不同的非空 ID、调用 ID、工具名或类型之间严禁借用密文。不要把托管结果中的私有字段直接转成展示事件、日志或提示词。

### 第三方 Responses 空答续跑

主对话和侧聊复用同一个主 Agent，按**本次模型调用**而不是整轮累计文本识别两类空答：

- **完全空答**：第三方 [Responses 解码器](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/openairesponses/backend.go)确认成功完成，无拒答、不完整状态、工具执行或可回放内容，且桥接层得到的 ADK `Parts` 数量为零。即使上一模型步骤播报了进度、执行过工具，或本次有输出 token 计数，也不视为最终答案。续跑只重新请求模型，保留工具结果，不重新执行上一条工具、不插入用户消息。见[主对话与侧聊回归](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/empty_continuation_test.go)。
- **豆包托管搜索空终条**：仅在实际声明 `web_search(sources=["doubao"])` 时，[搜索解码器](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/openairesponses/doubao.go)才识别这种空答：搜索和响应成功完成，搜索后的 assistant 终条只有空白 `output_text` 和有效 URL 注解，且没有正文增量、非空完成帧、拒答或本地函数调用。搜索前的进度仍是可展示、可持久化的模型步骤。

两类空答共享同一个连续续跑上限：

- [执行驱动](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/adkcontextcompact/continuation/flow.go)先交给 Tuka Runner 保存，再核对会话尾事件。[Rust Engine](../crates/tuka-harness/src/engine.rs)决定是否在同一 invocation 内再次生成。最多连续续跑两次，第 3 次仍为空则报错。普通工具循环、纯思考保护和 `MaxLLMCalls` 也由同一执行内核处理。
- **渠道与最终输出判断使用 `continuation.IsFinalResponse`，兜底文本也要排除 `continuation.Pending`**。上游 `session.Event.IsFinalResponse()` 仍按单个模型步骤判定。`tuka.model_continuation` 仅标识中间事件，回读历史不触发续跑。
- [请求适配](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/adkbridge/search_continuation.go)只在下一次请求副本中将来源附注替换为完整检索资料。重复 URL 的不同摘要原序保留，不写入签名、元数据或压缩前缀。真实引导消息优先于通用续写尾句。预算测量使用完整输入。
- 原版 ADK 升级时核对[请求投影清单](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/adkcontextcompact/continuation/model.go)、回调和事件写入时机。回归覆盖 [Flow 隔离](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/adkcontextcompact/continuation/flow_test.go)、[压缩与实时引导](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/adkbridge/search_continuation_test.go)和 [Runner / SQLite / SSE](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/doubao_continuation_test.go)。

## 5. 新增厂商或字段时如何验收

1. 用本地模拟网关构造首轮 SSE 和第二轮请求预期。记录字段路径、事件阶段、空值和 ID 关系，用合成值替换真实输入与凭据。先证明当前实现会漏掉哪一项。
2. 在 [ProviderProfile](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/openairesponses/backend.go) 核对加密项、明文回放、展示、有序回放和输出字段过滤能力。只改 `ThinkingReplay` 描述不会改变请求。新增签名路径时同时检查 [gateway.go](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/openairesponses/gateway.go) 的采集与恢复白名单。
3. 对照上面的两个数组，断言第二个 HTTP 请求的实际 JSON。再测试并行调用、下一次工具调用、下一条用户消息和子代理。至少验证一种失败路径，例如过滤已签名调用或拒绝跨连接回放。
4. 分开记录本地夹具和真实端点的验证结果。实测时使用无副作用的工具及合成输入，只记录模型、协议、字段是否存在、顺序和结果。不要提交真实密钥、签名、密文或会话记录。

在仓库根目录执行以下定向回归。

```bash
python3 scripts/build-tukad.py test -- -p tuka-provider
cargo test --locked --manifest-path crates/tuka-harness/Cargo.toml --test replay
```

下表的用例链接指向原宿主的历史版本。当前适配器位于 [tuka-provider](../crates/tuka-provider/src/)，历史投影由 [Runtime](../crates/tuka-runtime/src/session.rs) 负责。

| 症状 | 优先检查 | 回归用例 |
| --- | --- | --- |
| 并行调用结果错位、重复或中断后报错 | 检查第二轮的调用顺序、结果 ID、重复结果和缺失位置 | [桥接层恢复](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/adkbridge/bridge_test.go)、[Responses 出站请求](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/openairesponses/backend_test.go)、[Gemini 出站请求](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/gemini/gemini_test.go) |
| 搜索后追问丢失来源或代码执行状态 | 比较 `output_item.done` 与 `response.completed`，检查精简快照是否覆盖结果。原生 Gemini 检查无签名 Part | [Grok](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/grok/grok_test.go)、[DeepSeek](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/deepseek/deepseek_test.go)、[Gemini](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/gemini/gemini_test.go) |
| 首轮成功，工具返回后提示缺少签名 | 比较原始字段路径、`call_id` 和第二轮调用，检查终态是否补发签名 | [TestGatewayParallelSignatures](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/openairesponses/gateway_test.go) |
| 摘要可见但续接丢推理 | 检查有无完整推理项、终态空字段覆盖、`PreserveItems` 和桥接层封装 | [TestGatewayMixedReasoningSnapshots](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/openairesponses/gateway_test.go)、[桥接层测试](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/adkbridge/bridge_test.go) |
| 有思考 Token 却没有文字，或摘要显示两次 | 对照上游事件、实时 `thinking` Part 和会话详情，检查同一输出项的摘要索引 | [TestGatewayThinkingDisplay](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/openairesponses/gateway_test.go)、[实时与历史验证](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/harness/search_test.go) |
| 首轮报参数不支持或反复重试 | 核对被拒绝的字段与可选参数降级日志，确认只重试一次，保留强度、历史和其他模型的设置 | [TestGatewaySummaryNegotiation 和 TestThirdPartyPromptCacheKeyNegotiation](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/openairesponses/gateway_test.go) |
| 正文重复、工具错位、调用被执行两次 | 检查输出顺序、重复的终态事件和 ADK 历史中的实际调用 | [TestOpenCodeGoSearchRoundTrip](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/harness/search_test.go)、[有序回放测试](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider/openairesponses/backend_test.go) |
| 主会话正常，浏览器或电脑子代理失败 | 检查子代理的连接、模型、签名保存和每一步工具结果 | [Responses 与原生 Gemini 子代理测试](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/harness/models_test.go) |
