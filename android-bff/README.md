# android-bff

Android App 的 BFF 后端（原 `stock-mobile-api`）。登录、自选股、人气榜、应用更新走本服务；兼容模式下旧 AI 助手接口也可转发，Tuka 多端模式下 Android 亦可直连 `tukad`。

公网地址是 `https://tuke.arloor.com/mobile-api`（`ttl.arloor.com` 上的反代把 `/mobile-api/` 剥掉后再打到同机 Docker Compose 中本服务的根路径）。

完整路由与字段以本目录代码为准。Android 客户端说明见 [`android/docs/android-agent-client.md`](../android/docs/android-agent-client.md)。

## 本地运行

本服务**不会**自动加载 `.env`。先把 [`.env.example`](.env.example) 拷成 `.env`，再导入当前 shell，然后：

```bash
cargo run
```

默认监听 `127.0.0.1:3000`。要对齐生产端口、并让模拟器访问，用 `.env.example` 里的 `HOST=0.0.0.0`、`PORT=4560`。

- 不设 `DATABASE_URL`：内存仓库（运行时**不**内置默认 `demo@example.com` 账号，本地登录需通过 `MOBILE_API_SEED_USERS` 显式配置，且禁止启用云端 `/api/agent/tuka/*` 代理）。
- 设了 `DATABASE_URL`：读生产同构的 `users` / `user_stock` 表，密码按 bcrypt（也兼容明文哈希，仅历史数据）。
- `TUKE_INTERNAL_API_KEY` 必填，且必须与 tuke 相同（tuke 要求至少 32 字节）。
- `MEDIA_GATEWAY_URL` 必填且必须是 `https://...`。启动时只校验 URL，不会探活；不测附件时可以指向线上 origin。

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
| `TUKE_AGENT_URL` | 否 | `http://127.0.0.1:8080` | tuke 根地址 |
| `TUKE_INTERNAL_API_KEY` | 是 | 无 | 转发给 tuke 的 Bearer。缺了拒绝启动 |
| `TUKA_DEFAULT_URL` | 条件 | 无 | 云端无头 `tukad` 根地址，供 `/api/agent/tuka/*` 代理转发；须与 `TUKA_DEFAULT_TOKEN`、`DATABASE_URL` 同时配置，只配其一将拒绝启动 |
| `TUKA_DEFAULT_TOKEN` | 条件 | 无 | 转发给云端无头 `tukad` 的 Bearer；仅存服务端 env，绝不打包进 APK；须与 `TUKA_DEFAULT_URL`、`DATABASE_URL` 同时配置，只配其一将拒绝启动 |
| `MEDIA_GATEWAY_URL` | 是 | 无 | 必须 HTTPS。上传打 `{url}/v1/media` |
| `MEDIA_GATEWAY_SECRET` | 是 | 无 | 至少 32 字符，转给 media-gateway |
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
- 其余 `/api/mobile/*` 和全部 `/api/agent/*`（含 `/api/agent/tuka/*`）都要登录。
- `/api/agent/tuka/*path` 校验移动端登录态后，将请求透传至 `TUKA_DEFAULT_URL` 并由服务端注入 `Authorization: Bearer $TUKA_DEFAULT_TOKEN`（支持 JSON、SSE、multipart 与媒体流；未配置时返回 503）。

本服务错误信封：

```json
{"ok":false,"message":"...","data":null}
```

从 tuke 透传的响应保持上游 JSON，不一定带 `ok`。客户端解析错误文案时按 `message` / `error` / `detail` 依次取。

所有 `/api/mobile/*` 与 `/api/agent/*` 响应会带 `x-request-id`。

## `/api/mobile/*`

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| POST | `/api/mobile/login` | 登录，返回 `{ok, token, user}` |
| GET | `/api/mobile/me` | 当前用户及续期凭据 `{ok, user, token}`，兼容忽略新字段的旧客户端 |
| POST | `/api/mobile/logout` | `{ok:true}` |
| GET | `/api/mobile/stocks` | 自选股 `{ok, data:[{code, count?}]}` |
| POST | `/api/mobile/stocks` | body `{stocks:[{code, count?}]}`。code 须为 `sh`/`sz`/`bj`/`hk` 前缀加字母数字 |
| GET | `/api/mobile/stock-rank` | 查询：`date=YYYY-MM-DD`、`distinctCode`、`name` |
| GET | `/api/mobile/app-release` | 查询：`currentVersion`、`currentVersionCode`。有更新时 `data.hasUpdate` |
| GET | `/api/mobile/app-release-apk` | 查询：`tag=`。返回 APK 二进制 |

没有 `/api/mobile/realtime`。实时行情由 Android / Web 直连东方财富、新浪、腾讯。

## `/api/agent/*`

除特别注明外，路径一对一转发到 tuke 的 `/api/chat/*`，并加上：

- `Authorization: Bearer $TUKE_INTERNAL_API_KEY`
- `X-Tuke-User-ID: <登录用户的 user_id>`（即 email）

| 方法 | 本服务 | 上游 tuke | 备注 |
| --- | --- | --- | --- |
| GET | `/api/agent/settings` | 不转发 | 读 `users.default_model`，模型目录来自 tuke `GET /api/chat/models`（缓存 60s） |
| PATCH | `/api/agent/settings` | 不转发 | body `{defaultModel}`，须落在当前 catalog |
| GET | `/api/agent/sessions` | `/api/chat/sessions` | `limit`、`q`、`cursor`、`starred=true` |
| GET | `/api/agent/sessions/:id` | 同名 | 含 `events`、`running`、`share` |
| PATCH | `/api/agent/sessions/:id` | 同名 | `title` 和/或 `starred`。标题最多 100 字 |
| DELETE | `/api/agent/sessions/:id` | 同名 | |
| GET | `/api/agent/sessions/:id/run_events` | 同名 | `cursor` 仅对当前活动 run 有效 |
| POST | `/api/agent/sessions/:id/cancel` | 同名 | 幂等 204 |
| POST | `/api/agent/sessions/:id/share` | 同名 | `{token, url, createdAt}`，url 指向 Web `/share/{token}` |
| DELETE | `/api/agent/sessions/:id/share` | 同名 | 幂等 204 |
| POST | `/api/agent/run_sse` | `/api/chat/run_sse` | 见下方 |
| POST | `/api/agent/media` | **不转发** | multipart 字段 `file`，再打 media-gateway `POST /v1/media` |
| GET | `/api/agent/skills` | `/api/chat/skills` | 只读 |
| GET | `/api/agent/skills/:name` | 同名 | 只读。写操作只在 stock-vite |
| GET | `/api/agent/feishu/bind` | `/api/chat/feishu/bind` | `{bound, openId, boundAt}` |
| DELETE | `/api/agent/feishu/bind` | 同名 | 解绑。绑定确认只在 Web |
| GET/POST | `/api/agent/schedules` | `/api/chat/schedules` | Web 与 App 都可 CRUD；启用要求已绑飞书 |
| GET/PUT/DELETE | `/api/agent/schedules/:id` | 同名 | id 为正整数 |
| POST | `/api/agent/schedules/:id/run` | 同名 | 立即执行，不消耗下次计划时间；需已绑飞书 |
| GET | `/api/agent/memories` | `/api/chat/memories` | 长期记忆列表；`cursor`/`limit` 原样透传。记忆关闭时 503 |
| GET/PUT/DELETE | `/api/agent/memories/files/notes/:name.md` | 同名 | 读、写 `{content,expectedRevision}`、删 `{expectedRevision}`；revision 过期 409。只放行单段 `notes/<name>.md`，转发时重新编码 |

### `POST /api/agent/run_sse`

```json
{
  "message": "文本，可空但必须带附件",
  "sessionId": "可选，空则新建会话",
  "model": "仅新会话有效，默认用户 defaultModel",
  "images": [{"name":"a.png","mimeType":"image/jpeg","url":"https://.../v1/media/<token>"}],
  "files": [{"name":"a.md","mimeType":"text/markdown","url":"https://.../v1/media/<token>"}]
}
```

限制：消息 32000 字；每轮最多 4 张图、4 个文件、合计 4 个附件；图片仅 jpeg/png/webp/gif；附件 URL 必须是 media-gateway 的稳定 HTTPS 路径（`/v1/media/` + 43 位 token，无 query/fragment）。

**客户端断开 SSE 后，tuke 上的 run 仍会继续。** 用 `GET /api/agent/sessions/:id/run_events?cursor=` 增量拉临时 event（含 partial），结束后再 `GET` 会话做持久对账。

SSE 帧：`session`（新/旧会话 id）、`event`（Agent Event）、`error`、`done`。解析应对齐 Web 与 Android 的 `decodeSseBlock` / `readAgentSse`。

### `POST /api/agent/media`

multipart 字段名 `file`，单文件不超过 10 MiB。新对象 `201`，去重命中 `200`。响应：

```json
{"name":"...","mimeType":"...","url":"https://.../v1/media/<token>","size":123,"sha256":"...","deduplicated":false,"expiresAt":"..."}
```

把返回的 `url` 原样放进 `run_sse` 的 `images` / `files`。

## 与 Web 的职责切分

| 能力 | App | Web（stock-vite） |
| --- | --- | --- |
| 登录 / 自选股 / 人气榜 | 本服务 | 直连 MySQL，不走本服务 |
| AI 会话 / 流式 / 恢复 | 本服务代理 tuke | BFF 代理 tuke |
| 自定义技能 读 | 有 | 有 |
| 自定义技能 写 | 无 | 仅 Web |
| 飞书绑定确认 | 无 | 仅 Web |
| 飞书解绑 / 状态 | 有 | 有 |
| 定时任务 CRUD | 有 | 有 |
| 会话公开分享落地页 | 只生成链接 | `/share/:token` |

Agent Event 的展示语义以 tuke [references/frontend-interaction-model.md](../tuke/references/frontend-interaction-model.md) 为准。


## 对话回滚

Web 和 Android 在历史用户提问旁提供「回滚并编辑」。生成中也可操作：确认后先取消并等待当前生成退出，再删除选中轮（含提问、回答、工具事件）及其后续历史，并清空客户端待发送队列，将原问题和图片/文件恢复到输入框；重新发送前可以编辑。会话 ID、标题、收藏和锁定模型保留。公开分享继续使用同一链接，内容随会话更新。

接口：`POST /api/agent/sessions/{id}/rollback`（Tuke 上游为 `/api/chat/sessions/{id}/rollback`），JSON `{ "eventId": "已保存的用户消息 ID" }`，成功返回与会话详情相同的 `{session, events, running, share}`。无效目标返回 400，无权限或不存在返回 404，停止生成超过 15 秒或会话被其他操作占用时返回 409，保留历史，可稍后重试。

回滚以数据库事务更新事件和会话状态，后续压缩摘要、工具上下文不再回放；未完成的记忆提炼任务被取消。已经执行的工具操作和已保存的长期记忆不会撤销。
