# AGENTS.md

## 模块概览

本目录 `android/` 是 Tuka Monorepo 中的纯原生 Android 客户端（Kotlin + Jetpack Compose，原 `stock-android-native`）。

同仓核心模块：

- `daemon/`：Go Google ADK v2 本地/云端无头引擎（`tukad`）
- `desktop/`：Rust + GPUI 原生桌面客户端
- `web/`：React Router 7 Web 端
- `android-bff/`：Rust 移动端 BFF 后端（登录、自选股、人气榜、版本检查）

## 依赖关系（客户端）

```
Android App（android/app/）
  ├─ 默认云端 AI    ──> 经 android-bff /api/agent/tuka/* 登录态代理访问云端无头 tukad（APK 不含静态密钥）
  ├─ 自定义 Tuka    ──> 直连用户手动/扫码配对的桌面端或局域网 tukad
  ├─ /api/mobile/*  ──> android-bff（登录、自选股、人气榜、版本检查）
  └─ 实时行情        ──> 客户端直连东方财富/新浪/腾讯，不经过任何后端
```

要点：

1. **移动端协议以 `android-bff/` 为准**：`/api/mobile/*` 的字段、鉴权、路径约定以 `android-bff/` 的 Rust 实现为参考。修改共享接口时需同步检查 Android 调用方（`app/src/main/java/com/anonymous/stocknative/nativeapp/core/network/MobileApiService.kt`）。
2. **实时行情例外**：App 内置实时行情请求（东方财富/新浪/腾讯公开接口），不调用后端 `/api/mobile/realtime`。

相关文档：

- Android Agent 客户端（SSE / 续传 / 附件）：[docs/android-agent-client.md](docs/android-agent-client.md)
- 移动端接口与环境变量：[../android-bff/README.md](../android-bff/README.md)

## 构建与发布

构建、安装、发布统一使用 `android/package.json`（或仓库根目录 `package.json` 转发命令，底层调用 `scripts/` 下的 node 脚本）：

- `npm run android:build:prod:debug` / `android:build:prod:release`：构建 APK
- `npm run android:debug:device`：安装到真机并自动拉起（多设备时用 `ANDROID_SERIAL` 指定）
- `npm run release:apk`：发布正式版（默认仅递增 `version.properties` 的 `versionCode`，`versionName` 取自 `desktop/Cargo.toml` → 构建 `assembleProdRelease` → 复制到 `android/dist/release.apk` → 在 `tuka` 仓库创建 `vX.Y.Z+android.code.N` tag & GitHub Release）；需要递增共享语义化版本时传 `--bump-version patch|minor|major`

默认使用安卓虚拟机启动；如果 adb 有连接真实设备，则会优先在真实设备上运行。

## 端到端验证

安卓项目使用 adb 交互并验证；执行前阅读并遵循 [`references/android-app-testing.md`](references/android-app-testing.md)。
