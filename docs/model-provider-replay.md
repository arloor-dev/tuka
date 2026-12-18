# 三方模型 Provider 多厂商回放指南与接入规范

面向维护 `tukad` 模型适配器、接入新网关和排查工具续接失败的开发者。连接配置见[三方 Responses API](local-development.md#三方-responses-api)和 [OpenCode Go](local-development.md#opencode-go)。

**回放的验收点是工具执行后发给模型的第二个请求。** 第一个请求能流式输出、工具能执行、界面能显示思考摘要，都无法证明上游收到了续接所需的状态。对比第一轮的输出项和第二轮的输入项，逐项核对顺序、签名位置和工具结果归属。

## 1. 先确认走哪条协议

同一个 Gemini 模型可以通过 Google 原生接口或第三方网关调用。先看实际请求路径和返回的 JSON 结构，再选择适配策略。模型名、连接显示名和 `GET /models` 的思考档位都不能确定签名格式。

| Tuka 接入路径 | 首轮应检查的字段 | 下一轮如何处理 |
| --- | --- | --- |
| 三方 Responses API、OpenCode Go | `output[]` 中的 `reasoning`、`message`、`function_call` | 按原始顺序补回推理项、正文与调用。签名按原字段路径回填到对应调用 |
| 内置 Gemini（Vertex AI、AI Studio） | `candidates[].content.parts[].thoughtSignature` | 优先回放带签名的原始 Part，保留空文本签名和 Part 边界 |
| 内置 OpenAI Responses | `reasoning.encrypted_content`、消息 `phase`、工具调用位置 | 使用 OpenAI 自己的有序回放配置。自定义 OpenAI Base URL 仍然走该配置 |
| 内置 DeepSeek | 带 ID 的明文推理项，如 `content[].text` | 使用明文推理配置，保留可回放的原始推理项 |
| 内置 Grok | 加密推理项、摘要、托管工具项 | 保留无摘要的密文，移除推理项的输出态 `status`，按 Grok 能力回放托管工具 |

表中描述的是 [Tuka 的适配配置](../daemon/internal/model/provider/openairesponses/backend.go)，不保证同名模型在所有网关上都返回相同字段。三方连接要求流式 `POST /responses`。若端点只接受 `/chat/completions` 或只返回 `choices[].message.tool_calls`，需要单独适配该协议。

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

这三个路径是网关适配器的白名单。其他扩展字段需要单独验证。原生 Gemini 的实现见 [gemini.go](../daemon/internal/model/provider/gemini/gemini.go)。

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
- 仅当流开始前收到 HTTP 400 或 422，且错误明确拒绝该唯一的 `include` 参数或值时，移除它重试一次。保留历史、模型、工具和思考设置。当前后端实例按模型记住结果，重建实例后重新判断。其他参数错误、鉴权失败、限流或流中断不得触发此降级。
- 这项降级只影响向上游请求新密文。网关仍返回的密文必须继续保存，历史中已有的推理项和工具签名必须继续回放。

### 流式归并与工具绑定

| 场景 | 必须满足的行为 |
| --- | --- |
| `response.output_item.added`、`.done` 和 `response.completed` 内容不齐 | 按 `output_index` 记录位置，用稳定的项 ID 关联终态快照。终态工具项缺少 ID 时，可按已完成的 `call_id` 找回原位置。签名可能只出现在其中一个阶段 |
| 同一推理项先有密文，后有摘要，或顺序相反 | 合并互补字段，保留已有的非空 `encrypted_content`、`summary` 和 `content`。两个不同的非空项 ID 不得合并 |
| 只有明文或只有密文 | 支持非空 `summary[]`、`content[]` 和单独的 `encrypted_content`。无 ID 的明文项按位置保留，即使两项内容相同 |
| 正文和调用交错，或并行调用乱序完成 | 按上游输出位置回放，保留消息 `phase`。相同 `call_id` 只执行一次。已完成的调用仍可接收终态补发的签名 |
| 历史过滤、参数更新 | 回放时按 `call_id` 找到仍存在的 ADK 调用，只附加允许的签名字段。禁止用上游扩展覆盖调用名、参数或结果 |
| 只有 `reasoning_text.delta`，最终没有可回放的推理项 | 当前适配器不会从展示增量合成推理项或签名。若网关要求回传这类数据，需要先明确其输入契约并补充夹具 |

### 持久化、隔离与预算

1. [Responses 适配器](../daemon/internal/model/provider/openairesponses/backend.go)在 `EventResponseDone` 汇总 `OpaqueItems`。[ADK 桥接层](../daemon/internal/model/adkbridge/bridge.go)把连接身份和这些项封装到 `genai.Part.ThoughtSignature`，优先挂到首个工具调用。即使整轮没有正文，也要保留有效状态。这里的 `ThoughtSignature` 是 Tuka 内部存储载体，不能直接填入厂商的签名字段。
2. 下一次调用从历史还原 `Message.RawItems` 和 `ReplayProvider`。三方连接按持久连接 ID 隔离，发送前拒绝来源不匹配的历史。不得按模型名或显示名把历史转交给另一连接。旧会话缺失的签名无法从正文推导。
3. 只在请求副本上规范化历史，避免回写已发送的前缀。需要释放上下文时走[上下文压缩](context-compaction.md)。勿为兼容某个网关动态增删工具声明或改写系统提示词。
4. 保存和展示分别由 `ReplayReasoningText` 与 `ExposeReasoningText` 控制。三方连接保存明文推理项用于续接。不得将原始推理、签名、密文或完整请求体写入用户可见的 SSE、诊断日志或公开测试数据。
5. `PromptInput` 和出站请求共用回放规范化逻辑。明文摘要和推理正文计入文本预算，密文和保留调用的签名按不透明项预留，正文与工具参数只计一次。详见[预算估算器](../daemon/internal/model/contextusage/estimate.go)。

## 4. 新增厂商或字段时如何验收

1. 用本地模拟网关构造首轮 SSE 和第二轮请求预期。记录字段路径、事件阶段、空值和 ID 关系，用合成值替换真实输入与凭据。先证明当前实现会漏掉哪一项。
2. 在 [ProviderProfile](../daemon/internal/model/provider/openairesponses/backend.go) 核对加密项、明文回放、展示、有序回放和输出字段过滤能力。只改 `ThinkingReplay` 描述不会改变请求。新增签名路径时同时检查 [gateway.go](../daemon/internal/model/provider/openairesponses/gateway.go) 的采集与恢复白名单。
3. 对照上面的两个数组，断言第二个 HTTP 请求的实际 JSON。再测试并行调用、下一次工具调用、下一条用户消息和子代理。至少验证一种失败路径，例如过滤已签名调用或拒绝跨连接回放。
4. 分开记录本地夹具和真实端点的验证结果。实测时使用无副作用的工具及合成输入，只记录模型、协议、字段是否存在、顺序和结果。不要提交真实密钥、签名、密文或会话记录。

在仓库根目录执行以下定向回归。

```bash
cd daemon
go test -gcflags="all=-N -l" -count=1 \
  ./internal/model/provider/{openairesponses,gemini,deepseek,grok} \
  ./internal/model/adkbridge ./internal/harness \
  -run '^Test(Gateway.*|RejectsEncryptedInclude|ThirdPartyWire|ThirdPartyErrorsAndOrigin|OpenCodeGoSearchRoundTrip|ResponsesSubagentToolContinuation|GeminiSubagentReplaysToolSignatures|SignedPartBoundariesSurviveStreamReplay|ResponsesRequestDecodingAndStatelessReplay|EncryptedOnlyReasoningReplayOmitsOutputStatus|BridgePersistsAndReplaysOpaqueProviderReasoning|BridgePreservesOpaqueReasoningWithoutVisibleText)$'
```

修改共享适配器后，在 `daemon/` 运行 `go test -gcflags="all=-N -l" ./...`。macOS 如遇临时目录路径断言差异，可在命令前加 `TMPDIR=/private/tmp`。

| 症状 | 优先检查 | 回归用例 |
| --- | --- | --- |
| 首轮成功，工具返回后提示缺少签名 | 比较原始字段路径、`call_id` 和第二轮调用，检查终态是否补发签名 | [TestGatewayParallelSignatures](../daemon/internal/model/provider/openairesponses/gateway_test.go) |
| 摘要可见但续接丢推理 | 检查有无完整推理项、终态空字段覆盖、`PreserveItems` 和桥接层封装 | [TestGatewayMixedReasoningSnapshots](../daemon/internal/model/provider/openairesponses/gateway_test.go)、[桥接层测试](../daemon/internal/model/adkbridge/bridge_test.go) |
| 首轮报参数不支持或反复重试 | 核对是否仅拒绝 `include`，确认重试保留原有历史且未影响其他模型 | [TestGatewayEncryptedIncludeNegotiation](../daemon/internal/model/provider/openairesponses/gateway_test.go) |
| 正文重复、工具错位、调用被执行两次 | 检查输出顺序、重复的终态事件和 ADK 历史中的实际调用 | [TestOpenCodeGoSearchRoundTrip](../daemon/internal/harness/search_test.go)、[有序回放测试](../daemon/internal/model/provider/openairesponses/backend_test.go) |
| 主会话正常，浏览器或电脑子代理失败 | 检查子代理的连接、模型、签名保存和每一步工具结果 | [Responses 与原生 Gemini 子代理测试](../daemon/internal/harness/models_test.go) |
