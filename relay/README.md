# tuka-relay

## 公共中继 v2

桌面端开启「设置 → 远程访问 → 公网中继」并保存。地址留空使用 `https://relay.arloor.com`（上线前需由运营者配置），也可填自建 HTTPS 地址。连接后显示一次性配对码，Android 可打开链接，Web 和另一台桌面端可粘贴到目标管理页。每次显示新码都会让上一张未使用的码失效。5 分钟内完成首次认证。刷新已配对设备列表可以单独撤销访问。

- `tukad` 在本地权限为 0600 的配置文件中持久化 P-256 私钥。实例 ID 为 DER 编码的公钥 SPKI 的 SHA-256 小写十六进制。勿分享配置文件或将同一配置复制到多台主机。
- 桌面端通过 `/tunnel/v2/connect` 完成随机挑战签名。Relay 校验签名并从公钥计算 ID，仅在内存中登记在线连接。重启后桌面端自动重连。同一公钥的有效重连会替换旧连接。
- 客户端连接 `/i/<id>/e2e`，通过 WebSocket 和 yamux 透传内层 TLS 1.3，严格校验来自配对链接的公钥指纹。HTTP/2、SSE、媒体和设备凭据均在加密通道内。Relay 仍可观察 IP、实例 ID、时间及流量大小，也能中断连接。Web 客户端还须信任提供静态资源的网站。
- 扫码时各端生成独立随机凭据，首次认证原子消耗配对码，重复请求沿用该设备凭据。桌面端在 `relay-devices.json` 仅保存授权摘要、客户端类型和配对时间。最多 128 台设备。v2 设备获得远程客户端权限，不授予实例管理权限。局域网 Token 无法通过 v2 登录。重置本地远程 Token 会撤销全部设备。
- Android 需要 TLS 1.3。Web 构建需要 Go，`npm run build` 自动生成 Web Worker 使用的 WASM 和匹配的运行时。静态服务器需将 `.wasm` 作为 `application/wasm` 返回。两个 BFF 都不经手 v2 业务请求。
- 无实例清单时直接开放 v2。保留旧版实例清单的服务默认仅接受 v1，显式设置 `TUKA_RELAY_PUBLIC=true` 可同时启用 v2。私有部署请保留白名单并设置 `TUKA_RELAY_PUBLIC=false`，此时缺失白名单将拒绝启动。
- 默认限制包括每个来源 10 条桌面隧道、16 条客户端连接、每 24 小时 60 个新身份，全局 512 条桌面隧道、32 个待验证握手、96 条活跃业务连接，每设备 8 条业务连接。双向合计每设备约 5 Mbit/s、每 24 小时 1 GiB，全局业务流量约 100 Mbit/s，允许一秒突发。统计在内存中，重启会重置。公钥证明无法阻止匿名用户反复创建新身份。公网入口还应限制连接、总流量与请求速率。
- 默认按 TCP 来源地址限流。反代场景需在最外层**覆盖**转发头并启用 `TUKA_RELAY_TRUST_PROXY=true`，否则所有用户会共享代理 IP 的限额。请勿把配对链接、配置、凭据或私钥提交到 Git。

## 快速配置流程

### 1. 准备二进制或镜像

在开发机本地编译（无需在生产服务器编译）：

```sh
cd relay
CGO_ENABLED=0 GOOS=linux GOARCH=amd64 go build -trimpath -o build/tuka-relay ./cmd/tuka-relay
```

或使用本目录的 `Dockerfile` 构建镜像，亦可通过维护脚本部署：

```sh
REMOTE=deploy@host.example.com ./relay/deploy.sh
```

> 生产主机仅运行预编译二进制或拉取镜像，不在生产机编译源码。

### 2. 配置环境变量

`tuka-relay` 全部配置均通过环境变量注入（建议存放在权限为 `0600` 的独立环境文件中，切勿提交到 Git）：

| 环境变量 | 默认值 | 说明 |
| --- | --- | --- |
| `TUKA_RELAY_PUBLIC` | 按实例列表自动选择 | 见上文公共和私有模式 |
| `TUKA_RELAY_INSTANCES` | v1 专用 | 逗号分隔的 `实例ID=密钥` 列表，例如 `node-a=<64位hex>,node-b=<64位hex>`。实例 ID 须匹配 `^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$` 且不能为 `api` / `healthz`；密钥为 64 位小写十六进制字符串（可在桌面端「设置 → 远程访问 → 公网中继 → 显示密钥」获取） |
| `TUKA_RELAY_TLS_CERT_FILE` | **必填** | PEM 证书链文件（leaf + intermediates） |
| `TUKA_RELAY_TLS_KEY_FILE` | **必填** | 与证书匹配的 PEM 私钥文件（可与证书在同一合并文件中） |
| `TUKA_RELAY_TLS_SERVER_NAME` | **必填** | 证书期望匹配的主机名，例如 `relay.example.com` |
| `TUKA_RELAY_LISTEN` | `127.0.0.1:4580` | 监听地址（强制 TLS 1.2+），建议仅监听回环地址并置于前端反向代理之后 |
| `TUKA_RELAY_TRUST_PROXY` | `false` | 仅当前端反代会清洗并透传 `X-Forwarded-For` / `X-Real-IP` 时开启，用于握手来源限流；否则按 TCP 对端地址限流 |
| `TUKA_RELAY_MAX_STREAMS` | `96` | 可选：全局活跃流上限覆盖值 |

示例环境变量文件（权限 `0600`）：

```env
TUKA_RELAY_LISTEN=127.0.0.1:4580
TUKA_RELAY_TLS_SERVER_NAME=relay.example.com
TUKA_RELAY_TLS_CERT_FILE=/path/to/fullchain.cer
TUKA_RELAY_TLS_KEY_FILE=/path/to/privkey.key
```

启动与生效方式（按你的部署方式任选其一）：

- **直接运行 / systemd**：加载环境文件后启动或 `systemctl restart tuka-relay`；
- **Docker / Docker Compose**：更新环境文件后需重新创建容器使新环境变量生效（例如 `docker compose up -d --force-recreate tuka-relay`，仅 `docker compose restart` 不会重载 env 文件）。

> 证书热重载：`tuka-relay` 每 30 秒自动重读证书与私钥文件，证书续期后新握手自动使用新证书且不中断已有连接；读取失败时会保留上一份可用证书。可用 `--check-tls` 参数在启动前预检证书链与权限。

### 3. 配置前端反向代理

公共 v2 需要转发 `/tunnel/v2/connect` 和 `/i/`，两者均使用 HTTPS 上游和 WebSocket Upgrade。保留原始 Host 和端口，禁止公开 `/_relay/`。需要兼容私有 v1 时，额外复制第一条规则并将 v2 改为 v1，同时关闭 SSE 缓冲。

Nginx 参考配置：

```nginx
map $http_upgrade $connection_upgrade { default upgrade; '' close; }
server {
    listen 443 ssl http2;
    server_name relay.example.com;

    # 1) 桌面端 WSS 隧道握手
    location = /tunnel/v2/connect {
        proxy_pass https://127.0.0.1:4580/tunnel/v2/connect;
        proxy_http_version 1.1;
        proxy_ssl_server_name on;
        proxy_ssl_name relay.example.com;
        proxy_set_header Host $http_host;
        proxy_set_header X-Forwarded-For $remote_addr;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_read_timeout 3600s;
        proxy_send_timeout 3600s;
    }

    # 2) 公网客户端业务与 SSE 请求（保留 /i/ 前缀）
    location /i/ {
        proxy_pass https://127.0.0.1:4580/i/;
        proxy_http_version 1.1;
        proxy_ssl_server_name on;
        proxy_ssl_name relay.example.com;
        proxy_set_header Host $http_host;
        proxy_set_header X-Forwarded-For $remote_addr;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $connection_upgrade;
        proxy_set_header X-Forwarded-Host $host;
        proxy_set_header X-Forwarded-Proto https;
        proxy_buffering off;
        proxy_request_buffering off;
        client_max_body_size 64m;
        proxy_read_timeout 3600s;
    }
}
```

更多代理与 TLS 证书权限示例见 [docs/deployment.md](../docs/deployment.md#relay-tls)。

## 旧版 v1 静态实例兼容

以下内容仅适用于已有旧版自建配置，v1 的 TLS 在 Relay 终止，可读取业务明文。在桌面端「设置 → 远程访问 → 公网中继」点击「升级到 V2…」即可按界面指引选择切换至官方公共中继或保留自建中继（如保留自建中继，升级前请先配置 v2 入口）。迁移后需重新配对，建议轮换旧版访问 Token。

### 旧设备配对

1. 打开 Tuka 桌面端 → **设置 → 远程访问 → 公网中继（首选）**；
2. 填写 **Relay 地址**（如 `https://relay.example.com`）与 **实例 ID**（需与 `TUKA_RELAY_INSTANCES` 中一致）；
3. 点击 **显示密钥** 获取 64 位隧道密钥（可一键 **复制为 tuka-relay 环境变量**），配置到 `TUKA_RELAY_INSTANCES` 并重启 `tuka-relay`；
4. 打开「公网中继」开关并点击 **保存并立即生效**，确认右上角状态变为绿色「已连接」；
5. 点击 **生成并显示配对码**，用 Tuka Web 或 Android 扫码 / 复制 `tuka://connect` 链接即可接入。

---

## 密钥轮换

1. 在桌面端「设置 → 远程访问 → 公网中继」点击 **重置密钥**（或本机调用 `POST /api/chat/remote/tunnel/secret/rotate`）；
2. 将新密钥更新到 `tuka-relay` 的 `TUKA_RELAY_INSTANCES` 环境变量中；
3. 重启或重建 `tuka-relay` 使新环境变量生效（Docker Compose 需使用 `docker compose up -d --force-recreate tuka-relay`）；
4. 确认桌面端恢复「已连接」状态——**隧道密钥轮换不影响已配对设备的共享配对 Token**，无需重新扫码配对。

---

## 接口与限额参考

### Endpoints

| 路径 | 用途 |
| --- | --- |
| `GET /_relay/healthz` | 本机健康检查（仅限回环调用，勿通过公网反代暴露） |
| `GET /tunnel/v1/connect` | 桌面端 `tukad` WebSocket 握手；需携带 `Authorization: Bearer <tunnel-secret>` 与 `X-Tuka-Instance-ID` |
| `/i/<instanceId>/healthz`, `/i/<instanceId>/api/chat/...` | 剥离实例前缀后转发至对应在线实例（所有业务请求均走 `/i/`） |

未知路径、根路径业务请求、未知实例 ID 或歧义路径均返回 `404`；已注册但离线的实例返回 `503`。

### Limits & Timeouts

- WSS 握手超时 `15s`，yamux keepalive `20s`，单流窗口 `256 KiB`；
- 开流等待 `10s`，普通响应头超时 `60s`（`POST`/`PUT`/`PATCH`/`DELETE` 与 `/export` 为 `5m`），上传读入超时 `5m`，单请求体上限 `64 MiB`；
- 活跃流上限：单实例 `64`、全局 `96`（超限返回 `503`）；
- SSE 响应立即刷写（`FlushInterval: -1`）且不设总时长超时，慢消费连接按可续期写空闲超时控制；
- 不在日志中输出查询串、`Authorization` 头或任何密钥。
