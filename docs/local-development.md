# 本地开发与多端联调指南

本文档说明如何在本机搭建和联调 `tuka` Monorepo 内的五个核心模块：`daemon`、`desktop`、`android`、`web` 与 `android-bff`。

---

## 1. 环境准备

| 模块 | 必备工具 | 说明 |
| --- | --- | --- |
| `daemon/` | Go 1.24+ | 本地/无头引擎，零外部数据库依赖（SQLite WAL） |
| `desktop/` | Rust stable + Cargo | Windows 需 MSVC 工具链；macOS 需 Xcode Command Line Tools |
| `android-bff/` | Rust stable + Cargo | `.cargo/config.toml` 默认开启 `SQLX_OFFLINE=true`，无 MySQL 也可编译测试 |
| `web/` | Node.js 22+ / npm | React Router 7 + Vite 6 + Tailwind CSS 4 |
| `android/` | JDK 17 + Android SDK (API 36) + adb | 在 `android/local.properties` 配置 `sdk.dir` |
| 图标生成 | Python 3 + `Pillow` + `resvg-py` | 运行 `python scripts/generate-icons.py` 同步全平台图标 |

---

## 2. 桌面端与本地守护进程（`desktop/` + `daemon/`）

一行命令同时编译 `tukad` 并启动原生桌面端：

```powershell
# Windows (PowerShell)
.\scripts\dev.ps1
```

```bash
# macOS / Linux
chmod +x scripts/dev.sh
./scripts/dev.sh
```

- 桌面端自动通过随机空闲 Loopback 端口 + stdin 32 字节 Bearer Token 托管 `tukad`。
- 并行调试多实例时，可设置 `TUKA_DATA_DIR` 指向临时目录（或 `TUKA_ALLOW_MULTI_INSTANCE=1`）。
- 桌面端可在「设置 → 远程连接」开启远程监听并展示 `tuka://connect?...` 二维码，供 Android 或 Web 端扫码直连本机 `tukad`。

### 已知问题：macOS 桌面端切换会话卡顿

**状态：已复现，根因待确认。** 2026-12-08 在 Tuka Desktop 0.1.4 上，用独立的 `TUKA_DATA_DIR` 和本地会话数据库副本复现。两个会话均已结束。点击另一个会话后，侧栏已高亮目标，聊天区至少 650 毫秒仍显示旧会话和「正在恢复任务上下文…」。原始反馈中，切换有时要等数秒。

使用实际运行的本地 `tukad` 和桌面端的 Rust 回放代码，各测两个历史会话 30 轮。

| 会话详情响应大小 | 完整 HTTP 响应中位数 / 最大值 | JSON 解析最大值 | Rust 会话回放最大值 |
| --- | ---: | ---: | ---: |
| 约 0.36 MB | 14.6 / 32.1 ms | 2.7 ms | 0.9 ms |
| 约 1.43 MB（切换目标） | 35.6 / 51.7 ms | 4.4 ms | 1.8 ms |

切换目标没有需要同步探测尺寸的图片。桌面端的手动切换和任务结束后的自动重载都会进入 [`reload_session`](../desktop/src/ui/app_shell.rs#L2141)，并在新会话状态应用前显示同一条加载提示。独立测速中的请求、JSON 解析和回放耗时均低于画面停留时间，还需要在一次真实切换中确认耗时落在哪个阶段。

**macOS 安全评估线索。**

- 已安装的 `Tuka.app` 和从中复制到 `/tmp` 的裸二进制均未发现 `com.apple.quarantine`。裸副本实际从 `/private/tmp/…/bin/tuka` 执行，未观察到 App Translocation。完整安装包通过签名验证，裸副本脱离应用包后因缺少受签名覆盖的 `Info.plist` 未通过验证。
- 裸副本**启动时**，系统日志记录了 `amfid` 的签名错误和 `syspolicyd` 的 Gatekeeper 评估。记录对应进程启动阶段。
- 回看同一次复现的统一日志，卡顿截图前 Tuka 主线程发起 `TCCAccessRequest()`。按活动 ID 关联，`syspolicyd` 和 `trustd` 随后执行了信任评估或签名检查。Tuka 的 `com.apple.tccd.system` XPC 连接从建立到释放约 9.7 毫秒，上一张截图前也有约 10.2 毫秒的同类记录。另有 `mac-ctl` 截图进程发起的麦克风和音频捕获检查。已关联的这次主线程安全往返远短于至少 650 毫秒的画面停留，发起调用的应用栈仍待确认。
- [`refresh_git_status`](../desktop/src/ui/app_shell.rs#L4392) 在会话状态应用后异步请求 `tukad`，由[守护进程](../daemon/internal/workspace/git.go#L50)执行 `git rev-parse`、`git status` 和 `git diff`。两个会话的 Git 状态接口独立测得中位数约 418 和 70 毫秒，最慢约 609 毫秒。并发直测时观察到守护进程启动 Git，会话详情接口最慢约 41 毫秒。桌面端主线程提交会话时无需等待 Git 状态，切换关键路径中也未发现直接同步启动 `codesign`、`spctl` 或 `xattr` 的调用。

**排查障碍。** 复现后的屏幕锁定阻止了带采样的重测。上次复现留有同次切换的系统日志，但缺少卡顿期间的主线程堆栈。当前用户能采样 Tuka 和用户级 `tccd`、`trustd`，系统级 `syspolicyd`、`amfid` 和 `tccd` 的堆栈采样缺少权限。独立测速也未覆盖实际窗口里的任务排队、GPUI 状态更新和首帧绘制。

**再次复现时抓取的日志。** 从 `logs/desktop.log` 找到对应会话的 `session_load` 行，再用其中的 `request_id` 查 `logs/tukad.log` 的 `session_detail` 行。两个文件都在数据目录下。macOS 默认目录是 `~/Library/Application Support/tuka`，本地调试可通过 `TUKA_DATA_DIR` 覆盖。两端各打一条汇总，默认 `INFO`，各端 `total_ms` 超过 200 毫秒时为 `WARN`。桌面端的 `trigger=navigation` 表示手动导航，`trigger=reload` 表示自动重载。抓取时保留两行完整字段，以及大致点击时间。若切换被后续请求覆盖，桌面端会记录 `outcome=superseded`。汇总在该端处理结束后写出。若当时只有一端写出汇总，先保留现有一行。

| 日志字段 | 含义 |
| --- | --- |
| 桌面端 `finished_unix_ms`、`set_loading_ms`、`total_ms` | GPUI 更新返回的 Unix 毫秒时间，从进入 `load_session` 到打开加载状态的耗时，从本次加载开始到 GPUI 更新返回的总耗时 |
| 桌面端 `request_queue_ms`、`request_start_ms`、`request_end_ms`、`http_ms` | 加载状态打开后到发出请求的等待，请求起止相对加载开始的毫秒偏移，以及发送到读完整个响应体的耗时 |
| 桌面端 `http_status`、`response_bytes`、`event_count` | HTTP 状态码、读到的 UTF-8 响应体字节数、反序列化后的事件数。阶段未完成时，对应字段可为 `None` |
| 桌面端 `json_decode_ms`、`replay_ms`、`seed_images_ms` | JSON 解析、`SessionViewModel::from_replay`、预填图片尺寸的耗时 |
| 桌面端 `gpui_queue_ms`、`gpui_update_ms` | 后台结果就绪到发起 `this.update` 的等待，以及 `this.update` 更新状态并返回的耗时 |
| tukad `handler_started_at`、`total_ms`、`stored_session_ms`、`session_lock_wait_ms` | 进入 handler 的时间、handler 总耗时、`storedSession` 总耗时、其中等待会话服务读锁的耗时 |
| tukad `sqlite_pool_in_use_at_get_start`、`sqlite_pool_wait_count_delta`、`sqlite_pool_wait_ms_delta` | 获取会话服务读锁后、调用 ADK `Sessions.Get` 前的池占用，以及 `Get` 前后池级 `DB.Stats()` 的等待次数与累计等待时间增量 |
| tukad `stored_events`、`projected_events`、`projection_ms`、`payload_ms`、`response_write_ms` | 读取和投影后的事件数、事件投影耗时、组装其余响应字段的耗时、JSON 编码和写入 HTTP 响应的耗时 |

SQLite 的 `SetMaxOpenConns(1)` 使同进程的查询和事务共享一条连接。`busy_timeout` 作用于 SQLite 文件锁。池级统计会计入同一时间窗内其他请求的等待，无法精确归属到本次 `Get`，也可能计入更早开始、在该窗口内结束的等待。结合 `stored_session_ms`、`session_lock_wait_ms` 和池级增量判断该往哪一层继续查。

埋点截止于 GPUI 状态提交。当前版本的 `on_next_frame` 回调发生在绘制前，日志未覆盖布局、绘制或新会话首帧呈现。如果两端日志都显示状态已快速提交，而旧会话还留在屏幕上，保留同时间窗的录屏、主线程采样和 macOS 统一日志。

---

## 3. 云端无头 `tukad` 本地调试

测试无头模式（Web / Android 默认连接的云端形态）：

```powershell
$env:TUKA_HEADLESS = "true"
$env:TUKA_ADDR = "127.0.0.1:18789"
$env:TUKA_DAEMON_TOKEN = "replace-with-64-char-hex-token"
$env:DEEPSEEK_API_KEY = "sk-..."
cd daemon
go run ./cmd/tukad
```

或使用 Docker Compose 模板：

```bash
cd deploy/tukad-cloud
TUKA_DAEMON_TOKEN=$(openssl rand -hex 32) DEEPSEEK_API_KEY=sk-... docker compose up --build
```

探活：`GET http://127.0.0.1:18789/healthz`。

---

## 4. Web 端本地开发（`web/`）

```bash
cd web
cp .env.example .env
# 编辑 .env，填入 DB_*（MySQL 连接）以及 TUKA_DEFAULT_URL / TUKA_DEFAULT_TOKEN
npm ci
```

在仓库根目录或 `web/` 目录启动开发服务器：

```bash
# 仓库根目录快捷命令
npm run web:dev
npm run web:typecheck
npm run web:build
```

- 默认访问 `http://127.0.0.1:5173`，AI 助手在 `/agent`，设置页在 `/settings`。
- 若 MySQL 要求 TLS，参考 [`web/MYSQL_SSL_CONFIG.md`](../web/MYSQL_SSL_CONFIG.md) 设置 `DB_SSL_MODE`。
- 生成测试账号密码的 bcrypt hash：`cd web && npm run gen-password <your_password>`。

---

## 5. Android BFF 本地开发（`android-bff/`）

`android-bff` 不会自动读取 `.env` 文件，需先导入到当前 Shell：

```powershell
cd android-bff
Copy-Item .env.example .env
# 编辑 .env：至少配置 TUKE_INTERNAL_API_KEY（>=32字节）和合法 HTTPS 格式的 MEDIA_GATEWAY_URL + MEDIA_GATEWAY_SECRET
Get-Content .env | ForEach-Object {
  if ($_ -match '^\s*#' -or $_ -notmatch '=') { return }
  $k, $v = $_.Split('=', 2)
  Set-Item -Path "Env:$($k.Trim())" -Value $v.Trim()
}
cargo run
```

- 不设 `DATABASE_URL` 时使用内存仓库（运行时不内置默认 `demo` 账号，需通过 `MOBILE_API_SEED_USERS` 配置本地账号，且禁止启用云端 Tuka 代理）。
- 设了 `DATABASE_URL` 时连接 MySQL，与 Web 端共用 `users` / `user_stock` 表。
- 默认监听 `HOST=0.0.0.0`、`PORT=4560`（`.env.example`），方便 Android 模拟器经 `http://10.0.2.2:4560` 访问；探活：`GET http://127.0.0.1:4560/healthz`。
- 修改 SQLx 编译期校验查询后，需连真库执行 `SQLX_OFFLINE=false cargo sqlx prepare -- --all-targets` 刷新 `.sqlx/` 缓存。

---

## 6. Android 端本地开发（`android/`）

### 配置本地 SDK

编辑已被 `.gitignore` 忽略的 `android/local.properties`：

```properties
sdk.dir=C\:\\Users\\<user>\\AppData\\Local\\Android\\Sdk
```

> 默认云端 Tuka 目标经 `android-bff` 的 `/api/agent/tuka/*` 登录态代理访问，切勿在 `local.properties` 或 `gradle.properties` 中注入任何 `TUKA_DEFAULT_TOKEN`。

### 构建与安装调试

默认配置指向线上 BFF（`API_BASE_URL=https://tuke.arloor.com/mobile-api`）。在仓库根目录执行：

```bash
# 构建 prod debug APK
npm run android:build:prod:debug

# 构建并安装到已连接真机（或模拟器），自动拉起 com.anonymous.stocknative.debug
npm run android:debug:device
```

多台设备同时连接时，通过 `ANDROID_SERIAL=<serial>` 指定设备。

### 指向本机 `android-bff` 联调

`android/app/build.gradle.kts` 中 Gradle 工程属性优先于 `gradle.properties`，可通过环境变量临时覆盖（不要加 `/mobile-api` 前缀）：

```powershell
$env:ORG_GRADLE_PROJECT_API_BASE_URL = "http://10.0.2.2:4560"
npm run android:debug:device
```

---

## 7. 全仓测试与校验矩阵

```powershell
# 1. Go 守护进程
cd daemon
go test -gcflags="all=-N -l" ./...
go test -race -gcflags="all=-N -l" ./internal/agentworker ./internal/controlrun ./internal/browseragent ./internal/computeragent ./internal/api ./internal/harness
node --test internal/browseragent/tests/control.test.cjs

# 2. Rust 桌面端
cd ..\desktop
cargo test --offline

# 3. Rust Android BFF（若本机配置了 HTTP_PROXY，先清空以避免拦截本地 TLS 回环测试）
cd ..\android-bff
$env:HTTP_PROXY=""; $env:HTTPS_PROXY=""; $env:http_proxy=""; $env:https_proxy=""
cargo test --locked

# 4. Web 类型检查与生产构建
cd ..
npm run web:typecheck
npm run web:build

# 5. Android 单元测试与资源打包校验
cd android
.\gradlew.bat testProdDebugUnitTest
```

---

## 8. 品牌图标更新

所有端（Desktop / Web / Android）的品牌图标均源自 [`desktop/assets/tuka.svg`](../desktop/assets/tuka.svg)。修改 SVG 后执行：

```bash
python scripts/generate-icons.py
```

若改动了 Android 矢量前景轮廓，同步检查 [`android/app/src/main/res/drawable/ic_launcher_foreground.xml`](../android/app/src/main/res/drawable/ic_launcher_foreground.xml)。
