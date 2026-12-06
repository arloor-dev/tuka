# AGENTS.md

## 仓库概览

`tuka` 是统一多端 Monorepo（**不使用 Git Submodule**），在一个仓库内维护守护进程与全平台客户端：

| 路径 | 名称 | 技术栈 | 角色 |
| --- | --- | --- | --- |
| `daemon/` | `tukad` | Go (ADK v2 + SQLite WAL) | 本地 Sidecar / 云端无头 AI Agent 引擎 |
| `desktop/` | `tuka-desktop` | Rust + GPUI | Windows / macOS 原生桌面端 |
| `android/` | `tuka-android` | Kotlin + Jetpack Compose | 原生 Android 客户端 |
| `web/` | `tuka-web` | React Router 7 + React 19 + MySQL | Web 端页面与同源 BFF |
| `android-bff/` | `android-bff` | Rust (axum + sqlx/MySQL) | Android 端登录、自选股、人气榜、版本更新 BFF |

子目录内含各自更细的约定文档：[`android/AGENTS.md`](android/AGENTS.md)、[`web/AGENTS.md`](web/AGENTS.md)、[`android-bff/AGENTS.md`](android-bff/AGENTS.md)。

## 品牌图标（单一数据源）

全平台品牌图标统一由 [`desktop/assets/tuka.svg`](desktop/assets/tuka.svg) 派生：

```bash
python scripts/generate-icons.py
```

该脚本会同步生成：
- Desktop：`desktop/assets/tuka.ico`、`tray.rgba`（macOS 上另生成 `tuka.icns`）
- Web：`web/public/tuka.svg`、`favicon.ico`、`logo.png`、`share-card-logo-v2.png`
- Android：`android/app/src/main/res/mipmap-{mdpi..xxxhdpi}/ic_launcher{,_round}.png`（配合 `mipmap-anydpi-v26/` 的 Adaptive Icon 矢量资源）

## 常用构建与测试命令

- **Daemon**：`cd daemon && go test -gcflags="all=-N -l" ./...`
- **Desktop**：`cd desktop && cargo test --offline`
- **Android BFF**：`cd android-bff && cargo test`（`.cargo/config.toml` 默认 `SQLX_OFFLINE=true`）
- **Web**：`npm run web:typecheck` / `npm run web:build` / `npm run web:dev`
- **Android**：`npm run android:build:prod:debug` / `npm run android:debug:device` / `npm run release:apk`

## 部署

- 云端无头 `tukad`：`deploy/tukad-cloud/deploy-k3s.sh`（镜像 `quay.io/arloor/app:tuka`）
- Web：`web/deploy.sh`（镜像 `docker.io/arloor/app:tuka-web`，Compose 服务 `web`）
- Android BFF：`android-bff/deploy.sh`（镜像 `quay.io/arloor/app:tuka-android-bff`，Compose 服务 `android-bff`）
- 编排参考：`deploy/stack/compose.yaml`
