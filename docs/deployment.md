# 部署、发版与运维指南

本文档描述 `tuka` Monorepo 各端的生产拓扑、镜像构建约定、发版流程与 Argo CD GitOps 维护方式。

---

## 1. 生产架构与路由拓扑

```mermaid
flowchart LR
    Client["浏览器 / Android 客户端"] -->|HTTPS| Proxy["ttl.arloor.com\nproxy.service (/etc/location.yaml)"]

    Proxy -->|"tuke.arloor.com/"| Web["Compose: web\n127.0.0.1:7780\ndocker.io/arloor/app:tuka-web"]
    Proxy -->|"tuke.arloor.com/mobile-api/"| BFF["Compose: android-bff\n127.0.0.1:4560\nquay.io/arloor/app:tuka-android-bff"]
    Proxy -->|"HTTPS / WSS\nrelay.example.com/tunnel/v1/connect\n& /i/<instance>/"| Relay["Compose: tuka-relay\n127.0.0.1:4580\nquay.io/arloor/app:tuka-relay"]
    DesktopPC["桌面端本机 tukad\nRemoteHandler()"] ==>|"出站 WSS 443 + yamux"| Proxy

    Web -->|wg0| K3sTuka["k3s: default/tuka-agent\n192.168.5.16:18790\nquay.io/arloor/app:tuka"]
    Web -->|wg0 兼容| K3sTuke["k3s: default/tuke-agent\n192.168.5.16:8080"]
    BFF -->|wg0| K3sTuka
    BFF -->|GitHub API| GH["GitHub Releases\narloor-dev/tuka (release.apk)"]
    BFF -->|wg0 兼容| K3sTuke
```

核心宿主机与集群分工：
- **Compose 宿主机（Docker Compose `/opt/stock-stack/compose.yaml`）**：运行 `web`、`android-bff`、`tuka-relay` 与同机 `media-gateway`，密钥存放在服务器 `/etc/stock-stack/*.env`（权限 `0600`，不入 Git）。编排模板参考 [`deploy/stack/compose.yaml`](../deploy/stack/compose.yaml)。`tuka-relay` 在 `127.0.0.1:4580` 提供 HTTPS，只读挂载 `proxy.service` 的证书输出目录，单独引入 `/etc/stock-stack/tuka-tunnel.env`（仅 `TUKA_RELAY_INSTANCES`），不继承业务服务代理变量。
- **k3s（`kubectl context=default`，`default` namespace）**：运行云端无头 `tuka-agent`（`replicas: 1`，PVC `tuka-agent-data`）。
- **公网反代**：`ttl.arloor.com` 的 `proxy.service`（`/etc/location.yaml`，改动后执行 `systemctl restart proxy.service`）。

---

## 2. Docker Buildx 统一构建规范

在 Windows 宿主机上使用 Buildx 构建并推送镜像时，遵循以下约定。Web 部署脚本不走 Buildx 推送，见第 3.2 节。

1. **禁止在 `/mnt/*` 路径直接构建**：进入 WSL Debian（`wsl -d debian`），将对应目录同步到 WSL 原生文件系统（如 `~/build/tuka-web`、`~/build/tuka-android-bff`、`~/build/tuka`）后再编译和 `docker buildx build`。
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

3. **Registry 缓存命名固定**：`--cache-from type=registry,ref=<image>-buildcache` 与 `--cache-to type=registry,ref=<image>-buildcache,mode=max`（云端 `tukad` 使用 BuildKit `--mount=type=cache` 持久化 Go 模块与编译缓存，默认 `CACHE_MODE=inline` 直接将 runtime 缓存元数据内联到镜像 manifest 以避免重复上传新层；按需可传 `CACHE_MODE=max` 或 `PULL=1`）。

---

## 3. 各模块部署与发版流程

### 3.1 云端无头 `tukad`（k3s `tuka-agent`）

在开发机执行 [`deploy/tukad-cloud/deploy-k3s.sh`](../deploy/tukad-cloud/deploy-k3s.sh)。脚本在宿主机交叉编译 Linux amd64 的静态 `tukad`，支持用 `TUKAD_BINARY` 指定已编译产物。WSL 下自动避开 `/mnt/*`，镜像只打包运行环境、二进制和内置技能。

```bash
./deploy/tukad-cloud/deploy-k3s.sh
```

执行内容：
1. 基于 `daemon/Dockerfile` 构建并推送 `quay.io/arloor/app:tuka`；
2. 触发 `kubectl --context default -n default rollout restart deployment/tuka-agent` 并等待 rollout 就绪。

### 3.2 Web 端（`web/`）

在开发机执行 [`web/deploy.sh`](../web/deploy.sh)。脚本会先本机 `npm ci` / `npm run build`，按 `package-lock.json` + `web/Dockerfile.deps` 哈希维护独立的依赖基础镜像 `tuka-web-deps:<hash>`（基于 `node:26.15.0-alpine`），再以 `web/Dockerfile` 在该干净底包上仅 `COPY build ./build` 打出 `docker.io/arloor/app:tuka-web`（生产机不再编译，也不再在旧 `tuka-web` 镜像上叠层导致体积膨胀）：

```bash
./web/deploy.sh
```

`docker.io/arloor/app:tuka-web` 是镜像标签。脚本不推送到镜像仓库，也不在生产机拉取该标签。根据开发机是否有 `docker` 命令，选择以下路径：

- **有 Docker**：在开发机组装运行镜像，通过 `docker save`、gzip 和 SSH 传输到远端，再由 `docker load` 加载。
- **无 Docker**：上传本机编译的 `build/` 和运行镜像 Dockerfile，远端只组装镜像。远端缺少对应哈希的依赖底包时，才在开发机安装并上传 Linux 生产依赖，供远端组装底包。

两条路径最后都在远端执行 `docker compose -f /opt/stock-stack/compose.yaml up -d --force-recreate --no-deps web`。不要在此之前拉取同名镜像，否则可能覆盖刚传输或组装的版本。

- 验收：`curl -fsSI https://tuke.arloor.com/tuka.svg` 与访问 `https://tuke.arloor.com/login`。
- 生产路径不得再使用带 `npm ci` / `npm run build` 的多阶段 Dockerfile。

### 3.3 Android BFF（`android-bff/`）

`android-bff/Dockerfile` 采用预编译产物打包（`quay.io/arloor/ubi-micro:10`），需先在 WSL Debian 原生文件系统交叉/本机编译 Linux Release 二进制再执行 [`android-bff/deploy.sh`](../android-bff/deploy.sh)：

```bash
BUILD_DIR="$HOME/build/tuka-android-bff"
mkdir -p "$BUILD_DIR"
find "$BUILD_DIR" -mindepth 1 -maxdepth 1 ! -name target -exec rm -rf {} +
tar -C /mnt/c/Users/arloor/tuka/android-bff --exclude=target -cf - . | tar -C "$BUILD_DIR" -xf -
"$BUILD_DIR/deploy.sh"
```

- 镜像：`quay.io/arloor/app:tuka-android-bff`（入口二进制 `/android-bff`）
- 远端更新：`ssh root@ttl.arloor.com "docker compose -f /opt/stock-stack/compose.yaml pull android-bff && docker compose -f /opt/stock-stack/compose.yaml up -d android-bff"`
- 关键环境变量：`RN_RELEASE_REPO_OWNER=arloor-dev`、`RN_RELEASE_REPO_NAME=tuka`（从 `arloor-dev/tuka` 拉取 Android GitHub Release）、`TUKA_DEFAULT_URL=http://192.168.5.16:18790`（`compose.yaml`）与 `TUKA_DEFAULT_TOKEN`（存放于服务器 `/etc/stock-stack/stock-mobile-api.env`，供 `/api/agent/tuka/*` 登录态代理转发）
- 验收：
  - `curl -fsS https://tuke.arloor.com/mobile-api/healthz` → `{"ok":true}`
  - `curl -fsS "https://tuke.arloor.com/mobile-api/api/mobile/app-release?currentVersion=0.1.10&currentVersionCode=1"` → 应返回最新 `vX.Y.Z+android.code.N`（兼容历史 `vX.Y.Z+code.N`）与 `release.apk` 下载地址。

### 3.3.1 局域网桌面端出站隧道（`tuka-relay` / `relay/`）

新版桌面端通过 WSS 主动注册在线路由，手机、Web 和其他桌面端直接连接 Relay。内层 TLS 1.3 在目标 `tukad` 终止。局域网监听保持独立，公网中继默认关闭。

**公共 v2** 使用 [Compose 模板](../deploy/stack/compose.yaml)，填写域名、证书链和私钥挂载位置即可。桌面端内置地址为 `https://relay.arloor.com`，发布前需要完成对应 DNS、证书和入口配置。自建用户可覆盖地址。无需 `tuka-tunnel.env` 或实例密钥。代理需要保留 Host（含非标准端口），两个入口都要支持 WebSocket Upgrade。前置代理清理转发头后才可启用 `TUKA_RELAY_TRUST_PROXY=true` 进行来源限流。公网服务应同时在入口设置连接和流量上限。

**兼容旧版** 时保留原有 `env_file` 和 `/tunnel/v1/connect`。存在实例列表的服务默认仅开放 v1，另设 `TUKA_RELAY_PUBLIC=true` 才会兼容 v2。升级现有私有服务时不要直接移除白名单。以下表格及密钥操作只适用于 v1。

| 实例 ID | Relay 地址 | 配对使用的公网访问地址 |
| --- | --- | --- |
| `node-a` | `https://relay.example.com` | `https://relay.example.com/i/node-a` |
| `node-b` | `https://relay.example.com` | `https://relay.example.com/i/node-b` |

- **路由**。各设备均通过 `GET /tunnel/v1/connect` 握手，使用各自的 `Authorization: Bearer <tunnel-secret>` 和 `X-Tuka-Instance-ID`。反代保留实例前缀，relay 转发时去掉前缀。所有业务请求统一走 `/i/<实例ID>/`，根路径业务接口和 `/_relay/` 不对外开放。已配对客户端需使用对应实例的公网地址，原 remote token 不变。
- **业务鉴权**：隧道复用 daemon remote token（配对协议 `tuka://connect?v=1&url=...&token=...` 不变）、媒体 ticket 和 `ScopeRemoteClient`；远端仍无法调用管理接口（403），relay 不配置、不持久化 remote token。
- **首次安装**：获得上线授权后，将 [Compose 模板](../deploy/stack/compose.yaml) 的 `tuka-relay` 合并进宿主机的 `/opt/stock-stack/compose.yaml`，替换 `TUKA_RELAY_TLS_SERVER_NAME` 和证书目录挂载的 `source`，旧版私有模式需另外准备实例密钥。部署脚本会检查 Compose、证书权限与证书链，启动后通过 HTTPS 探活。
- **构建与部署**：在开发机设置 `REMOTE` 为 SSH 目标，例如 `REMOTE=deploy@host.example.com ./relay/deploy.sh`。[脚本](../relay/deploy.sh) 在本机交叉编译（`CGO_ENABLED=0 GOOS=linux GOARCH=amd64 go build -trimpath`），`relay/Dockerfile` 仅 `COPY --chmod=0755 build/tuka-relay`，推送 `quay.io/arloor/app:tuka-relay` 后由宿主机拉取并更新 Compose 的 `tuka-relay` 服务。禁止把源码拷到生产机或在其上编译。
- **实例密钥**。通过可信渠道写入宿主机 `/etc/stock-stack/tuka-tunnel.env`（权限 `0600`），格式为 `TUKA_RELAY_INSTANCES=node-a=<secret-a>,node-b=<secret-b>`，各使用独立的 64 位小写十六进制密钥。日志、状态和二维码不得出现 tunnel secret 或完整查询串。
- **验收与回滚**。先验证各实例的 `/healthz`、`/api/chat/capabilities`、SSE 和跨实例拒绝访问，确认无前缀的业务请求返回 404。部署前备份反代和实例配置，失败时恢复上一可用的配置与镜像，核对已配对地址和域名解析。
- **密钥轮换**：在维护窗口点击设置页「重置隧道密钥」或在桌面端本机调用 `POST /api/chat/remote/tunnel/secret/rotate`，同步更新宿主机的 `/etc/stock-stack/tuka-tunnel.env` 并 `docker compose up -d --force-recreate tuka-relay`（仅 `restart` 不会重载 env）；验证旧密钥 401、新密钥可连、原配对 token 未变化。
- **限额与排障**：单实例 64 条活跃流、全局 96 条（超限 503）；WSS 握手 15s、开流 10s、普通响应头 60s、上传/长操作响应头与上传读入 5m、请求体 64 MiB、容器内存 128 MiB。`/i/<id>` 离线返回 503，未知实例/歧义路径 404；可用本机 relay 探活区分 relay 进程与桌面端离线。状态可在桌面端「远程访问」页或 `GET /api/chat/remote/status` 的 `remote.tunnel` 查看。

<a id="relay-tls"></a>
#### relay 证书权限与 HTTPS 上游

桌面端 Relay 地址填写实际域名，例如 `https://relay.example.com`，已有 `wss://` 地址仍可用。握手统一使用 WSS，回环地址也拒绝 `ws://` 和 `http://`。入口 `proxy.service` 终止公网 TLS，再向 relay 建立独立的 TLS 连接，v2 的两段外层连接只能看到路由和内层密文，v1 可读取业务内容。relay 要求 TLS 1.2 及以上，证书缺失、密钥不匹配、过期或域名错误时启动失败。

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

**配置 `/etc/location.yaml`**。以下为 v2 示例，`/i/` 前缀须保留。如需兼容旧设备，额外添加同样的 `/tunnel/v1/connect` 规则。

```yaml
relay.example.com:
  - location: /tunnel/v2/connect
    upstream:
      url_base: "https://relay.example.com:4580/tunnel/v2/connect"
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

### 3.4 Android 正式版发布（`android/`）

发布前检查：
1. 确认本机 `android/local.properties` 已配置正确的 `sdk.dir`，且**不包含**任何 `TUKA_DEFAULT_TOKEN`（默认云端目标由 `android-bff` 登录态代理访问，APK 严禁内嵌任何 daemon Token）；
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
5. 调用 `gh release create --latest` 在 `arloor-dev/tuka` 创建 GitHub Release 并上传 `release.apk`。手机升级校验仍只比较 `versionCode`。

### 3.5 Desktop 桌面端打包与发布（`desktop/`）

macOS、Windows 与 Android 共用 [`desktop/Cargo.toml`](../desktop/Cargo.toml) 里的 SemVer，发布动作按平台分开，用 SemVer build metadata 标注本次产物。Android 另有独立递增的 `versionCode`。

| 平台 | Git 标签 | 如何发布 |
| --- | --- | --- |
| macOS | `vX.Y.Z+macos`（兼容旧 `macos-vX.Y.Z`） | 仅在 macOS 本机执行 `npm run release:macos`，不使用 GitHub Actions |
| Windows | `vX.Y.Z+windows`（兼容旧 `Windows-vX.Y.Z`） | 仅在 Windows 本机手动执行，不使用 GitHub Actions |
| Android | `vX.Y.Z+android.code.N`（兼容旧 `vX.Y.Z+code.N`） | `npm run release:apk`；升级检查用 `versionCode` |

桌面端默认只补发当前版本尚未存在的平台标签；`--bump` 或 `--version` 可更新共享版本。Android 每次发版都会递增 `versionCode`，因此同一 SemVer 可以发布多个 Android 构建；需要同步递增 SemVer 时使用 `--bump-version`。

**更新检查与发布仓库**：发布仓库和 Android BFF 默认查询的仓库是 `arloor-dev/tuka`。[桌面更新器](../desktop/src/updater.rs) 的默认 Releases API 和备用网页地址仍指向 `arloor/tuka`；`TUKA_UPDATE_RELEASES_URL` 只覆盖 API 地址。排查更新时应区分发布目标与客户端实际查询地址。

本地打包详见 [`docs/architecture.md#4-打包内置工具与平台签名`](architecture.md#4-打包内置工具与平台签名)：

```bash
# macOS 本地打包并安装
./scripts/bundle-macos.sh --install

# macOS 本地顺带输出 .dmg 与 .zip
./scripts/bundle-macos.sh --version 0.1.8 --output-dmg dist/Tuka-v0.1.8-macos-arm64.dmg --output-zip dist/Tuka-v0.1.8-macos-arm64.zip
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

1. 读取 `desktop/Cargo.toml` 的 `[package].version`；只有 `--bump` 或 `--version` 才同时改 `desktop/Cargo.toml` 与 `desktop/Cargo.lock`；
2. 调用 [`scripts/bundle-windows.ps1`](../scripts/bundle-windows.ps1) 生成本机 `dist/Tuka`，并写入 `version.txt`；
3. 用本机 Inno Setup 6（`ISCC.exe`）编译 `dist/release/Tuka-Setup-X.Y.Z-windows-<arch>.exe`，并写 `SHA256SUMS.txt`。安装包按当前用户安装到 `%LOCALAPPDATA%\Programs\Tuka`，创建开始菜单快捷方式，可在「应用」中卸载；
4. 版本有变化时提交 `chore(windows): release vX.Y.Z+windows`，创建 annotated tag 并推送到 `origin`；
5. 调用 `gh release create` 上传安装包。Release 使用 `--latest=false`，避免顶掉 Android 的最新版本标记；带 `-` 的版本号标记为 prerelease。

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

1. 读取 `desktop/Cargo.toml` 的 `[package].version`；只有 `--bump` 或 `--version` 才在构建前同步更新 `desktop/Cargo.toml` 与 `desktop/Cargo.lock`（失败自动回滚）；
2. 调用 [`scripts/bundle-macos.sh`](../scripts/bundle-macos.sh) 构建并签名 `dist/Tuka.app`，打包输出 `dist/release/Tuka-vX.Y.Z-macos-<arch>.dmg`、`dist/release/Tuka-vX.Y.Z-macos-<arch>.zip`，并写入 `dist/release/SHA256SUMS.txt`；
3. 版本有变化时提交 `chore(macos): release vX.Y.Z+macos`，创建 annotated tag 并推送到 `origin`；
4. 调用 `gh release create` 上传 `.dmg`、`.zip` 与 `SHA256SUMS.txt`。Release 使用 `--latest=false`，避免顶掉 Android 的最新版本标记；带 `-` 的版本号标记为 prerelease。

---

## 4. Argo CD / k3s GitOps 同步（`../settings`）

k3s 集群由 `argocd/settings` 应用自动同步 `https://github.com/arloor/settings` 的 `k3s/` 目录（已启用 `automated.prune: true`）：

- `../settings/k3s/tuka-agent.yaml`：云端无头 `tukad`（`replicas: 1`，`quay.io/arloor/app:tuka`）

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
- `android/gradle.properties`、`android/app/build.gradle.kts` 及产出的 APK 均不包含任何 `TUKA_DEFAULT_TOKEN`（`release-native.js` 亦会自动拦截）；
- `android-bff/deploy/k8s/android-bff.yaml`、`web/Dockerfile`、`*.env.example` 均仅包含占位符，不含真实数据库密码、会话密钥或 GitHub PAT；
- `git status` 未追踪任何 `.env`、`local.properties`、`keystore.properties`、`*.apk` 或构建产物目录；
- 仓库内文件与 `*.env.example` 不包含真实 tunnel secret 或 remote token；生产隧道密钥只写入 relay 宿主机的 `/etc/stock-stack/tuka-tunnel.env`（权限 `0600`，不入 Git）。入口反代与 relay 日志不记录 `Authorization`、握手 secret 或完整查询串。
