# 部署、发版与运维指南

本文档描述 `tuka` Monorepo 各端的生产拓扑、镜像构建约定、发版流程与 Argo CD GitOps 维护方式。

---

## 1. 生产架构与路由拓扑

```mermaid
flowchart LR
    Client["浏览器 / Android 客户端"] -->|HTTPS| Proxy["ttl.arloor.com\nproxy.service (/etc/location.yaml)"]

    Proxy -->|"tuke.arloor.com/"| Web["Compose: web\n127.0.0.1:7780\ndocker.io/arloor/app:tuka-web"]
    Proxy -->|"tuke.arloor.com/mobile-api/"| BFF["Compose: android-bff\n127.0.0.1:4560\nquay.io/arloor/app:tuka-android-bff"]
    Proxy -->|"tuka.arloor.com/"| DesktopPC["桌面端本机 tukad\n(WireGuard 10.0.0.7:18789)"]

    Web -->|wg0| K3sTuka["k3s: default/tuka-agent\n192.168.5.16:18790\nquay.io/arloor/app:tuka"]
    Web -->|wg0 兼容| K3sTuke["k3s: default/tuke-agent\n192.168.5.16:8080"]
    BFF -->|wg0| K3sTuka
    BFF -->|GitHub API| GH["GitHub Releases\narloor-dev/tuka (release.apk)"]
    BFF -->|wg0 兼容| K3sTuke
```

核心宿主机与集群分工：
- **`root@ttl.arloor.com`（Docker Compose `/opt/stock-stack/compose.yaml`）**：运行 `web`、`android-bff` 与同机 `media-gateway`，密钥存放在服务器 `/etc/stock-stack/*.env`（权限 `0600`，不入 Git）。编排模板参考 [`deploy/stack/compose.yaml`](../deploy/stack/compose.yaml)。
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

在 WSL Debian 中执行 [`deploy/tukad-cloud/deploy-k3s.sh`](../deploy/tukad-cloud/deploy-k3s.sh)（脚本会自动避开 `/mnt/*`，打包 `daemon/` 与 `builtin-skills/` 到 `~/build/tuka`）：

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
- `git status` 未追踪任何 `.env`、`local.properties`、`keystore.properties`、`*.apk` 或构建产物目录。
