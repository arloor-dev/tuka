# Android 应用测试最佳实践

## 执行原则

- 优先用稳定的 `testTag` 定位元素，并启用 `testTagsAsResourceId`，避免依赖文案或屏幕坐标。
- 动作与断言使用结构化协议，例如：

```json
{"visible": "home.profile"}
{"notVisible": "common.loading"}
{"enabled": "order.submit"}
{"selected": "settings.darkMode"}
{"activity": "MainActivity"}
{"textEquals": {"id": "cart.total", "value": "¥100.00"}}
```

- 使用条件等待代替固定休眠。轮询 Activity、进程或轻量测试接口，只在关键检查点采集完整 UI 树；不要高频执行 UI dump。
- 为页面生成精简 UI JSON 和页面指纹，便于判断状态、重放动作及定位失败。

## 截图与视觉分析

仅在未知页面或系统弹窗、自定义绘制区域、点击异常、布局/颜色/图片校验，或 UI 树与画面不一致时使用视觉分析。

- 决策图宽度缩放至 720～1080 px；已知目标位置时优先截取局部区域。
- 可用感知哈希判断画面是否变化。
- 保留原始尺寸和缩放比例，确保坐标可还原。
- 失败时保存原图；成功流程只保留缩略图或关键检查点。

## 固定测试环境

执行前统一 Android API、分辨率、DPI、方向、语言、字体/显示缩放和时区；固定输入法并关闭自动纠错。清理应用数据或恢复明确的模拟器快照，通过测试 API 创建业务数据，必要时用 Deep Link 直达页面。只使用 sandbox 后端，禁止触发真实支付或短信。

关闭系统动画：

```shell
adb shell settings put global window_animation_scale 0
adb shell settings put global transition_animation_scale 0
adb shell settings put global animator_duration_scale 0
```

## 探索与回归分层

Codex/ADB 用于探索未知流程、处理异常和分析失败；稳定流程应重放 3～5 次，再沉淀为确定性测试：

1. Compose 页面使用 Compose UI Test。
2. 系统权限、通知栏、文件选择器和跨应用流程使用 UiAutomator。
3. CI 运行确定性回归；失败时再分析截图、UI 树和日志。

```kotlin
composeRule.onNodeWithTag("login.email").performTextInput(testUser.email)
composeRule.onNodeWithTag("login.password").performTextInput(testUser.password)
composeRule.onNodeWithTag("login.submit").performClick()
composeRule.onNodeWithTag("home.profile").assertIsDisplayed()
```

优先落地：统一 `testTag` 规范、UI 树转精简 JSON、结构化动作协议，以及把成功流程转为 Compose UI Test。
