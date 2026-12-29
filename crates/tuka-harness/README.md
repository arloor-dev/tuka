# tuka-harness

Tuka 的 Rust 执行内核。[Runtime](../tuka-runtime/src/agent.rs) 直接调用 [Engine](src/engine.rs)，由 [tukad](../tukad-rs/src/main.rs) 组合 Provider、Tools、Storage 和渠道。每段执行有独立状态，模型、工具与数据库的操作通过回执驱动下一步。提交未成功时不能执行已生成的调用。中断和恢复不会自动重做结果未知的工具。

[工作区](../README.md) · [独立 Runtime](docs/RUNTIME-ROADMAP.md) · [迁移交接](docs/GO-REMOVAL.md) · [内核架构](docs/ARCHITECTURE.md)

## 边界

- [执行循环](src/engine.rs) 处理模型生成、预览、重试、令牌用量、持久化屏障、工具批次、提问和结束。独立使用见 [minimal](examples/minimal.rs) 与 [Runner](src/runner.rs)。
- [历史修复](src/message/history.rs) 只接收调用及回执的相对位置和局部标识。原始参数、媒体和厂商签名留在宿主中。[上下文](src/context) 负责预算、缓存身份、压缩判定和提交窗口校验。
- [任务组](src/orchestration) 支持依赖、并发、等待、停止、恢复和审核。已有显式子代理和后台任务继续沿用各自的权限与投递策略。

## 本地验证

从仓库根运行。独立库使用本目录的 Cargo.lock 和 2024 edition。示例使用脚本模型，无需 API 密钥。

```sh
cargo test --locked --manifest-path crates/tuka-harness/Cargo.toml --test engine --test replay
cargo run --locked --manifest-path crates/tuka-harness/Cargo.toml --example minimal
python3 scripts/build-tukad.py test -- -p tuka-runtime --test lifecycle
python3 scripts/build-tukad.py test -- -p tukad-rs --test http
```

开发和打包参见[本地开发](../../docs/local-development.md)与[原生依赖](../../docs/database-encryption.md#原生依赖和构建)。回归样本只用合成或获准的离线数据。内部库版本 `0.1.0` 不参与应用发版。

[第一阶段进度](docs/STATUS.md)、[旧版对照](docs/GO-PARITY.md)与[回放报告](docs/evidence/REPLAY-R01.md)保留当时的设计和证据。旧混合宿主、链接流程与差分命令只适用于相应历史版本。
