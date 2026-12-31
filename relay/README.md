# tuka-relay

公网中继仅支持 V2。桌面托管和无头 `tukad` 都主动出站，无需开放入站端口。局域网监听与配对独立配置。

## 接入与配对

**配对即授予实例管理权限。** 升级目标 `tukad` 后，所有仍有效的 V2 设备凭据（包括升级前的配对）均可修改目标设置，不区分桌面端、Android、Web。升级前请在目标机器撤销不再信任的设备，勿外传配对码。只有目标本机能生成中继配对码、查看或撤销设备；中继设备不能读取或重置共享 Token。

1. 桌面端首次启动时自动在本机生成设备密钥。使用白名单时，直接在「设置 → 远程访问 → 公网中继」复制本机设备指纹，交给中继管理员加入 `TUKA_RELAY_ALLOWED_IDS`。无需先填写地址、令牌或开启中继。P-256 私钥保存在本机权限为 `0600` 的配置文件中，不要复制到其他主机。
2. 按下文部署自建中继，再填写中继的 HTTPS 地址（例如 `https://relay.example.com`）。指纹已在白名单中时无需接入令牌；使用令牌鉴权时只填令牌值。留空会保留已存令牌，切换到白名单时请点击「清除令牌」并保存。更换服务时请同时更换或清除旧令牌。
3. 开启并保存，连接后显示配对码。Android 和另一台桌面端均可使用。每个码只供一台设备首次认证，桌面端有效期 5 分钟，命令行 `tukad pair` 默认 4 小时，可指定 `--ttl 24h`。每次生成会覆盖未使用的旧码，未使用的码仅存于内存，重启 `tukad` 后失效。
4. 在已配对设备列表中刷新或单独撤销授权。设备凭据独立，目标端在 `relay-devices.json` 中保存授权摘要、客户端类型和配对时间，最多 128 台。重置局域网访问 Token 会一并撤销所有中继设备。

无头目标改用[目标机器 CLI](../docs/deployment.md#headless-relay)：`tukad relay status` 查看指纹及连接状态，`tukad relay enable --url https://relay.example.com` 开通，连接后运行 `tukad pair --ttl 30m`。`tukad relay devices` 列出设备，`tukad relay revoke <ID>` 单独撤销。`tukad relay disable` 断开中继，**不撤销**已有设备授权。

## 服务端配置

通过独立的环境文件注入，权限设为 `0600`，不要提交到 Git。可在本机用 `openssl rand -hex 32` 生成随机令牌。以下示例只展示格式，请替换占位符。

```env
TUKA_RELAY_ACCESS_TOKENS=alice=<token1>,bob=<token2>
TUKA_RELAY_ALLOWED_IDS=<fingerprint1>,<fingerprint2>
TUKA_RELAY_TLS_CERT_FILE=/path/to/fullchain.cer
TUKA_RELAY_TLS_KEY_FILE=/path/to/privkey.key
TUKA_RELAY_TLS_SERVER_NAME=relay.example.com
```

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `TUKA_RELAY_ACCESS_TOKENS` | 空 | 逗号分隔的 `名称=令牌`。名称匹配 `^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$`。令牌至少 16 个字符，不含空白或控制字符。名称和令牌均不可重复 |
| `TUKA_RELAY_ALLOWED_IDS` | 空 | 逗号分隔的设备指纹，取 DER 编码的 P-256 公钥 SPKI 的 SHA-256，64 位小写十六进制 |
| `TUKA_RELAY_ALLOW_ANONYMOUS` | `false` | 默认至少配置上述一项，否则拒绝启动。设置为 `true` 后允许匿名设备注册并对全部连接启用配额 |
| `TUKA_RELAY_TLS_CERT_FILE`、`TUKA_RELAY_TLS_KEY_FILE`、`TUKA_RELAY_TLS_SERVER_NAME` | 必填 | PEM 证书链、私钥文件和证书域名 |
| `TUKA_RELAY_LISTEN` | `127.0.0.1:4580` | HTTPS 监听地址，外层要求 TLS 1.2 及以上 |
| `TUKA_RELAY_TRUST_PROXY` | `false` | 仅在可信代理覆盖来源头后开启，否则按 TCP 来源地址计数 |
| `TUKA_RELAY_MAX_STREAMS` | `96` | 仅匿名模式生效的全局并发流上限 |

- 桌面端使用 `GET /tunnel/v2/connect`，可带 `Authorization: Bearer <token>`。仅配置令牌时必须携带。令牌无效或鉴权头重复时，即便开启匿名或指纹在白名单中，也在升级前返回 401。
- 所有设备都需签署随机挑战。令牌有效、指纹在白名单或允许匿名，满足任一即可注册。否则关闭 WebSocket（1008），不返回确认。日志仅记录指纹和鉴权方式，令牌只使用配置名称标识。相同公钥重连会替换旧会话。
- 客户端使用 `GET /i/<指纹>/e2e`，禁止携带外层 Authorization。两个 WebSocket 入口均禁止查询串。客户端校验配对链接中的指纹，通过 WebSocket 和 yamux 透传内层 TLS 1.3。HTTP/2、SSE、媒体与设备凭据均在内层传输，中继可观察 IP、指纹、连接时间与流量大小。设备凭据与管理权限由目标 `tukad` 校验，中继服务器不参与授权。
- `GET /_relay/healthz` 仅供本机探活。其他路径均返回 404。默认握手超时 15 秒，yamux 保活间隔 20 秒，开流超时 10 秒，单条 WebSocket 消息上限 1 MiB。客户端首包超时 15 秒，活跃连接空闲超时 2 分钟。

## 匿名模式配额

**默认鉴权模式不限制隧道数、并发流、注册与握手速率、每日流量或带宽。** 只有显式打开匿名模式时，以下限制才对所有设备生效，包括使用令牌或白名单的设备。

| 类别 | 默认限制 |
| --- | --- |
| 握手 | 每分钟每来源 30 次、全局 120 次、每设备 20 次，最多 32 个待验证握手 |
| 隧道 | 全局 512 条、每来源 10 条，每来源每 24 小时 60 个新身份，最多保留 8192 条用量记录 |
| 客户端并发流 | 全局 96 条、每来源 16 条、每设备 8 条 |
| 双向合计 | 每设备 5 Mbit/s、每 24 小时 1 GiB，全局 100 Mbit/s，允许 1 秒突发 |

会话与用量仅存于内存，重启会重置。开放匿名注册时，建议在入口额外限制连接和流量。

## 部署与反向代理

在开发机的 `relay/` 下编译，生产机仅加载产物。使用 `--check-tls` 可预检配置与证书。服务每 30 秒重读证书和私钥，失败时保留上一份可用证书，已有连接不受影响。修改环境文件后需重建容器，例如 `docker compose up -d --force-recreate tuka-relay`。详见[部署指南](../docs/deployment.md#relay-tls)。

```sh
CGO_ENABLED=0 GOOS=linux GOARCH=amd64 go build -trimpath -o build/tuka-relay ./cmd/tuka-relay
```

Nginx 示例仅转发两个 WebSocket 入口。保留 Host 和非标准端口，覆盖转发头，勿记录鉴权头或查询串。

```nginx
server {
    listen 443 ssl;
    server_name relay.example.com;
    ssl_certificate /path/to/fullchain.cer;
    ssl_certificate_key /path/to/privkey.key;

    proxy_http_version 1.1;
    proxy_ssl_server_name on;
    proxy_ssl_name relay.example.com;
    proxy_ssl_verify on;
    proxy_ssl_trusted_certificate /etc/ssl/certs/ca-certificates.crt;
    proxy_set_header Host $http_host;
    proxy_set_header X-Forwarded-For $remote_addr;
    proxy_set_header X-Real-IP $remote_addr;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection "upgrade";
    proxy_read_timeout 3600s;
    proxy_send_timeout 3600s;
    access_log off;

    location = /tunnel/v2/connect { proxy_pass https://127.0.0.1:4580; }
    location /i/ { proxy_pass https://127.0.0.1:4580; }
    location / { return 404; }
}
```
