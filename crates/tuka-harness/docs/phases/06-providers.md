# P06 · Provider 适配与真实出线请求

**目标**：证明工具执行后，模型会收到可续接的第二个请求。使用本地 HTTP/SSE 对端验证实际序列化，不把连接真实模型当作离线回归条件。

## 前置与设计

[P02](02-protocol-replay.md) 后可设计编解码；完整验收需 [P05](05-context-compaction.md) 与 D1。对照 [Go Provider](https://github.com/arloor-dev/tuka/tree/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/model/provider)、[模型栈](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/harness/models.go) 和[回放指南](../../../../docs/model-provider-replay.md)。依据 [E02](../DECISIONS.md)，继续使用 Go Provider，Rust 只控制生成和提交许可。

按连接类型与协议选适配器，不按模型名猜测。宿主提供合成授权和代理；对端冻结响应片段，记录发送前的有序请求和脱敏头关系。分别记录发现、能力、窗口、Schema、流解析、私有项、错误分类、退避、取消和计量。按首请求 → 工具结果后 → 压缩后 → 空答续写 → 切换后检查，失败路径禁止向未授权地址发请求。

## [P05A 编排衔接](05a-orchestration.md) · T01、T05 · 每个执行者单独选模

父任务、只读调查、实现和复核可分别指定连接、模型与推理档位，缺省走已批准的宿主回退策略。禁止无授权切换连接、共享父级私有回放项或让子模型配置改写父配置。

用两个假端点同时捕获父子请求，检查模型标识、可用能力、输入额度、缓存身份和取消。子请求限流不得触发无关父请求重试；计量区分子调用、父自身和汇总。

## 交付清单

- [x] P06-T01 建本地捕获端；用 API Key、第三方网关、Chat 协议分别验请求路径、发现、字段缺省、Schema 与错误（WIRE-004）。
- [x] P06-T02 验 OAuth 的 `developer` 消息仍在 `input`、无顶层 `instructions`、缓存键对应 `session_id`，混合工具与 apply_patch 结果位置准确；其他配置不误带专用头（WIRE-001）。
- [x] P06-T03 分测 Gemini Developer 与 Vertex 的原生 Part、空文本签名、多调用的签名归属与来源（WIRE-002）。
- [x] P06-T04 对照 DeepSeek 明文、Grok 密文及托管搜索，禁止错误的输出状态和跨厂商重放（WIRE-003）。
- [x] P06-T05 插入断流、限流、重复、不可重试错误、认证刷新一次、超时、取消、媒体、代理切换和小窗口拒绝（NET-001、MODEL-001）。
- [x] P06-T06 按路径提交支持表、请求差异和未覆盖能力，区分模拟端、实际授权和线上结果。

## 复现与退出

从根运行 `python3 scripts/harness-parity.py compare --suite P06 --case WIRE-001`，按[运行手册](../GO-PARITY.md#commands)重跑 Go 对照。把第二请求的原位签名移动到另一调用，或将缺省字段改成 `null`，比较器须拒绝。所有目标路径各自通过，不允许用一种网关代替所有协议。

**回退**：保留已验证的离线适配器，不宣告失败路径受支持，不回写用户连接或认证状态。

## 交接

[当前进度](../STATUS.md)。[P06-R01](../evidence/P06-R01.md) 记录八路本地请求的字段、作用域和重试。真实服务授权和额外网关没有在本次启用。编码工具的闭环见 [P07](../evidence/P07-R01.md)。
