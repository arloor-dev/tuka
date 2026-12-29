# Go daemon 移除记录

2026-12-29（本地时间），经产品所有者确认，已从工作区移除旧 Go daemon、临时 C ABI 和专用对照工具。唯一的产品服务端为 [Rust tukad](../../tukad-rs/src/main.rs)。独立 [Relay](../../../relay/) 保持原样。没有执行安装、发布、推送、部署或真实数据迁移。旧版本回退使用 Git 历史与历史发布产物。

## 已移除的目录和文件

| 仓库路径 | 原用途与最后消费者 |
|---|---|
| `daemon/` | 全部旧入口、内部包、测试、`go.mod`、`go.sum`、`adkcontextcompact/`、ADK 适配器与 C 绑定、`third_party/go-sqlite3/` 及旧测试资源。旧 `compact-eval` 等开发工具随历史版本保留。原位置内无 Rust 必需文件 |
| `crates/tuka-harness/ffi/` | 给旧宿主的静态库与 C ABI。已从内核 Cargo 工作区和锁文件移出 |
| `scripts/build-reference-tukad.py`、`scripts/native-deps.lock.json`、`scripts/tukad-pe-imports.go` | 参考版编译、原生依赖锁、CGO / Zig 链接与 Go PE 检查器。产品改用 Cargo 和 Python，Linux 交叉编译仍需 Zig |
| `scripts/harness_parity/` | 原版 oracle、注入探针、专属 Go 夹具、链接与差分验证代码 |
| `scripts/harness-clients.py`、`scripts/harness-parity.py`、`scripts/harness-perf.py`、`scripts/harness-platform.py`、`scripts/harness-replay.py` | 第一阶段专用的命令行入口。现有 Desktop、Android 及控制器测试不再导入它们 |

删除前核对了隔离验证时的文件清单。实际移除 595 个源码及工程文件，其中 586 个受 Git 跟踪，9 个为迁移期间新增的未跟踪文件。同时移除了旧宿主目录内的本地生成物，以及根 `.gitignore` 中对应的忽略规则。没有清扫其他目录下的历史构建缓存。

## 保留

- 保留 Rust 运行时、工具和执行内核。`crates/Cargo.toml`、`crates/Cargo.lock` 负责服务工作区，`crates/tuka-harness/` 保有独立清单、锁文件和测试。`tuka-store` 的 `legacy`、`desktop`、SQL 及桥接代码读写现有会话格式，属于产品代码。
- 保留 `crates/tuka-agent/assets/` 的提示词、`crates/tuka-tools/src/declarations.json` 的有序声明、`crates/tuka-tools/assets/` 的搜索与扩展资源、`crates/tuka-provider/assets/apply_patch.{lark,LICENSE}`。五份扩展文件、语法和许可与旧资源逐字节相同。保留 `crates/tuka-tools/tests/control.test.cjs`。
- 保留 `testdata/harness/v1/`、`testdata/session-runs/v1/` 的合成样本、路由和协议，保留 Rust 与两端客户端测试、原始设计决定和历史实测报告。历史报告里的旧命令仅适用于其所列版本。
- 保留 `desktop/`、`android/`、`android-bff/`、`computer-use/`、`browser-use/`、`builtin-skills/` 和现行工程脚本。`desktop/Cargo.toml` 是版本源。凭据 XPC 协议、终端 C 桥和 SDK、Windows VC 运行库、SQLCipher、CommonCrypto / OpenSSL 及其许可证独立于临时 FFI。
- 完整保留 `relay/` 的 Go 模块、服务和构建入口。Rust 隧道客户端在 `crates/tukad-rs/src/tunnel.rs` 及同名目录中，连接已部署的中继，不在本机启动 Go 进程。

## 正式删除后的验证

在本机 macOS arm64 工作区执行以下命令。PATH 不含 Go 和 CGO，Cargo 离线使用锁定依赖。服务验证只使用临时资料目录和一次性凭据。

```sh
out="$(mktemp -d)"
python3 scripts/build-tukad.py build --debug --output "$out/tukad"
python3 scripts/build-tukad.py verify --output "$out/tukad"
(cd desktop && cargo build --locked --offline --bin tuka)
cargo test --manifest-path crates/tuka-harness/Cargo.toml --locked --offline --test engine
python3 scripts/build-tukad.py test -- -p tukad-rs --test http local_daemon_parks_and_resumes_after_restart -- --exact
```

上述检查通过，覆盖加密建库、握手鉴权、控制 CLI、EOF 退出、内核执行和重启续聊。Desktop 调试构建出现一条 `__eh_frame` 超出紧凑展开表编码范围的链接器警告，链接成功。独立 Relay 无改动。

## 删除前的验收记录

[决定与实测](DECISIONS.md)记录客户端、数据和平台范围。[差距记录](DAEMON-GAPS.md)保留原核对结果。⑤ 删除就绪按已批准的关键阻塞项判定，④ 不声明逐项完全等价。

| 环境 | 实际结果 |
|---|---|
| macOS arm64 | macmini 既有 GPUI、真实火山引擎 DeepSeek 和本地模型联调见 E53–54。合成 SQLCipher 双向续聊见 E90。本地正式脚本打包签名，ZIP 解包和只读挂载的 DMG 通过严格签名校验，两个主程序逐字节一致。解包的服务用最小 PATH 完成加密建库、鉴权、控制 CLI 和 EOF 退出 |
| Windows x64 | 原生 MSVC 编译、交互桌面真实 GPUI，模拟上游、真实 Read、重开读历史和退出。联调用临时驱动，正式构建使用无驱动源码。Inno Setup 产出未签名安装包，离线解包核验 26 项，9 个 EXE / DLL 的 SHA-256 与打包输入一致。独立 ZIP 解包后也能启动、鉴权和退出。未运行安装器 |
| Linux amd64 | 正式脚本生成无头 tar.gz，ELF 所需最高 GLIBC 符号 2.17。Debian WSL 解包后以 headless 模式建库，带 Bearer 读取 capabilities 返回 200，EOF 退出。未单独验 arm64 |
| Android | 复用 E84–85、E98 的 API 36 隔离模拟器证据。真实 Debug 客户端验证历史、切模型、压缩、问答、取消和恢复，并通过独立 Relay 与 Desktop 接续同一会话。未发布 APK |

### 删除模拟

正式删除前，按 Git 文件清单复制源码，排除以上 595 个文件（含 564 个 `daemon/` 文件），去掉旧忽略规则。使用全新 HOME、Cargo home 与各工作区目标目录，只复用 Cargo 索引和压缩包、已校验的终端 SDK 归档及仓库提供的原生资源。Rust 构建 PATH 中无 Go、CGO、旧 tukad，未复制旧 target 或使用编译缓存包装器。

- 三个 Cargo 工作区离线锁定解析成功，`crates` 全工作区、Desktop 正常构建，内核只含 `tuka-harness`。实际 `build-tukad.py build --debug` 产物与 Cargo 可执行文件相同，`verify` 用一次性密钥通过。
- 内核 `engine`、`replay`，Runtime `lifecycle` 和服务 `local_daemon_parks_and_resumes_after_restart` 通过。macmini 运行该副本构建的 Desktop 测试，未设置 `TUKA_DAEMON_BIN`，实际看到同目录两个不同 PID 的握手和正常退出。
- 开发、打包、控制器、客户端和 CI 入口无待删路径依赖。独立 Relay 单独使用 Go 和新的编译缓存，按 `-mod=readonly`、`CGO_ENABLED=0` 构建出 Linux amd64 静态可执行文件，未启动或部署。

普通差异留在日常维护中，包括日志及遥测细项、缓存与缩略图策略、低频历史配置及错误展示。浏览器瞬时错误重试和媒体路径鉴权按 E102 保留原策略。未用真实用户数据库，未声称完成系统密钥保管、外部账号签发或所有渠道的生产验收。
