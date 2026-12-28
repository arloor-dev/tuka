# tuka-harness

Tuka 的 Rust 执行内核。当前源码构建的 `tukad` 默认调用这个内核。每段执行有独立状态，模型、工具与数据库的操作通过回执驱动下一步。提交未成功时不能执行已生成的调用。中断和恢复不会自动重做结果未知的工具。

[执行路径](docs/ARCHITECTURE.md) · [阶段进度](docs/STATUS.md) · [设计与偏差](docs/DECISIONS.md) · [对照矩阵](docs/GO-PARITY.md) · [切换与回退评审](docs/evidence/P12-R01.md)

## 边界

- [Engine](src/engine.rs) 处理模型生成、预览、重试、令牌用量、持久化屏障、工具批次、提问和结束。独立使用见 [minimal](examples/minimal.rs) 与 [Runner](src/runner.rs)。
- [历史修复](src/message/history.rs) 只接收调用及回执的相对位置和局部标识。原始参数、媒体和厂商签名留在宿主中。[上下文](src/context) 负责预算、缓存身份、压缩判定和提交窗口校验。
- [私有 C 接口](ffi/src/lib.rs) 静态链接至 [Go 绑定](../../daemon/adkcontextcompact/native)。[Tuka Runner](../../daemon/adkcontextcompact/runner) 和 [I/O 驱动](../../daemon/adkcontextcompact/continuation) 执行 Rust 发出的动作。主聊、侧聊、渠道、定时任务及三种内置子代理共用这条路径。
- 继续使用 Go 的 Provider、工具授权、持久队列、SQLite/SQLCipher、HTTP/SSE 和渠道。ADK Go v2.11.0 保留会话、事件、回调、请求组装与工具兼容能力。产品不再链接上游 ADK Runner。升级 SDK 前须复核内部处理器和断点格式。
- [任务组](src/orchestration) 支持依赖、并发、等待、停止、恢复和审核。新增的自动委派、Attached 等待及并行写权限没有向产品开放。已有显式子代理和后台任务继续沿用各自的权限与投递策略。

## 本地验证

从仓库根运行。独立库使用本目录的 Cargo.lock 和 2024 edition。示例只用脚本模型，无需 API 密钥。

```sh
cd crates/tuka-harness
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo test --locked --release --workspace
RUSTDOCFLAGS='-D warnings' cargo doc --locked --workspace --no-deps
cargo run --locked --example minimal
# 可选，独立检查两条分支在 1,935,360 种顺序下的等待与恢复。
cargo run --locked --release --example join_check
cd ../..
```

开发守护进程时通过统一脚本刷新原生依赖。直接运行 Go 测试前也要先准备一次，修改 Rust 后必须重新准备，以便用静态库散列刷新 Go 链接缓存。依赖与平台见[本地开发](../../docs/local-development.md)。

```sh
python3 scripts/build-tukad.py prepare
python3 scripts/build-tukad.py test
(cd daemon/adkcontextcompact && go test -gcflags="all=-N -l" -count=1 ./...)
PYTHONPATH=scripts python3 -m harness_parity.kernel_check
PYTHONPATH=scripts python3 -m harness_parity.link_check
PYTHONPATH=scripts python3 -m unittest harness_parity.test_offline
python3 scripts/harness-parity.py self-test --suite P01
python3 scripts/harness-parity.py compare --suite host --reference e2927508c5783653533458277fad8f294fad014e
python3 scripts/harness-parity.py gate --suite P12
```

[验证驱动](../../scripts/harness-parity.py) 从指定 SHA 解出旧版，单独构建当前工作树。对照使用隔离工作目录、合成数据和本地模拟服务。只跑[混合会话及工具错误](docs/evidence/P07-R01.md)时可用 `python3 scripts/harness-parity.py compare --suite P07 --case TOOL-003`。门禁发现平台缺口或证据过期时以非零退出。门禁只检查证据，不改变启动方式。

## 经授权的本地会话回放

```sh
python3 scripts/harness-replay.py --db "$READ_ONLY_SQLITE_PATH" --matrix --require-complete
```

需要显式指定本地明文 SQLite。仅父进程以只读连接开启单次读事务，`--matrix` 在同一快照内按重开顺序和追加顺序各读一次，每次通过匿名管道将相同数据送入两份旧版和当前候选的隔离测试进程。`--require-complete` 会在存在未归属的调用或未解决的确认时返回非零状态。测试进程不加载真实工具、模型、插件、媒体文件或渠道。仅输出计数和匹配状态。如只跑一组，用 `--reference <完整 SHA> --order restored` 或 `--order appended` 替代 `--matrix`。不要导出真实内容到夹具、报告或 Git。两种读取顺序和覆盖边界见[回放报告](docs/evidence/REPLAY-R01.md)。

内部库版本 `0.1.0` 不参与应用发版。本文档描述源码行为。生产部署、迁移用户数据、签名和发布单独评审。
