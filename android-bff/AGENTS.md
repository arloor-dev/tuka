# android-bff

接口清单、环境变量和本地运行见 [README.md](README.md)。

## 接口边界

- 只提供 `/healthz` 和 `/api/mobile/*`（登录、账号、自选股、人气榜、应用更新）。Android 直接访问用户配置的 `tukad`，不经本服务转发会话或媒体。
- 修改移动端接口时同步核对 Android 的 `MobileApiService.kt` 及契约测试。
