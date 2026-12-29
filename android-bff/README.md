# android-bff

Android App 的 BFF 后端（原 `stock-mobile-api`）。登录、自选股、人气榜和应用更新走本服务。AI 会话和实时行情均不经过 BFF。

公网地址是 `https://tuka.arloor.com/mobile-api`（`ttl.arloor.com` 上的反代把 `/mobile-api/` 剥掉后再打到同机 Docker Compose 中本服务的根路径）。

完整路由与字段以本目录代码为准。Android 客户端说明见 [`android/docs/android-agent-client.md`](../android/docs/android-agent-client.md)。

## 本地运行

本服务**不会**自动加载 `.env`。先把 [`.env.example`](.env.example) 拷成 `.env`，再导入当前 shell，然后：

```bash
cargo run
```

默认监听 `127.0.0.1:3000`。要对齐生产端口、并让模拟器访问，用 `.env.example` 里的 `HOST=0.0.0.0`、`PORT=4560`。

- 不设 `DATABASE_URL`：内存仓库（运行时**不**内置默认 `demo@example.com` 账号，本地登录需通过 `MOBILE_API_SEED_USERS` 显式配置）。
- 设了 `DATABASE_URL`：读生产同构的 `users` / `user_stock` 表，密码按 bcrypt（也兼容明文哈希，仅历史数据）。

探活：`GET /healthz` → `{"ok":true}`，无需鉴权。

```bash
cargo test
cargo clippy --all-targets --all-features -- -D warnings
```

部署用本目录 `deploy.sh`（WSL 原生文件系统 + host 网络 buildx），发布镜像后更新 `ttl.arloor.com` 的 Docker Compose 服务。部署与反代约定见上层仓库 `AGENTS.md`。

## 环境变量

| 变量 | 必填 | 默认 | 说明 |
| --- | --- | --- | --- |
| `HOST` | 否 | `127.0.0.1` | 监听地址 |
| `PORT` | 否 | `3000` | 监听端口。k3s 上是 `4560` |
| `RUST_LOG` | 否 | tracing 默认 | 例如 `info` |
| `DATABASE_URL` | 否 | 空 → 内存库 | MySQL，sqlx 格式 |
| `MOBILE_API_SECRET` | 建议 | `fallback-secret` | HMAC 会话 token 密钥。也认 `SESSION_SECRET` |
| `MOBILE_API_SEED_USERS` | 否 | 无 | 仅内存模式：`email:pass,email2:pass2` |
| `TLS_ENABLED` | 否 | `false` | k3s 上关 TLS，由入口反代终止 |
| `TLS_CERT_PATH` / `TLS_KEY_PATH` | TLS 开启时必填 | 无 | PEM |
| `API_PUB_URL_BASE` | 否 | 无 | 拼 APK 下载链接的公网前缀 |
| `GITHUB_RELEASES_PAT` | 否 | 也认 `GITHUB_TOKEN` / `GH_TOKEN` | 拉 GitHub Release |
| `RN_RELEASE_REPO_OWNER` | 否 | `arloor-dev` | Release 仓库 owner |
| `RN_RELEASE_REPO_NAME` | 否 | `tuka` | Release 仓库名 |
| `RN_RELEASE_TAG_PREFIX` | 否 | `v` | tag 前缀；还会要求能解析出末尾 `code.N`（`vX.Y.Z+android.code.N` 或旧 `vX.Y.Z+code.N`），以排除 macOS/Windows |
| `RN_RELEASE_APK_ASSET_NAME` | 否 | `release.apk` | 要匹配的 asset 名 |

## 鉴权

- 登录：`POST /api/mobile/login`，body `{"username","password"}`。MySQL 模式下 `username` 实际按 `users.email` 查找。
- 成功返回 HMAC token（`v1.{payload}.{sig}`），有效期 30 天，载荷含 `id` / `userId` / `username` / `email` / `exp`。
- `GET /api/mobile/me` 在验证原 token 有效后返回新的 30 天 token，客户端需持久化替换。安卓在启动及前台运行时按需校验，成功后 24 小时内不重复请求；临时失败在前台每分钟重试。连续 30 天未能成功续期仍需重新登录，过期 token 不可续期。
- 安卓缓存 token 和用户资料，断网、超时、服务端错误不会清除登录；仅 `/me` 返回 401 或用户主动退出时清除。
- 之后请求带 `Authorization: Bearer <token>`。`POST /api/mobile/logout` 只校验 token，服务端不撤销（客户端丢 token 即可）。
- 无需登录：`GET /healthz`、`GET /api/mobile/stock-rank`、`GET /api/mobile/app-release`、`GET /api/mobile/app-release-apk`。
- `/api/mobile/me`、`/api/mobile/logout` 和 `/api/mobile/stocks` 需要登录。

本服务错误信封：

```json
{"ok":false,"message":"...","data":null}
```

所有 `/api/mobile/*` 响应会带 `x-request-id`。

## `/api/mobile/*`

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| POST | `/api/mobile/login` | 登录，返回 `{ok, token, user}` |
| GET | `/api/mobile/me` | 当前用户及续期凭据 `{ok, user, token}`，兼容忽略新字段的旧客户端 |
| POST | `/api/mobile/logout` | `{ok:true}` |
| GET | `/api/mobile/stocks` | 自选股 `{ok, data:[{code, count?}]}` |
| POST | `/api/mobile/stocks` | body `{stocks:[{code, count?}]}`。code 须为 `sh`/`sz`/`bj`/`hk` 前缀加字母数字 |
| GET | `/api/mobile/stock-rank` | 查询：`date=YYYY-MM-DD`、`distinctCode`、`name` |
| GET | `/api/mobile/app-release` | 查询：`currentVersion`、`currentVersionCode`、可选 `channel`（`stable` 默认，`alpha` 同时接收正式版；非法值 400）。`data.latestChannel` 表示目标包通道，`data.hasUpdate` 优先按 code 判断 |
| GET | `/api/mobile/app-release-apk` | 传 `tag` 精确下载已发布的 Android APK（`+` 编码为 `%2B`）；省略只取稳定版 |

## Android 请求分流

```mermaid
flowchart LR
    App["Android"] -->|"会话、附件、运行事件"| D["目标 tukad"]
    App -->|"/api/mobile/*"| BFF["android-bff"]
    App -->|"实时行情"| Quotes["东方财富 / 腾讯 / 新浪"]
    BFF -->|"账号、自选股、人气榜"| DB[("MySQL")]
    BFF -->|"版本与 APK"| GH["GitHub Releases"]
```

- **AI**：[Agent 客户端](../android/docs/android-agent-client.md)使用目标凭据直连或经 [Relay V2](../relay/README.md) 连接 `tukad`，包括会话恢复、飞书绑定和定时任务管理。BFF 登录凭据不能代替实例凭据。
- **移动业务**：[MobileApiService](../android/app/src/main/java/com/arloor/tuka/core/network/MobileApiService.kt) 对应 [Axum 路由](src/api/mobile/mod.rs)。图中是生产存储；未配置 MySQL 时可用内存仓库调试。
- **实时行情**：[RealtimeQuoteClient](../android/app/src/main/java/com/arloor/tuka/core/realtime/RealtimeQuoteClient.kt) 直接访问行情源，没有 `/api/mobile/realtime`。自选股列表同步与价格刷新是两次独立请求。

[独立股票站 stock-vite](https://github.com/arloor/stock-vite) 与 BFF 可在同一套 [Compose 编排](../docs/deployment.md)中部署，不承担 AI 会话转发。
