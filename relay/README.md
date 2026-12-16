# tuka-relay

`tuka-relay` 是 Tuka 桌面端**公网中继**服务端组件：桌面端 `tukad` 主动向 `tuka-relay` 建立出站 WSS + yamux 加密长连接，公网 Web / Android 客户端的请求由 `tuka-relay` 转发到对应桌面端的 `RemoteHandler()`，无需公网 IP 或路由器端口映射。

- `tuka-relay` 仅在内存中维护隧道会话，**不保存、不解析**桌面端的远程访问配对 Token（业务鉴权仍由桌面端 `tukad` 完成）。
- 多台桌面端可共用同一个 Relay 域名（例如 `https://relay.example.com`），各自使用不同的实例 ID 与独立的 64 位隧道密钥，通过 `https://relay.example.com/i/<实例ID>` 路由，彼此隔离。

---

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
| `TUKA_RELAY_INSTANCES` | **必填** | 逗号分隔的 `实例ID=密钥` 列表，例如 `node-a=<64位hex>,node-b=<64位hex>`。实例 ID 须匹配 `^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$` 且不能为 `api` / `healthz`；密钥为 64 位小写十六进制字符串（可在桌面端「设置 → 远程访问 → 公网中继 → 显示密钥」获取） |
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
TUKA_RELAY_INSTANCES=mac-studio=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef
```

启动与生效方式（按你的部署方式任选其一）：

- **直接运行 / systemd**：加载环境文件后启动或 `systemctl restart tuka-relay`；
- **Docker / Docker Compose**：更新环境文件后需重新创建容器使新环境变量生效（例如 `docker compose up -d --force-recreate tuka-relay`，仅 `docker compose restart` 不会重载 env 文件）。

> 证书热重载：`tuka-relay` 每 30 秒自动重读证书与私钥文件，证书续期后新握手自动使用新证书且不中断已有连接；读取失败时会保留上一份可用证书。可用 `--check-tls` 参数在启动前预检证书链与权限。

### 3. 配置前端反向代理

桌面端支持填写 `https://` 或 `wss://` 格式的 Relay 地址，底层统一通过 `wss://<Relay域名>/tunnel/v1/connect` 握手；配对客户端默认访问 `https://<Relay域名>/i/<实例ID>`。

入口反向代理需要满足以下要求：

1. 上游使用 **HTTPS** 连接 `tuka-relay`（含回环 `127.0.0.1:4580`），SNI 设为 `TUKA_RELAY_TLS_SERVER_NAME` 对应域名；
2. 使用 **HTTP/1.1** 以支持 WebSocket Upgrade，并关闭 SSE 缓冲；
3. 转发以下两条路径（不要对外暴露 `/_relay/` 健康检查）：
   - `/tunnel/v1/connect`：桌面端 WSS 隧道握手
   - `/i/`：**保留 `/i/` 前缀**转发给 `tuka-relay`（`tuka-relay` 内部按实例 ID 路由并剥离前缀）

Nginx 参考配置：

```nginx
server {
    listen 443 ssl http2;
    server_name relay.example.com;

    # 1) 桌面端 WSS 隧道握手
    location = /tunnel/v1/connect {
        proxy_pass https://127.0.0.1:4580/tunnel/v1/connect;
        proxy_http_version 1.1;
        proxy_ssl_server_name on;
        proxy_ssl_name relay.example.com;
        proxy_set_header Host $host;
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
        proxy_set_header Host $host;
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

### 4. 在 Tuka 桌面端启用并配对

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
