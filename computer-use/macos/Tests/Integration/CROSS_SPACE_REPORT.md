# macOS 跨 Space 与全屏实测

2026-12-07，macOS 15.7.7（24G720），主显示器 1920×1080，Accessibility 和 Screen Recording 均已授权。使用当前工作树构建的 release `mac-ctl`。两轮分别完成 40 项和 36 项观测，覆盖 AppKit fixture、真实 GPUI 应用以及显式切换和归还焦点。生产代码的可见性门禁仍生效，候选 L1 和 L2 通过专用探针直接测量。

## 方法与前置验证

- 实测开始时用户前台为 Tuka，PID 7240、窗口 96125、Space 3303。试跑中也观测到用户前台的外部变化。正式测量用隔离 AppKit 全屏窗口作为前台，其中键盘 guard 接收并吞掉可能误投的事件。复测启动时用户原全屏为 Microsoft Edge（PID 65436、窗口 89238、Space 2964）。两轮结束都核对了各自的原全屏窗口 ID、活跃 PID 和 Space ID。
- 原生窗口位于普通桌面，包含 `NSButton`、AppKit checkbox、`NSTextField`、10 行 `NSTableView`、二维 `NSScrollView`、两个分别接受和拒绝 first mouse 的视图以及直接消费精确滚动的自绘视图。普通窗和覆盖窗在全屏实验 Space 均离屏，生产 CLI 报 `[other-space]`。普通桌面上读取了 81 个原生 AX 元素。进入全屏后，按 WindowServer ID 直接重新枚举未找到该 fixture 的 AXWindow，持有的 AXWindow 却仍可读到 82 个元素，生产 `snapshot` 按窗口属性匹配可读到 34 个投影节点。首次可见性和元素发现需要分别校验。
- 监控以 15 ms 为目标间隔，记录实时 `NSRunningApplication(pid).isActive`、系统级 `AXFocusedApplication`、两个 WindowServer 窗口的可见性、当前 Space ID、物理指针坐标和窗口顺序。第一轮 5,918 个样本，间隔中位数 15.04 ms、P95 21.74 ms、最大 70.16 ms。复测 5,289 个样本，中位数 14.94 ms、P95 21.70 ms、最大 57.11 ms。第一轮有 35 次系统级 AX 前台缺值，实时 active 路径仍能解析当时的前台。判定切屏看原全屏离开可见集合、目标进入可见集合或 Space ID 改变。独立记录 AX 暂缺和瞬间不一致。抬窗以层级 0 的重叠窗口相对次序、尤其是覆盖窗为参照。覆盖窗在普通桌面层级之上时才有该参照；此方法的时间分辨率受实际采样间隔限制。
- 每项保留动作前、动作返回后立即发起及额外等待后的 AX 与截图，并以 fixture 内部真实状态和事件为准。截图同时走生产 ScreenCaptureKit 优先路径与独立 `screencapture -l`；比较解码后的目标区域像素。滚轮和指针直接链接当前构建的 `EventInjector`，使用其私有事件源、field 51、窗口局部位置 SPI 及生产滚轮序列。键盘直接走生产的 PID-only 路径。真实 GPUI 只采集脱敏哈希和几何位置。两轮共 201 次观测，生产截图全部走 SCK 并成功，独立 `screencapture -l` 同样 201 次成功。

## L1 与 L2 实测矩阵

表中「四项稳定」指采样窗口内没有确认切屏、抢前台、移动物理指针或抬过覆盖窗。像素变化指采集到的变化区域，状态标签证据与控件自身区域分别说明。

| 实验 | 实际变化 | 不变量 | AX 与像素 |
| --- | --- | --- | --- |
| L1-1 NSButton `AXPress` | 返回 `-25204`（`cannotComplete`），action 计数 **0→1** | 四项稳定 | snapshot 中计数更新，两种截图的计数区域更新 |
| L1-2 checkbox `AXPress` | 返回 `-25204`，控件与 AXValue 均 **0→1** | 四项稳定 | snapshot 更新，SCK 复选框区域改变，两种截图的状态区域更新 |
| L1-3 text `AXSetValue` | 返回 0，控件和 AXValue 同步为 `AX Cross Space Ω`，field editor 同步 | 四项稳定 | snapshot 值和两种截图的文本区域更新 |
| L1-4 row `AXSelected` | 返回 0，选中行 **−1→3**，行属性 **0→1** | 四项稳定 | snapshot 更新，两种截图的表格和状态区域更新 |
| L1-5a scrollbar `AXValue` | 返回 0，垂直值 **0.247→0.62**，`documentVisibleRect.origin` **(110,680)→(110,343)** | 四项稳定 | snapshot 和两种截图的滚动内容更新 |
| L1-5b scrollbar `AXIncrement` | 返回 `-25206`（`actionUnsupported`）；位置和值不变 | 四项稳定 | AX 与像素不变 |
| L1-5c scrollbar `AXDecrement` | 返回 `-25206`；位置和值不变 | 四项稳定 | AX 与像素不变 |
| L1-5d document item `AXScrollToVisible` | 返回 `-25205`（`attributeUnsupported`）；AXPosition 和滚动位置不变 | 四项稳定 | AX 与像素不变 |
| L1-5e scroll area `AXScrollToVisible` | 返回 `-25205`；位置不变。另有四方向 `AXScroll*ByPage`，本轮未调用 | 四项稳定 | AX 与像素不变 |
| L1-6 后台 `snapshot` 和窗口截图 | 读取与此前变更后的状态一致 | 四项稳定 | 34 个 AX 节点，两种截图均可读，重复采集哈希稳定 |
| L2-1 PID 单击 NSButton | action 计数 **1→2** | 四项稳定 | snapshot 与两种截图的计数区域更新 |
| L2-2 first-mouse=true 单击 | 2 个 down/up，clickCount 1 | 四项稳定 | 无 AX 投影变化，两种截图的自绘区域更新 |
| L2-2 first-mouse=true 双击 | 4 个 down/up，clickCount 1、2 | 四项稳定 | 无 AX 投影变化，两种截图的自绘区域更新 |
| L2-2 first-mouse=true 右键 | 2 个 rightDown/rightUp，clickCount 1 | 四项稳定 | 无 AX 投影变化，两种截图的自绘区域更新 |
| L2-2 first-mouse=false 单击 | **0** 个 down/up | 四项稳定 | AX 与像素不变 |
| L2-2 first-mouse=false 双击 | 首次实测序列 **4** 个 down/up，clickCount 1、2，紧随失败的单击 | 四项稳定 | 无 AX 投影变化，两种截图的自绘区域更新 |
| L2-2 first-mouse=false 右键 | 2 个 rightDown/rightUp，clickCount 1 | 四项稳定 | 无 AX 投影变化，两种截图的自绘区域更新 |
| L2-3 AppKit 下 120 px | 8 个事件，合计 `(0,−120)`；文档原点 **(110,343)→(110,111)** | 四项稳定 | AX 与两种截图更新 |
| L2-3 AppKit 上 5 px | 7 个事件，合计 `(0,+5)`；文档原点 **(110,111)→(110,118)** | 四项稳定 | AX 与两种截图更新 |
| L2-3 AppKit 右 73 px | 8 个事件，合计 `(−73,0)`；文档原点 **(110,118)→(242,118)** | 四项稳定 | AX 与两种截图更新 |
| L2-3 AppKit 左 240 px | 8 个事件，合计 `(+240,0)`；文档原点 **(242,118)→(0,118)**，抵达左边界 | 四项稳定 | AX 与两种截图更新 |
| L2-3 自绘下 120 px | 8 个事件，消费偏移 **(0,0)→(0,−120)** | 四项稳定 | AX 投影稳定，两种截图的自绘区域更新 |
| L2-3 自绘上 5 px | 7 个事件，消费偏移 **(0,−120)→(0,−115)** | 四项稳定 | AX 投影稳定，两种截图的自绘区域更新 |
| L2-3 自绘右 73 px | 8 个事件，消费偏移 **(0,−115)→(−73,−115)** | 四项稳定 | AX 投影稳定，两种截图的自绘区域更新 |
| L2-3 自绘左 240 px | 8 个事件，消费偏移 **(−73,−115)→(167,−115)** | 四项稳定 | AX 投影稳定，两种截图的自绘区域更新 |

滚轮的 AppKit 序列为 `began(1) → changed(4) × 5 或 6 → ended(8)`，无 momentum，均为精确像素事件。原生滚动容器的接收点为窗口局部 `(545,261)`，自绘容器为 `(545,472.5)`。输入像素量准确，AppKit 的实际内容位移受原生滚动行为和边界影响。自绘视图用事件量直接累计，因此位移保留每个像素。first-mouse=false 的测试是连续操作，双击经过此前单击，现有数据无法独立归因于双击本身。

## 真实 GPUI 对照

MITM Desktop 的窗口 91704 从头到尾保持在另一 Space。已打开的 Stub 规则弹窗左侧列表从底部开始，滚轮点为窗口局部 `(360,480)`。下表的操作只向该进程投递滚轮。详情和列表通过独立像素区域观察，网络请求背景不参与判定。

| 实验 | 实际结果 | 不变量 | AX 与像素 |
| --- | --- | --- | --- |
| G4 后台读取及滚动能力检查 | 遍历到 222 个 AX 元素，生产 snapshot 有 167 个投影节点，侧栏区域有 49 个投影节点。未找到 `AXScrollArea`、`AXScrollBar` 或显式 `AXScrollToVisible` | 原全屏可见、MITM 离屏，焦点、光标及次序稳定 | AX 及两种截图成功，侧栏和详情的哈希稳定 |
| G4 从底部预备，上 240 px | 返回 `pid_event`，未观察到列表位移 | 四项稳定 | AX 节点/位置及两种图像均保持 |
| G4 下 240 px | 返回 `pid_event`，未观察到列表位移 | 四项稳定 | AX 节点/位置及两种图像均保持 |
| G4 上 240 px | 返回 `pid_event`，未观察到列表位移 | 四项稳定 | AX 节点/位置及两种图像均保持 |
| G4 向下 240 px 恢复底部 | 侧栏、详情与起始像素完全一致 | 切屏、前台及次序稳定。第一轮本行采样到物理光标移动，见下文 | 侧栏 49 个节点的文本指纹与几何位置一致，图像哈希一致 |
| G4 对规则行 `AXPress` | 跳过。规则卡片包含启用开关，缺少独立、已验证安全的只读选中目标 | 未向该应用发送点击或键盘事件 | 详情与初始状态的像素一致 |

真实 GPUI 的截图和 AX 树可以跨 Space 读取。四次滚轮调用都完成了投递，侧栏的 49 个节点指纹和位置、侧栏像素及详情像素均未改变。该应用没有 fixture 内部事件回执，现有证据无法进一步区分滚轮未送达、框架抛弃、或内容未消费。AppKit 自绘消费者收到并消化事件，只证明探针的路由在该消费者上有效。第一轮最终恢复观察中物理光标从原位偏移约 694 px，首次变化发生在该步骤开始后约 347 ms，早于本步滚轮投递。其余三个滚轮步骤均未观察到光标移动。复测再次取得 222 个 AX 元素和相同的侧栏像素，期间检测到物理指针变动，安全门禁跳过了真实应用的滚轮操作。

## 激活、隐藏和最小化

以下为第一轮完整矩阵的生产 CLI 实测，耗时从命令启动起算。归还是从调用 `restore-focus` 至原 Space 与目标窗口离屏状态均得到验证的总耗时。

| 验证 | 默认 `show` 或恢复状态 | 显式 `--no-restore-focus` | 归还与界面证据 |
| --- | --- | --- | --- |
| 周期 1 普通离屏 | 初始 `[other-space]` | 2.221 s，得到 `previousPid`，目标可见且 active | 2.018 s；同 Space action 计数 2→3，输入真实改变 field editor，AX/SCK/CLI 截图可读 |
| 周期 1 最小化 | 0.203 s 返回 `[ax] visible`。下一次 listing 读到 **319×284@1457,863** 的动画几何，随后真实窗口才稳定 | 2.186 s，成功进入目标桌面 | 2.081 s；真实窗口恢复 **725×533**，归还后 `[other-space]` |
| 周期 1 隐藏 | 0.494 s 返回 `window_other_space`，listing 已由 `[hidden]` 转为 `[other-space]` | 2.200 s，成功进入目标桌面 | 2.085 s；归还后 `[other-space]` |
| 周期 2 普通离屏 | 直接显式 show | 2.299 s，目标可见且 active | 2.056 s；同 Space action 计数 3→4，输入真实改变 field editor，AX/SCK/CLI 截图可读 |
| 周期 2 最小化 | 直接从 `[minimized]` 执行显式 show | **0.234 s 返回 `[ax] visible`，实际未换 Space，目标始终未 active**。曾短暂可见，随后回到 `[other-space]` | 原全屏已经保持，复核约 0.016 s。由于目标未就绪，未发出后续输入 |
| 周期 2 隐藏 | 直接从 `[hidden]` 执行显式 show | 2.462 s，成功进入目标桌面 | 2.072 s；归还后 `[other-space]` |

5/6 次显式 show 到达了目标普通桌面，返回可用的 `previousPid`。五次完成的切换均观测到预期的前台变化与目标越过覆盖窗，且归还了原测试全屏；一次未到达就绪状态的最小化恢复原地归还。周期 1 普通轮也记录到物理光标移动，其他五个生命周期观测窗口的物理坐标稳定。另一次早期冷启动的 show 返回 `activation_failed`，无输入，目标仍离屏。复测 4/6 次到达就绪状态，重现了最小化动画的假 `visible`。另一个普通轮返回 `[activated] visible` 后监测到前台转到 Edge 的全屏 Space，缺少 `previousPid` 且目标未通过稳定就绪检查，后续输入被跳过。完整流程应按稳定可见、几何就绪、目标确实 active 和正确 Space 验收。

## 键盘隔离

目标普通窗口已有 field editor。键盘实验期间，只有独立的测试 guard 持有全屏前台与 key window。该 guard 在 AppKit 应用事件入口捕获并吞掉按键。另有同 Space 的 Unicode 写入作为阳性对照，第一轮的两个普通轮均成功写入。复测四个键盘动作各自的 guard 前后事件计数均为 0，并重现了四项目标窗口行为。两轮的收发对象都是独立测试进程。

| 验证 | 目标窗口与控件 | 不变量 | AX 与像素 |
| --- | --- | --- | --- |
| L2-4 `return` | 收到 key down/up 36，文本编辑提交计数 +1，整个已有文本被选中 | 四项稳定 | AX 文本值稳定，两种截图的输入区域变化 |
| L2-4 `down` | 收到 key down/up 125，编辑选择折叠到文本末尾，文本保持 | 四项稳定 | AX 文本值稳定，两种截图的输入区域变化 |
| L2-4 `cmd+a` | 目标窗口记录 Command+A 的 key down，未观察到全选，也未在窗口事件记录中见到 key up | 四项稳定 | 选择、AX 与像素保持 |
| L2-4 Unicode `测Ω🙂` | 目标记录三对 down/up，field editor 与字段值都追加完整的三个字符 | 四项稳定 | AX 文本更新，两种截图整窗哈希改变。输入区中心裁块相同，截图证据无法确认新增字形本身 |

## 阶段 2 建议与回退边界

| 路径 | 可以减少切屏的前提 | 回退条件 |
| --- | --- | --- |
| `snapshot` 和窗口截图 | 使用明确窗口 ID，保留 SCK 单窗捕获和 `screencapture -l` 回退。AppKit 和真实 GPUI 均可用 | 投影为空时尝试图片。内容更新需从正确 ROI 或状态回读确认 |
| L1 写文本、选表格行、设置 AX 滚动条 | 目标属于精确匹配的窗口，属性可写且可回读。操作后核对字段值、选中行或滚动进度，必要时读内容/截图 | 缺少属性、只读或无可验证效果时停在当前 Space，再按交互目的选择显式激活 |
| L1 `AXPress` | 有可核对的选中、计数或预期界面变化。即使回执为 `cannotComplete` 也先回读 | 结果不明确时避免自动重按、自动 PID 点击或自动激活重发。无状态或有副作用的操作维持现有受控路径 |
| L2 精确滚轮 | 已知支持的原生 `NSScrollView` 或经过实测的消费者，坐标解析到正确容器，沿用完整分相像素手势，并核验内容实际改变 | 位于边界、无位移、截屏可能过期或提供者未验证时，不把投递算作成功。MITM Desktop 本轮无可验证位移，保留显式切换 |
| L2 指针 | 只考虑已验证的 AppKit 按钮及明确接受 first mouse 的视图，定位窗口和控件后核对结果。右键和双击必须来自实际意图 | 拒绝 first mouse、无可验证结果、覆盖关系异常或未知自绘控件时保留现有显式路径。现有数据不足以推广任意坐标背景点击 |
| 按键、快捷键、Unicode | 跨 Space 的直接 AX 文本写入已经验证。PID 键盘只在可控、已有 field editor 的双 fixture 场景中观察 | 保留跨 Space 原始键盘与组合键门禁。Command+A 到达窗口仍无全选结果。用户前台或未知编辑焦点需要显式切换和独立就绪检查 |
| 隐藏、最小化、显式激活 | 恢复后重新解析窗口，等窗口 ID、常态几何与可见性稳定。业务操作可在切换一次后批量完成 | 瞬时 Dock 动画窗口跳过输入，稳定判定未通过则保留 `[other-space]` 或明确失败。校验目标 active 并保存原窗口/PID，以便结束时验证恢复 |

本实测只覆盖一个 macOS 构建、一个主显示器、指定的 fixture 和一个 GPUI 应用。用来佐证 Space 的 WindowServer 查询留在探针。15 ms 目标节拍的采样可能漏掉间隔内的瞬态，截图与 AX 的一致性也受各应用的提交时序影响。


## 复现与工作树验收

```sh
computer-use/macos/Tests/Integration/run_all.sh --cross-space --cross-space-isolated \
  --cross-space-diagnostics --configuration release --cross-space-cycles 2 --cross-space-mitm 91704 \
  --cross-space-mitm-scroll 360 480 --cross-space-mitm-edge bottom \
  --output /tmp/tuka-cross-space-evidence
```

该坐标和边界来自本次 1728×929 的规则弹窗截图。复现时按 README 重新确认目标窗口 ID、布局与起始边界。两轮 JSON、日志和二进制指纹保存在 `/tmp/tuka-cross-space-measured` 与 `/tmp/tuka-cross-space-verified`。两轮均结束于原启动前台，余下的 fixture 进程、窗口、截图、缓存和 scratch 目录均已清理。两轮 release 构建和探针正常退出，现有 `CrossSpaceTests` 6 项通过。

阶段 1 变更仅在 `Tests/Integration/`。四份已有生产源码修改与已有的 `Tests/MacCtlTests/CrossSpaceTests.swift` 始终保持进入阶段 1 前的内容，整体 diff SHA-256 为 `e3fc407c3424b304263386bab0972ffeb7defe6df8b303df3889adff9913d440`。

## 阶段 2 生产路径验收

2026-12-07，在同一台 macOS 15.7.7 机器运行新构建的 release `mac-ctl`。探针通过实际 CLI 命令执行 20 项观测和 **21 项生产断言，全部通过**。共采集 4,660 个高频样本，采样间隔中位数 14.98 ms、P95 18.94 ms、最大 186.22 ms。48 次 AX/截屏观测中，生产截图和独立的 `screencapture -l` 均成功。后台断言期间未检测到 Space、前台或窗口相对顺序变化，指令发送至 CLI 返回后的首个采样之间物理指针保持。指针监控仍保留截屏前后的完整轨迹。一次此前复测在 fill 已返回 116 ms 后记录到亚像素移动，最终验收按指令窗口核对指针，避免把独立采图阶段的外部移动误归因于输入。

| 生产命令 | 真实验证 |
| --- | --- |
| `fill @eN` | `ok [ax]`。AppKit 字段和 AX 值更新为 `Phase 2 AX Ω`，两种截图的输入框区域均改变 |
| `click @eN` 表格行 | `ok [ax]`，选中行 **−1→3**，两种截图的表格区域均改变 |
| `click @eN --mode background` 复选框 | `ok [ax]`，值 **0→1**，fixture action 回调 **恰好 1 次**，两种截图的复选框区域均改变 |
| 无状态按钮、坐标、右键、双击 | 均返回 `window_other_space`，按钮和复选框 action 计数均保持 |
| 原生 `scroll --direction down --amount 120` | `ok [pid_event]`，AXScrollBar 朝目标方向改变，收到 8 个事件，文档原点 **(110,680)→(110,455)**，两种截图的滚动区域都改变 |
| 原生 `scroll --direction right --amount 120` | `ok [pid_event]`，收到 8 个事件，文档原点 **(110,455)→(336,455)**，两种截图的滚动区域都改变 |
| 自绘容器、MITM Desktop 的 `scroll` | 均返回 `window_other_space`。自绘 fixture 收到 **0** 个滚轮事件；MITM 的 223 个 AX 元素中没有滚动区/滚动条，侧栏两种图像的像素保持 |
| `key`、`type` | 均返回 `window_other_space`。目标窗口和隔离全屏 guard 均收到 **0** 个键盘事件，字段保持 |

滚动在精确的方向边界返回 `at boundary`，数值边界和方向判定由 Swift 单测覆盖。阶段 1 发现 AppKit 的实际位移与请求像素量不同，因此生产实现只发送一组分相手势并回读，避免用未经验证的像素比例二次改写滚动条。

| 生命周期 | 周期 1 显式 show / 归还 | 周期 2 显式 show / 归还 |
| --- | ---: | ---: |
| 普通 `[other-space]` | 2.396 / 2.178 s | 2.336 / 2.303 s |
| `[minimized]` | 3.391 / 2.330 s | 3.411 / 2.323 s |
| `[hidden]` | 2.981 / 2.311 s | 2.987 / 2.301 s |

六次显式恢复均返回正确的 `previousPid`，在返回前至少约 120 ms 已观察到目标以正常 **725×533** 几何保持可见且 active，六次 `restore-focus` 均归还隔离全屏。默认 `show` 对最小化和隐藏恢复分别耗时 1.230 s 和 0.818 s，均在保持前台的情况下返回 `window_other_space`。早期阶段 2 试跑的一次普通窗口激活超时，采样未见前台或 Space 改变；最终实现仅在原前台仍 active 且目标仍处于另一 Space 时允许一次有界重试。

最终复测启动时的 Microsoft Edge 全屏（PID 65436，窗口 89238，Space 2964）已恢复，探针报告无残留 fixture。验证日志位于 [阶段 2 输出目录](/private/tmp/tuka-cross-space-phase2)、[真机明细](/private/tmp/tuka-cross-space-phase2/cross-space.json)、[Swift 测试](/private/tmp/tuka-cross-space-phase2/swift-test.log)、[Go 测试](/private/tmp/tuka-cross-space-phase2/go-test.log)及[三项源码契约](/private/tmp/tuka-cross-space-phase2/contracts.json)。Swift 33 项通过，Go 的两个请求包通过，release 构建通过。

### 同 Space 旧矩阵

`RedMatrix` 仍未全绿。阶段 2 首轮同 Space 运行通过 121/146，主要失败在 PID 点击后恢复覆盖窗顺序，以及拒绝 first mouse 的控件；另发现按 app 选择器恢复托盘时，稳定检测错误地锁住旧窗口 ID。已按选择器范围修正，修正后的运行观测到托盘重新打开并通过 `controller restore entry`。

两个后续同 Space 运行原始通过率分别为 101/146 和 92/146。两轮中途均观测到前台及物理指针变化，随后有窗口被归类为 `[other-space]`，这些区间受到了桌面活动干扰，无法作为纯同 Space 回归判定。覆盖窗次序断言在切离普通桌面之前已有失败，原因尚未确认。已安装控制器的对照也复现了拒绝 first mouse 的两项失败；对照运行后来因复用了已有托盘 helper 的临时路径而中止，基线只用于比较已完成的断言。原 `RedMatrix.swift` 及其断言保留。

均已恢复各轮原前台并清理测试 fixture。旧矩阵证据见 [首轮](/private/tmp/tuka-cross-space-phase2/before-tray-fix/same-space/RedMatrix.log)、[托盘修复后](/private/tmp/tuka-cross-space-phase2/same-space/release.log)、[已安装控制器对照](/private/tmp/tuka-cross-space-phase2/same-space/installed-baseline.log)及[隔离布局复测](/private/tmp/tuka-cross-space-phase2/same-space-isolated-layout/RedMatrix.log)。
