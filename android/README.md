# Tuka Android (`android/`)

Tuka Monorepo 的纯原生 Android 客户端（Kotlin + Jetpack Compose，原 `stock-android-native`）。

## 关键点

- `prod` flavor：`com.anonymous.stocknative`（正式包名，保持覆盖安装兼容）。
- AI 助手的默认云端目标通过 `android-bff` 的 `/api/agent/tuka/*` 登录态代理访问无头 `tukad`，APK 不内置守护进程密钥。手动添加或通过 `tuka://connect` 配对的目标由 App 直连。
- 移动端接口（登录、自选股、人气榜、更新检查）由同仓 [`android-bff/`](../android-bff/README.md) 提供。
- **实时行情请求内置在 Android 端**，直接访问东方财富、腾讯或新浪公开接口，不经过后端。
- Android 聊天 SSE / 断线恢复 / 附件：[docs/android-agent-client.md](docs/android-agent-client.md)。

## 构建

在 `android/` 目录，或在 Tuka 仓库根目录：

```bash
npm run android:build:prod:debug
npm run android:build:prod:release
```

## 真机调试（便捷命令）

```bash
npm run android:debug:device
```

默认行为：

1. 执行 `installProdDebug`
2. 自动检测在线 Android 设备
3. 安装后自动拉起 App（`com.anonymous.stocknative.debug`）

如果连接了多台设备，可先设置 `ANDROID_SERIAL` 指定目标设备。

产物路径：

- `app/build/outputs/apk/prod/debug/app-prod-debug.apk`
- `app/build/outputs/apk/prod/release/app-prod-release.apk`

## 发布脚本

```bash
npm run release:apk
```

默认行为：

1. 读取 `desktop/Cargo.toml` 的共享 SemVer，默认仅递增 `versionCode`，并把 `versionName` 同步为该 SemVer
2. 构建 `assembleProdRelease`
3. 复制 APK 到 `dist/release.apk`
4. 创建 `vX.Y.Z+android.code.N` 格式的 GitHub Release tag；客户端更新判断优先使用其中的 `versionCode`

需要同时递增语义化版本时显式传参：

```bash
npm run release:apk -- --bump-version patch
npm run release:apk -- --bump-version minor
npm run release:apk -- --bump-version major
```

旧的位置参数形式（如 `npm run release:apk -- patch`）仍可使用。

版本文件示例：

```properties
versionCode = 216
versionName = 0.1.10
```

`versionName` 只是 Cargo.toml 的同步副本；Gradle 构建时直接读取 `desktop/Cargo.toml`。

## 签名

当前仓库没有历史 release keystore；若使用新签名发布，旧 RN 包无法覆盖安装。

默认策略（为了与 `stock-rn` 保持同签名）：

1. 优先使用 `android/keystore.properties`（正式签名）
2. 未提供时，使用 `android/debug.keystore`
3. 两者都不存在时，构建直接失败（避免误用不同签名）

在 `android/keystore.properties` 填入：

```properties
storeFile=./app/release.keystore
storePassword=your_store_password
keyAlias=your_alias
keyPassword=your_key_password
```
