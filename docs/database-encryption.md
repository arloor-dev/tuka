# 会话数据库加密与恢复

## 桌面端

首次创建本地数据库时，macOS 和 Windows 默认启用加密。已有普通 SQLite 数据库升级后仍能直接使用。在设置的「工作区」页找到「数据库加密」，结束正在运行的任务和终端后点击「开启加密」。转换期间本地引擎会短暂停止，远程连接和定时任务也会暂停。完成后请立即导出恢复密钥。

加密覆盖 `sessions/tuka.db` 和 WAL 中的数据库页，包括会话、工具记录、定时任务、绑定信息和媒体索引。WAL 头部、共享内存索引、文件大小及访问时间仍可能可见。临时表和排序强制使用内存。媒体、记忆、Artifact 文件、浏览器数据、应用日志、`config.json` 和 `openai-oauth.json` 仍需要独立保护。已获授权的 API 调用者和具有当前用户进程访问权限的软件仍可能读取数据。

数据库使用独立的随机 32 字节密钥。macOS 打包版通过签名校验的凭据 XPC 服务访问登录钥匙串，首次访问或签名变化时可能需要授权。Windows 使用用户级 DPAPI 保护密钥并写入 `sessions/key-<数据库 ID>.dpapi`。桌面端通过匿名管道把密钥传给本地引擎。连接外部实例时请由目标机器的管理员维护数据库。

### 备份和换机

1. 在原设备上导出恢复密钥，保存在安全的独立位置。该文件包含完整解密密钥，校验码只能发现抄写错误。不要放在数据目录、工作区或 Git 仓库中。
2. 完全退出 Tuka，确认引擎已停止，然后备份整个 `sessions/` 目录。包含 WAL 的活跃数据库不能只拷贝主文件。需要保留附件时另行备份库外文件。
3. 在目标设备恢复目录，启动 Tuka。如果系统凭据不可用，选择导入恢复密钥。客户端验证数据库 ID 和密钥后保存到目标设备的系统凭据库。
4. 换机后再做一次完整验证。单独丢失恢复文件时，可以在系统凭据仍然有效的设备重新导出。两者同时丢失将无法恢复。

关闭加密也会执行离线转换。退回只支持普通 SQLite 的旧版前，先用支持加密的版本关闭加密。重新启用时请重新导出恢复密钥。以前的恢复文件只适用于对应版本的数据库备份。已有系统快照、外部备份以及存储介质上的历史明文不会被安全擦除。

## 独立部署

没有配置密钥的独立引擎继续创建普通数据库。将密钥放入工作区和数据目录之外的专用目录，该目录将加入 Agent 文件工具的拒绝访问列表。请另外使用系统权限隔离能运行任意命令的程序。

```sh
mkdir -p "$HOME/.tuka-secrets"
chmod 700 "$HOME/.tuka-secrets"
export TUKA_DB_KEY_FILE="$HOME/.tuka-secrets/database.key"
tukad db keygen --out "$TUKA_DB_KEY_FILE"
tukad db status --data-dir "$TUKA_DATA_DIR" --json

# 仅对已有明文库执行，先停止所有访问它的进程
tukad db encrypt --data-dir "$TUKA_DATA_DIR"
tukad db verify --data-dir "$TUKA_DATA_DIR"

# 新部署直接启动即可
tukad --headless --data-dir "$TUKA_DATA_DIR"
```

示例中的 `TUKA_DATA_DIR` 应事先设为目标实例的绝对路径。可使用 `--db-key-file` 覆盖环境中的路径。文件包含 64 个十六进制字符，Unix 权限为 0600 或更严格，支持尾部换行。也可使用桌面端导出的恢复文件。服务管理器可通过只读 Secret 文件挂载密钥，确保只有服务账户可读。

`status` 只查看文件头及元数据，`verify` 才会验证密钥、数据库身份、结构完整性和加密页。除 `status` 外的数据库维护操作应在停机时执行。所有子命令支持 `--json` 输出成功状态，失败时退出码非零并将诊断写到 stderr。

```sh
# 主动恢复普通 SQLite，确认目标目录并停机后执行
tukad db decrypt --data-dir "$TUKA_DATA_DIR" --db-key-file "$TUKA_DB_KEY_FILE"
unset TUKA_DB_KEY_FILE
```

`compact-eval` 同样接受密钥文件，将源库只读挂载，评估快照使用一次性密钥。评估报告和模型输入仍可能含有原始会话内容。

### 迁移与中断

转换前校验原库及 WAL checkpoint，要求额外可用空间至少为主库和 WAL 大小之和的 1.5 倍加 128 MiB。使用 SQLCipher 导出到同目录的独立文件，再核对数据库结构、按类型编码的逐表内容摘要、行数、外键、应用 ID 和版本。切换前后均使用新连接校验。仅在新库确认可用并写入提交标记后清除旧库。

异常断电后保留整个目录，包含 `migration.json`、`encryption.json`、临时库、备份和日志。下次启动自动恢复，也可停机运行 `tukad db recover --data-dir "$TUKA_DATA_DIR"`。未提交时优先恢复原库，已提交后只重试清理。元数据冲突、数据库缺失或文件无法识别时会拒绝启动。遇到这种情况请先备份目录再排查，切勿直接删除密钥、WAL 或迁移文件。

## 原生依赖和构建

从仓库根目录运行。首次构建需要网络和系统代理。使用 Python 3.9+、[清单指定的 Go](../daemon/go.mod)、支持 2024 edition 的 Rust stable 和 Cargo。macOS ARM64 需要 Xcode Command Line Tools，最低运行版本 14。Windows x64 使用 WSL Debian 的 Python 3、make、Perl、C 编译器和 tar 准备静态库，并用 Windows Go 和 Zig 链接。Linux 主机需以上 Unix 工具和 binutils。非 Windows 主机交叉构建 Windows/Linux 需安装锁定版本的 Zig，macOS 验证 ELF 时另需 llvm-readelf。

`tukad` 在本机编译并静态链接 [tuka-harness](../crates/tuka-harness/)。在执行构建脚本的系统上用 `rustup target add <目标>` 安装所需标准库。Windows 的守护进程使用 GNU 目标，桌面 UI 仍使用 MSVC。各目标只需配置将要构建的平台。

| 脚本目标 | Rust 目标 |
|---|---|
| `darwin-arm64` | `aarch64-apple-darwin` |
| `windows-amd64` | `x86_64-pc-windows-gnu` |
| `linux-amd64` | `x86_64-unknown-linux-gnu` |
| `linux-arm64` | `aarch64-unknown-linux-gnu` |

```sh
python3 scripts/build-tukad.py prepare
python3 scripts/build-tukad.py test
python3 scripts/build-tukad.py build --target darwin-arm64 --output daemon/tukad
python3 scripts/build-tukad.py build --target windows-amd64
python3 scripts/build-tukad.py build --target linux-amd64
python3 scripts/build-tukad.py build --target linux-arm64
```

开发启动及打包入口均会自动准备依赖。手工运行 Go 命令前先执行 `prepare`，使用相同的 CGO 和目标编译器环境。Rust 静态库在 `crates/tuka-harness/target/<目标>/release/`。Go 缓存不会自动追踪外部静态库。每次更改 Rust 后都要由脚本刷新 `daemon/adkcontextcompact/native/archive_<平台>.go` 中的摘要。生成文件与静态库均忽略，运行时无需安装 Rust。直接启动旧的纯 Go 构建无法读取加密库。构建缓存位于 `daemon/third_party/go-sqlite3/native/<target>/`，默认产物和需随包分发的 `database-licenses.txt` 也在此处。

在 Unix 主机上，若仓库的绝对路径含空白字符，构建脚本会在 `/tmp` 下的独立临时目录运行 SQLCipher 和 OpenSSL 的配置、编译，再将静态库复制到同一目标缓存。源包仍须通过锁文件校验，许可证保存在原缓存，临时目录在构建结束时清理。Windows 主机仍使用原有 WSL 构建路径。

驱动源码按锁定的 Go module 校验和生成。构建脚本只引入必要的密钥初始化改动，排除系统 SQLite 和可加载扩展。更改依赖时同步更新锁定文件、核对上游补丁位置并重新构建各平台。SQLCipher 格式固定为第 4 代。macOS 使用 CommonCrypto，Windows 和 Linux 静态链接 OpenSSL libcrypto。Linux 目标 glibc 2.17，构建时检查实际符号版本。Windows 使用系统 UCRT 并检查 PE 导入表。

回归可使用 `python3 scripts/bench-tukad-db.py <tukad路径> --mib 100 1024 5120`。该命令会在临时目录创建合成数据库，并分别计时加密与解密。需预留至少 14 GiB 可用空间。会话基准使用 `TUKA_BENCH_DB_CIPHER=1` 选择加密数据库，未设置时使用同一引擎的明文模式。

### 本机性能参考

在 Apple M6、macOS ARM64 上用合成数据运行上述迁移脚本。下表是单次端到端耗时，包含导出和校验。实际停机时长还取决于索引、行数、可用内存和磁盘性能。

| 数据净载荷 | 加密 | 解密 |
| --- | ---: | ---: |
| 100 MiB | 1.13 秒 | 0.80 秒 |
| 1 GiB | 9.88 秒 | 7.63 秒 |
| 5 GiB | 65.68 秒 | 37.67 秒 |

同机运行 Go 会话基准，每项取三次平均耗时的中位数，每次迭代 10 轮。旧驱动使用提交 `e5939afa`。该短测仅用于比较量级，未测量生产流量下的尾延迟。

| 操作 | 旧驱动明文 | SQLCipher 明文 | SQLCipher 加密 |
| --- | ---: | ---: | ---: |
| 追加一条事件 | 263 µs | 130 µs | 166 µs |
| 读取最近 64 条事件 | 1.49 ms | 1.22 ms | 1.20 ms |
| 读取全部 2000 条事件 | 44.15 ms | 36.32 ms | 42.44 ms |
