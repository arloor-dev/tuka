# 部署、发版与运维指南

本文档描述 `tuka` Monorepo 各端的生产拓扑、镜像构建约定、发版流程与 Argo CD GitOps 维护方式。

---

## 1. 生产架构与路由拓扑

```mermaid
flowchart LR
    Client["浏览器 / Android 客户端"] -->|HTTPS| Proxy["ttl.arloor.com\nproxy.service (/etc/location.yaml)"]

    Proxy -->|"tuka.arloor.com/"| Web["Compose: web\n127.0.0.1:7780\ndocker.io/arloor/app:stock-vite"]
    Proxy -->|"tuka.arloor.com/mobile-api/"| BFF["Compose: android-bff\n127.0.0.1:4560\nquay.io/arloor/app:tuka-android-bff"]
    Proxy -->|"HTTPS / WSS\nrelay.example.com/tunnel/v3/connect\n& /i/<fingerprint>/e2e"| Relay["Compose: tuka-relay\n127.0.0.1:4580\nquay.io/arloor/app:tuka-relay"]
    DesktopPC["桌面端本机 Rust tukad\n中继配对入口"] ==>|"出站 WSS 443 + yamux"| Proxy

    BFF -->|GitHub API| GH["GitHub Releases\narloor-dev/tuka (release.apk)"]
```

核心宿主机与集群分工：
- **Compose 宿主机（Docker Compose `/opt/tuka-stack/compose.yaml`）**：运行 `web`、`android-bff` 与 `tuka-relay`，密钥存放在服务器 `/etc/tuka-stack/*.env`（权限 `0600`，不入 Git）。编排模板参考 [`deploy/stack/compose.yaml`](../deploy/stack/compose.yaml)。`tuka-relay` 在 `127.0.0.1:4580` 提供 HTTPS，只读挂载 `proxy.service` 的证书输出目录，单独引入 `/etc/tuka-stack/tuka-tunnel.env`（中继鉴权配置），不继承业务服务代理变量。
- **k3s（`kubectl context=default`，`default` namespace）**：云端无头 `tuka-agent` 已下线，部署清单已从 `../settings` 移除。
- **公网反代**：`ttl.arloor.com` 的 `proxy.service`（`/etc/location.yaml`，改动后执行 `systemctl restart proxy.service`）。

---

## 2. Docker Buildx 统一构建规范

在 Windows 宿主机上使用 Buildx 构建并推送镜像时，遵循以下约定。Web 部署脚本不走 Buildx 推送，见第 3.1 节。

1. **禁止在 `/mnt/*` 路径直接构建**：进入 WSL Debian（`wsl -d debian`），将对应目录同步到 WSL 原生文件系统（如 `~/build/stock-vite`、`~/build/tuka-android-bff`、`~/build/tuka`）后再编译和 `docker buildx build`。
2. **统一使用 `cache-builder`**（`docker-container` driver + host 网络 + 继承代理环境变量）：

   ```bash
   docker buildx create \
     --name cache-builder \
     --driver docker-container \
     --driver-opt network=host \
     --driver-opt "env.HTTP_PROXY=${HTTP_PROXY:-}" \
     --driver-opt "env.HTTPS_PROXY=${HTTPS_PROXY:-${HTTP_PROXY:-}}" \
     --driver-opt "\"env.NO_PROXY=${NO_PROXY:-localhost}\"" \
     --buildkitd-flags '--allow-insecure-entitlement=network.host'
   ```

3. **Registry 缓存命名固定**：`--cache-from type=registry,ref=<image>-buildcache` 与 `--cache-to type=registry,ref=<image>-buildcache,mode=max`（BuildKit 缓存用法见各镜像构建脚本）。

---

## 3. 各模块部署与发版流程

### 3.1 独立股票站（Compose `web`）

股票站由 [arloor/stock-vite](https://github.com/arloor/stock-vite) 独立维护，在该仓库的开发机工作树执行 `./deploy.sh`。生产沿用 `127.0.0.1:7780` 和 `/etc/tuka-stack/tuka-web.env`（包括 `SESSION_SECRET`），不提供 AI 对话或同源代理。依赖和编译在开发机完成，远端仅接收镜像或 COPY 型打包产物。不要从镜像仓库拉取 `docker.io/arloor/app:stock-vite`。

### 3.2 Android BFF（`android-bff/`）

`android-bff/Dockerfile` 采用预编译产物打包（`quay.io/arloor/ubi-micro:10`），需先在 WSL Debian 原生文件系统交叉/本机编译 Linux Release 二进制再执行 [`android-bff/deploy.sh`](../android-bff/deploy.sh)：

```bash
BUILD_DIR="$HOME/build/tuka-android-bff"
mkdir -p "$BUILD_DIR"
find "$BUILD_DIR" -mindepth 1 -maxdepth 1 ! -name target -exec rm -rf {} +
tar -C /mnt/c/Users/arloor/tuka/android-bff --exclude=target -cf - . | tar -C "$BUILD_DIR" -xf -
"$BUILD_DIR/deploy.sh"
```

- 镜像：`quay.io/arloor/app:tuka-android-bff`（入口二进制 `/android-bff`）
- 远端更新：`ssh root@ttl.arloor.com "docker compose -f /opt/tuka-stack/compose.yaml pull android-bff && docker compose -f /opt/tuka-stack/compose.yaml up -d android-bff"`
- 关键环境变量：`RN_RELEASE_REPO_OWNER=arloor-dev`、`RN_RELEASE_REPO_NAME=tuka`（从 `arloor-dev/tuka` 拉取 Android GitHub Release）
- 验收：
  - `curl -fsS https://tuka.arloor.com/mobile-api/healthz` → `{"ok":true}`
  - `curl -fsS "https://tuka.arloor.com/mobile-api/api/mobile/app-release?currentVersion=0.1.10&currentVersionCode=1"` → 应返回最新 `vX.Y.Z+android.code.N`（兼容历史 `vX.Y.Z+code.N`）与 `release.apk` 下载地址。

### 3.2.1 公网加密中继 V3（`tuka-relay` / `relay/`）

**V2 不兼容**：需要 Go 1.27+、升级反代注册路由、替换白名单指纹并重新配对，见[迁移步骤](../relay/README.md#从-v2-升级不兼容)。

桌面托管或无头 `tukad` 通过 WSS 主动注册在线路由，手机和其他桌面端直接连接 Relay。内层 TLS 1.3 在目标 `tukad` 终止。局域网监听保持独立，公网中继默认关闭。

- **首次安装**。将 [Compose 模板](../deploy/stack/compose.yaml) 中的 `tuka-relay` 合并到宿主机的 `/opt/tuka-stack/compose.yaml`，填写证书域名和目录。准备 `/etc/tuka-stack/tuka-tunnel.env`，权限设为 `0600`。模板使用独立的 `env_file`，请勿提交该文件。
- **鉴权模式**。默认 `TUKA_RELAY_ALLOW_ANONYMOUS=false`。至少配置一项，可同时配置。缺失时服务拒绝启动。
  - `TUKA_RELAY_ACCESS_TOKENS` 使用逗号分隔的 `名称=令牌`。令牌至少 16 个字符，名称和令牌均不可重复。桌面端只填令牌值。提供错误令牌会在 WebSocket 升级前返回 401。
  - `TUKA_RELAY_ALLOWED_IDS` 使用逗号分隔的设备公钥指纹。在桌面端「设置 → 远程访问 → 公网中继」直接复制本机设备指纹（64 位小写十六进制），无需先配置中继。白名单内的设备无需令牌；若已保存令牌，改用白名单时点「清除令牌」并保存。两种方式都需要通过 ML-DSA-65 随机挑战签名。
- **限额**。鉴权模式不限制隧道、并发流、注册与握手速率、每日流量或带宽。显式设置 `TUKA_RELAY_ALLOW_ANONYMOUS=true` 会向任意能证明持有设备私钥的设备开放注册，此时所有连接均受[匿名配额](../relay/README.md#匿名模式配额)约束。仅在可信入口覆盖转发头后开启 `TUKA_RELAY_TRUST_PROXY=true`。
- **路由**。反代保留原始 Host（含非标准端口）和 WebSocket Upgrade。桌面端连接 `/tunnel/v3/connect`，客户端连接 `/i/<设备指纹>/e2e`，客户端外层不得携带 Authorization。业务鉴权仅在内层完成。请勿对外开放 `/_relay/`。
- **构建与部署**：在开发机设置 `REMOTE` 为 SSH 目标，例如 `REMOTE=deploy@host.example.com ./relay/deploy.sh`。[脚本](../relay/deploy.sh) 在本机交叉编译（`CGO_ENABLED=0 GOOS=linux GOARCH=amd64 go build -trimpath`），`relay/Dockerfile` 仅 `COPY --chmod=0755 build/tuka-relay`，推送 `quay.io/arloor/app:tuka-relay` 后由宿主机拉取并更新 Compose 的 `tuka-relay` 服务。禁止把源码拷到生产机或在其上编译。
- **变更与验收**。修改环境文件后执行 `docker compose up -d --force-recreate tuka-relay`。验证本机探活、桌面端「已连接」状态、一次性配对和配对后的 SSE。中继离线设备返回 503，普通 HTTP 业务路径返回 404。若变更失败，恢复上次可用的镜像和配置。
- **配对**。在桌面端「设置 → 远程访问 → 公网中继」填写已部署中继的 HTTPS 地址。桌面端配对码有效期 5 分钟，`tukad pair` 默认 4 小时。每次生成覆盖尚未使用的旧码，重启 `tukad` 后失效。

<a id="headless-relay"></a>
#### 无头目标首次接入与恢复

在目标机器上用专用服务账号和私有持久卷运行，不需要桌面应用。Unix 上数据目录须归该账号所有，且组和其他用户不可写，建议权限 `0700`。仅用中继时，主监听保持回环即可。新档案首次启动会生成中继身份，不会自动注册。旧档案中的桌面 LAN / Relay 开关不会自动启用无头入口，需分别显式开启一次。

```sh
# 服务进程；目录应仅服务账号可读写
TUKA_DATA_DIR=/srv/tuka/data tukad --headless --addr 127.0.0.1:18789
```

在另一终端以**同一服务账号**登录目标，容器部署则进入同一容器。CLI 通过数据目录发现正在运行的本机服务，不直接改配置。每条命令也可指定 `--data-dir /srv/tuka/data`。

```sh
export TUKA_DATA_DIR=/srv/tuka/data
tukad relay status  # 将 remote.tunnel.instanceId 公钥指纹交给中继管理员加入白名单
tukad relay enable --url https://relay.example.com
tukad relay status  # 等 remote.tunnel.state 变为 connected
tukad pair --ttl 30m
```

- **中继注册**：也可不用白名单，在 `relay enable` 后加 `--access-token-stdin` 从受保护的标准输入读取一行接入令牌。不要将令牌写进参数或日志。同一地址省略令牌会保留旧值；切换主机或端口须换新令牌，或用互斥的 `--clear-access-token` 清除旧值。启用只表示已保存并开始连接，`error` 时检查证书、网络、指纹白名单和接入令牌。
- **设备配对**：将 `pair` 输出的一次性链接私下交给可信 Desktop 或 Android 导入。默认 4 小时，可选 1 分钟至 30 天；新码覆盖旧码，未用的码重启失效。配对即授予实例管理权限，可修改模型、OAuth、微信/飞书和远程访问等设置。OAuth 在发起登录的桌面浏览器完成。能执行终端或命令的用户具有宿主账号能力，本机 CLI 不是同一账号内的安全沙箱。
- **凭据分离**：主监听由 `--addr` 决定，需固定直连时通过 `TUKA_DAEMON_TOKEN` 或 `--token-stdin` 注入稳定的高强度凭据（至少 32 字节）。不要拿它生成 LAN 配对链接。在桌面远程设置启用独立 LAN 时另选端口，监听成功后在目标执行 `tukad lan pair`。V1 链接含共享 Token，V3 则是一机一凭据；两者都不同于中继注册令牌。
- **断连与撤销**：切换或关闭正在使用的入口可能先断开。保留 SSH 或本机访问，用 `tukad relay status` 核对后再修正地址。`tukad relay disable` 停止注册但保留身份及已授权设备。`tukad relay devices` 列出设备，`tukad relay revoke <ID>` 撤销单台；`tukad lan rotate --yes` 重置共享 Token 并撤销**全部**中继设备，不影响主凭据。主凭据泄露需另行在宿主更换并重启。
- **保存和恢复**：保护整个数据目录，包括 `config.json`、`instance-id`、`relay-devices-v3.json` 和数据库。不要向其他机器复制在线身份或公开发现文件。身份损坏时从同一实例的可信备份恢复，不要将旧授权移植到新实例。
- **外部托管重启**：默认禁用。仅当守护程序会在进程**正常退出**后自动拉起时，才给服务启动命令追加 `--external-managed-restart`。只在失败时重启的策略不够。引擎不检测托管配置，也不自行拉起；声明错误会导致停机。保持数据卷、监听和主凭据稳定，核对重启后实例 ID 不变、`bootId` 已更新。运行中或等待答复时先处理任务，不要反复触发重启。

<a id="relay-tls"></a>
#### relay 证书权限与 HTTPS 上游

桌面端 Relay 地址填写实际域名，例如 `https://relay.example.com`，已有 `wss://` 地址仍可用。握手统一使用 WSS，回环地址也拒绝 `ws://` 和 `http://`。入口 `proxy.service` 终止公网 TLS，再向 relay 建立独立的 TLS 连接，内层业务数据始终加密。relay 要求 TLS 1.3，证书缺失、密钥不匹配、过期或域名错误时启动失败。

**宿主机准备**。核对反代证书目录中的证书链 `fullchain.cer` 和私钥 `key`。Compose 将该目录只读挂载到 `/run/tuka-relay-tls`，直接使用原文件。确认 UID `65532` 未被其他不受信任的服务占用，目录内没有该 UID 可读的其他私钥。不要挂载整个 ACME 账户目录。宿主机需要 Python 3、OpenSSL 和系统 CA，自动修复权限需要 `acl` 软件包。

**部署预检**。运行 [部署脚本](../relay/deploy.sh) 时，宿主机从 Compose 配置读取证书域名和只读挂载目录，验证证书链、域名、用途和密钥配对。脚本拉取新镜像，通过 `docker compose run --rm --no-deps -T tuka-relay --check-tls` 使用实际服务身份和挂载加载证书，不监听端口。

- 检查通过时保留现有权限。只有读取证书或私钥被拒绝（退出码 `77`）时，才给 UID `65532` 添加证书目录的穿越权限和上述两个文件的只读 ACL，然后重试一次。不会递归授权或修改父目录权限。
- 如需修复但存在 rootless、用户命名空间重映射或其他受掩码限制的 ACL 条目，脚本停止并提示核查。其他预检错误或复检失败时不替换运行中的服务。

**自动续期**。relay 每 30 秒重读原文件，成功后新握手使用新证书，已有 WSS 保持连接。加载失败时记录告警并保留上一份可用证书。acme.sh 正常覆盖已有文件时保留权限。若人工删除重建导致 ACL 丢失，重新执行部署预检流程即可修复。无需另设同步任务。

**在宿主机验证**。通过回环访问，并保留域名校验和 SNI。续期后对比以下两条证书序列号，检查两端证书是否一致及 relay 日志。

```sh
curl -fsS --noproxy '*' --resolve relay.example.com:4580:127.0.0.1 https://relay.example.com:4580/_relay/healthz
openssl x509 -in /etc/tuka-relay/tls/fullchain.cer -noout -serial -enddate
openssl s_client -connect 127.0.0.1:4580 -servername relay.example.com -verify_hostname relay.example.com -verify_return_error </dev/null 2>/dev/null | openssl x509 -noout -serial -enddate
```

**配置 `/etc/location.yaml`**。以下两个入口都需要支持 WebSocket，保留 `/i/` 前缀。

```yaml
relay.example.com:
  - location: /tunnel/v3/connect
    upstream:
      url_base: "https://relay.example.com:4580/tunnel/v3/connect"
      connect_to: "127.0.0.1:4580"
      tls_server_name: "relay.example.com"
      version: H1
      headers:
        Host: "#{host}"
        X-Forwarded-Host: "#{host}"
        X-Forwarded-Proto: "https"
  - location: /i/
    upstream:
      url_base: "https://relay.example.com:4580/i/"
      connect_to: "127.0.0.1:4580"
      tls_server_name: "relay.example.com"
      version: H1
      headers:
        Host: "#{host}"
        X-Forwarded-Host: "#{host}"
        X-Forwarded-Proto: "https"
```

### 3.3 Android 与桌面端的更新通道

三端以 `desktop/Cargo.toml` 的 `[package].version` 为准，只发布 `X.Y.Z`（稳定版）与 `X.Y.Z-alpha.N`（N 从 1 起，无前导零）。平台仍放在唯一的 `+` 之后，如 `v0.1.57-alpha.2+macos`、`v0.1.57-alpha.2+windows`、`v0.1.57-alpha.2+android.code.260`。平台独立发布，不要求同一天齐套。Android 共用签名、包名和跨通道全局递增的 `versionCode`；macOS 的 `CFBundleShortVersionString` 只写三段数字，应用内和安装包使用完整版本。

**先更新 Android BFF，再发布支持通道的稳定版客户端，最后启用 Alpha 发版。** 旧 Android 客户端未传 `channel` 时始终只收到稳定版。稳定版仅接收正式版；Alpha 同时接收 Alpha 和正式版。首次没有通道记录时按安装版本初始化，选择保存在本机，转正不退出 Alpha。切换通道立即重新检查，不降级；已安装的 Alpha 可等待新版稳定版。桌面端按 SemVer（忽略平台元数据），Android 按 `versionCode` 比较，均跳过草稿、未知预发布类型、标签和 GitHub 预发布标志冲突及缺少安装包的版本。

三个发布入口使用同一个 [版本规则模块](../scripts/release-version.cjs)。**每次推进只在一个平台指定参数**，其他平台同步对应提交后不带参数跟进；再次传 `--alpha` 会推进序号。下面以 macOS 先发为例，所有命令都带 `--dry-run`，各自基于磁盘当前版本预览，不会累积写入：

```bash
npm run release:macos -- --alpha --dry-run              # 0.1.56 → 0.1.57-alpha.1；已有 Alpha 时递增 N
npm run release:windows -- --dry-run                    # 跟随当前版本
npm run release:apk -- --dry-run                        # 跟随当前版本，只递增 code
npm run release:macos -- --stable --dry-run             # 仅 Alpha 可用：0.1.57-alpha.3 → 0.1.57
npm run release:apk -- --bump minor --alpha --dry-run   # 开始下一 minor 的 Alpha
node --test scripts/release-version.test.cjs
```

去掉 `--dry-run` 会实际构建、打标签、推送和发布。稳定版可用 `--bump patch|minor|major` 直接发布新版；Alpha 不能只传 `--bump`，必须显式选择 `--stable` 转正或配合 `--alpha` 开始新系列。`--version` 单独指定完整版本，不允许倒退。Android 兼容 `--bump-version`。转正生成新包、新标签和新 Release，不能覆盖原 Alpha。自动生成的稳定版说明以上一条同平台稳定版 Tag 为起点，Alpha 以上一条同平台可用 Tag 为起点；发版前同步 Git 标签。所有 Alpha 使用 `--prerelease --latest=false`，仅 Android 稳定版设置 `--latest`。

#### Android 发布（`android/`）

发布前检查：
1. 确认本机 `android/local.properties` 已配置正确的 `sdk.dir`，且**不包含**任何 `tukad` Token（APK 严禁内嵌任何 daemon Token）；
2. 确认 Git 工作区干净（无未提交修改）且 `gh auth status` 已登录。

在仓库根目录执行：

```bash
# 默认仅递增 versionCode，语义化版本沿用 desktop/Cargo.toml
npm run release:apk

# 需要同时递增共享语义化版本号时
npm run release:apk -- --bump-version patch   # 或 minor / major
```

脚本 [`android/scripts/release-native.js`](../android/scripts/release-native.js) 会依次执行：
1. 读取 [`desktop/Cargo.toml`](../desktop/Cargo.toml) 的共享 SemVer，递增 [`android/version.properties`](../android/version.properties) 的 `versionCode`，并把 `versionName` 同步为该 SemVer；
2. 执行 `assembleProdRelease`（未提供 `keystore.properties` 时回退使用 `android/debug.keystore`，保持与历史版本同签名以支持覆盖安装）；
3. 复制产物到 `android/dist/release.apk`；
4. 提交 `chore(android): release vX.Y.Z+android.code.N`、打 Tag 并推送到 `origin`；
5. 按上面的通道规则调用 `gh release create` 在 `arloor-dev/tuka` 创建 GitHub Release 并上传 `release.apk`。手机升级校验仍只比较 `versionCode`。

### 3.4 Desktop 桌面端打包与发布（`desktop/`）

macOS、Windows 与 Android 共用 [`desktop/Cargo.toml`](../desktop/Cargo.toml) 里的 SemVer，发布动作按平台分开，用 SemVer build metadata 标注本次产物。Android 另有独立递增的 `versionCode`。

| 平台 | Git 标签 | 如何发布 |
| --- | --- | --- |
| macOS | `vX.Y.Z+macos`（兼容旧 `macos-vX.Y.Z`） | 仅在 macOS 本机执行 `npm run release:macos`，不使用 GitHub Actions |
| Windows | `vX.Y.Z+windows`（兼容旧 `Windows-vX.Y.Z`） | 仅在 Windows 本机手动执行，不使用 GitHub Actions |
| Android | `vX.Y.Z+android.code.N`（兼容旧 `vX.Y.Z+code.N`） | `npm run release:apk`；升级检查用 `versionCode` |

桌面端默认只补发当前版本尚未存在的平台标签；`--alpha`、`--stable`、`--bump` 或 `--version` 可更新共享版本。Android 每次发版都会递增 `versionCode`，因此同一 SemVer 可以发布多个 Android 构建；需要同步递增 SemVer 时使用 `--bump-version`。

**更新检查与发布仓库**：桌面端和 Android BFF 默认查询 `arloor-dev/tuka` 的 Releases 列表，按每页 100 条向后查找，避免连续发布 Alpha 挤出稳定版。`TUKA_UPDATE_RELEASES_URL` 只覆盖桌面端 API 地址。Android BFF 缓存候选列表 60 秒，按完整 Tag 下载指定 APK。

本地打包详见 [`docs/architecture.md#4-打包内置工具与平台签名`](architecture.md#4-打包内置工具与平台签名)：

```bash
# macOS 本地打包并安装
./scripts/bundle-macos.sh --install

# macOS 本地输出 DMG 安装包
./scripts/bundle-macos.sh --version 0.1.8 --output-dmg dist/Tuka-v0.1.8-macos-arm64.dmg
```

```powershell
# Windows 本地打包
.\scripts\bundle-windows.ps1
.\scripts\bundle-windows.ps1 -Install
```

#### Windows 手动发布

在 Windows 上、仓库根目录执行。需要工作区干净，且 `gh auth status` 已登录。此流程没有 workflow 文件，推送 `v*+windows` 标签也不会触发 GitHub Actions。

```powershell
# 给当前 desktop/Cargo.toml 版本补打 Windows 标签（已有 v0.1.10+macos 时，这里发 v0.1.10+windows）
npm run release:windows

# 共享版本号往后推一档，只发布 Windows。若 macOS 还没发过当前版本，脚本会先警告
npm run release:windows -- --bump patch   # 或 minor / major

# 演练，不修改文件、不打包、不推送
npm run release:windows -- --dry-run
```

脚本 [`scripts/release-windows.mjs`](../scripts/release-windows.mjs) 会依次：

1. 读取 `desktop/Cargo.toml` 的 `[package].version`；版本变化时同时改 `desktop/Cargo.toml` 与 `desktop/Cargo.lock`；
2. 调用 [`scripts/bundle-windows.ps1`](../scripts/bundle-windows.ps1) 生成本机 `dist/Tuka`，并写入 `version.txt`；
3. 用本机 Inno Setup 6（`ISCC.exe`）编译 `dist/release/Tuka-Setup-X.Y.Z-windows-<arch>.exe`，并写 `SHA256SUMS.txt`。安装包按当前用户安装到 `%LOCALAPPDATA%\Programs\Tuka`，创建开始菜单快捷方式，可在「应用」中卸载；
4. 版本有变化时提交 `chore(windows): release vX.Y.Z+windows`，创建 annotated tag 并推送到 `origin`；
5. 调用 `gh release create` 上传安装包。Release 使用 `--latest=false`，避免顶掉 Android 的最新版本标记；Alpha 标记为 prerelease。

#### macOS 本地发布（不使用 GitHub Actions）

在 macOS 上、仓库根目录执行。需要工作区干净、`gh auth status` 已登录，且本机登录钥匙串中已有签名证书（默认 `Tuka Local Code Signing`，由 `scripts/bundle-macos.sh` 自动维护并校验固定指纹）。原 Actions 工作流已停用为 [`.github/workflows/release-macos.yml.disabled`](../.github/workflows/release-macos.yml.disabled)，推送 `v*+macos` 标签不会触发 GitHub Actions。

```bash
# 给当前 desktop/Cargo.toml 版本补打 macOS 标签并本地打包发布
npm run release:macos

# 共享版本号往后推一档，本地打包签名并发布 macOS GitHub Release
npm run release:macos -- --bump patch   # 或 minor / major

# 附带自定义更新说明（可选 --notes 或 --notes-file）
npm run release:macos -- --bump patch --notes "- 优化设置页交互"

# 演练检查，不修改文件、不打包、不推送
npm run release:macos -- --dry-run
```

脚本 [`scripts/release-macos.mjs`](../scripts/release-macos.mjs) 会依次：

1. 读取 `desktop/Cargo.toml` 的 `[package].version`；版本变化时在构建前同步更新 `desktop/Cargo.toml` 与 `desktop/Cargo.lock`（失败自动回滚）；
2. 调用 [`scripts/bundle-macos.sh`](../scripts/bundle-macos.sh) 构建并签名 `dist/Tuka.app`，打包输出 `dist/release/Tuka-vX.Y.Z-macos-<arch>.dmg`，并写入 `dist/release/SHA256SUMS.txt`；
3. 版本有变化时提交 `chore(macos): release vX.Y.Z+macos`，创建 annotated tag 并推送到 `origin`；
4. 调用 `gh release create` 仅上传 `.dmg` 与 `SHA256SUMS.txt`。Release 使用 `--latest=false`，避免顶掉 Android 的最新版本标记；Alpha 标记为 prerelease。

---

## 4. Argo CD / k3s GitOps 同步（`../settings`）

k3s 集群由 `argocd/settings` 应用自动同步 `https://github.com/arloor/settings` 的 `k3s/` 目录（已启用 `automated.prune: true`）：

> 云端 `tukad` 的 `../settings/k3s/tuka-agent.yaml` 已删除，Argo CD 同步时会自动 prune。

操作规范：
1. 修改 `../settings` 前必须先拉取最新远端：`git -C ../settings pull --ff-only`；
2. 修改后在 `../settings` 提交并推送到 `origin/master`；
3. 如需立即触发同步验证（在 WSL Debian）：

   ```bash
   kubectl --context default annotate application settings -n argocd argocd.argoproj.io/refresh=hard --overwrite
   kubectl --context default get application settings -n argocd -o wide
   ```

---

## 5. 发版前安全检查清单

由于 `arloor-dev/tuka` 为公开仓库，每次提交推送前请确认：
- `android/gradle.properties`、`android/app/build.gradle.kts` 及产出的 APK 均不包含任何 `tukad` Token（`release-native.js` 亦会拦截历史 `TUKA_DEFAULT_*` 密钥配置）；
- `android-bff/deploy/k8s/android-bff.yaml`、`*.env.example` 均仅包含占位符，不含真实数据库密码、会话密钥或 GitHub PAT；
- `git status` 未追踪任何 `.env`、`local.properties`、`keystore.properties`、`*.apk` 或构建产物目录；
- 仓库内文件与 `*.env.example` 不包含真实中继接入令牌或远程访问 Token。服务端的接入令牌只写入 relay 宿主机的 `/etc/tuka-stack/tuka-tunnel.env`（权限 `0600`，不入 Git）。入口反代与 relay 日志不记录 `Authorization`、接入令牌或完整查询串。
