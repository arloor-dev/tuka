# Tuka 桌面端远程项目调研

调研基于 `071f718`。以下区分已验证行为与建议设计，功能尚未实现。

## 建议先交付什么

首版让用户在本地项目旁边固定一个远端项目。点击“添加远程项目”，选择已有 Tuka 连接或 SSH 主机，再选择远端已有项目，或输入远端绝对路径创建。侧栏显示 `项目名 · 主机别名`，输入框附近始终显示执行主机。两个项目可以同名。关闭远程项目只解除本机固定，删除远端项目使用独立操作。

这样可以保留本地工作台，切换项目时无需切换整台机器。模型请求、工具执行、工作目录、Git、会话、记忆和凭据都归远端 tukad。首版假定它已安装、常驻、完成模型配置。**如果首要诉求是在新机器上从零配好模型，或远程管理另一台 Tuka，先做实例管理更合适。** 未配置的服务器无法靠项目连接自动获得本机模型。

| 维度 | 方案一，切换整台 tukad 并管理 | 方案二，在本地固定远程项目 |
| --- | --- | --- |
| 用户看见 | 目标下的全部项目、会话和实例设置 | 选中的项目及其会话，本地项目保留 |
| 主要优势 | 一个工作台只对应一个目标，状态更容易隔离 | 对日常跨机器开发更方便，无需开放实例管理权限 |
| 桌面端主要成本 | 目标切换、权限驱动设置页、远端重启和登录反馈 | 多目标并存、任务和事件归属、SSH 连接管理 |
| 服务端主要成本 | 要完整管理需扩展授权、配置、重启及各模式的能力 | 可信自用场景能复用项目 API。强制项目隔离需要额外授权设计 |
| 建议起步 | 优先用独立工作台验证普通远程连接 | 用同一连接层，把选中项目加入侧栏，再加 SSH 转发 |

**连接方式和管理权限可独立选择。** URL、Relay、SSH 都能承载现有 HTTP/SSE。SSH 本身不改变 tukad 授予的权限。仅切换整台实例并复用普通远程权限，改动最小。若要求保留本地和多个远端同时运行，桌面端改动会明显增加。

## 现有代码能复用到哪里

- [桌面端外部连接](../desktop/src/sidecar.rs#L54)已支持 `TUKA_DAEMON_URL` 和 `TUKA_DAEMON_TOKEN`，启动时跳过本地 sidecar。[单实例锁](../desktop/src/instance.rs#L26)也会跳过。可用独立进程做早期验证，并为该进程设置独立的本机 `TUKA_DATA_DIR`。当前[偏好和更新器](../desktop/src/main.rs#L975)依赖 endpoint 的 data_dir，正式实现应固定在本机。
- [Android 目标管理](../android/app/src/main/java/com/arloor/tuka/core/agent/TukaTargetStore.kt)可参考目标 ID、配对链接、选中状态和健康探测。首版支持粘贴 `tuka://connect`、手填 URL 与 Token、SSH 主机。默认云端目标已移除，客户端均使用用户配置的连接目标；直连鉴权仅以目标实例 Token 或中继配对为准。
- [项目接口](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/projects.go)支持创建、列表、修改和删除，工作区和 Git 按 sessionId 优先、projectId 其次解析。[目录校验](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/workspace/store.go#L50)在服务端进行，支持 1 到 32 个已有绝对目录。桌面端当前的[本机目录选择器](../desktop/src/ui/app_shell.rs#L8759)不能浏览远端目录，首版可用路径输入，后续按需增加目录浏览接口。
- [会话创建](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/server.go#L1620)会保存项目及根目录快照。继续已有会话时切换项目返回 409。项目改路径后旧会话仍沿用快照。会话列表支持 `?projectId=`，全局事件和待回答问题仍需客户端按归属筛选。
- [连接中断](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/server.go#L1574)后，运行可在存活的 daemon 上继续。按原目标和会话用 `run_events?cursor=` 补流，结束后重新拉会话。首次发送未拿到 sessionId 就断开时先对账，不自动重发。daemon 重启后不能假定内存事件和执行仍存在。

## 普通远程连接与完整管理的差距

[远程监听](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/remote.go#L138)与 [headless 主监听](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/server.go#L665)均使用 remote_client。非 headless 的主监听具有 local_admin 权限。不要把桌面 sidecar 的内部管理凭据当作常规配对凭据。现有 capabilities 报告运行模式和功能，无法完整表达当前凭据的管理权限。

| 能力 | 当前远程行为 | 桌面端适配 |
| --- | --- | --- |
| 项目、会话、回答问题、取消、追加指令、Git | 有对应接口，部分功能依赖运行时 | 路由到所属目标，按能力显示 |
| 模型和思考强度 | 可用已配置的模型目录和 [model-choice](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/settings.go#L261)，会改实例默认值 | 项目聊天优先传 run_sse 的 model / chatModel，避免修改其他项目默认值。参考 [Android](../android/app/src/main/java/com/arloor/tuka/core/agent/AgentRepository.kt#L333) |
| 记忆、定时任务、飞书绑定 | 依赖目标功能及用户，范围可跨项目 | 放在明确标注目标的管理入口，项目模式不自动展示全部数据 |
| Provider 密钥、地址、模型探测、OAuth、微信管理、访问令牌和隧道、Artifact 恢复 | 多处要求本机管理员，部分功能在 headless 未初始化 | 需要独立管理授权和服务端实现，不能仅放开设置页。见 [settings](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/settings.go#L69)、[模型接口](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/model_catalog.go#L579)、[Artifact](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/work.go#L37) |
| 重启、应用更新、系统权限 | 现有重启依赖本机 SidecarManager，部分配置会返回 restartRequired | 区分重连与重启。远端重启需托管服务配合，本机更新、托盘、字体及系统权限始终属于本机 |

若做完整管理，建议新增独立可撤销的管理员配对和明确的读写权限声明。单独设计敏感配置写入、账号登录回调、变更后重启及失败恢复。远程访问配置变更可能切断当前连接，应有恢复途径。headless 禁用浏览器和电脑控制等能力，提升权限也不会自动启用。原有 Android 普通配对权限保持不变。

## 项目方案的实现顺序

1. **按连接隔离客户端。** 每个 targetId 持有独立 ApiClient 和连接状态。本机 watchdog 只管理本机。现在 [ApiClient 克隆共享可变地址](../desktop/src/api/client.rs#L42)，[全局事件重连](../desktop/src/ui/app_shell.rs#L2727)和[发送前检查](../desktop/src/ui/app_shell.rs#L5392)都会回填 sidecar 地址。直接改全局地址会串发。切换目标时旧请求只更新原目标，连接重建后按代次丢弃迟到响应。
2. **固定远端项目。** 保存 (targetId, projectId)，会话、队列、取消、待回答问题、草稿、图片缓存和窗口恢复按目标隔离。目标 ID 不随本地转发端口改变。每台已连接实例共享一条全局事件流，按会话归属分派。未知会话先核对项目。断线显示离线，禁止回落本机。隐藏或销毁窗口时释放 UI 订阅，保留必要的后台连接状态，重开后补拉。
3. **接入 SSH。** 优先调用系统 OpenSSH，沿用主机别名、密钥代理和主机密钥校验。参考 [ssh 本地转发](https://man.openbsd.org/ssh.1#L) 与 [ExitOnForwardFailure](https://man.openbsd.org/ssh_config.5#ExitOnForwardFailure)。只在本机回环地址监听，转发到远端回环上的专用 headless 服务或受限远程监听。SSH 登录与 tukad Bearer 分开，凭据放系统凭据存储。转发建立后调用带认证的 capabilities 验证目标。进程退出、休眠和端口冲突需重连，最后一个使用者离开时释放桌面端创建的隧道。自用常驻服务继续运行。
4. **处理文件和媒体。** [当前导入](../desktop/src/api/client.rs#L609)传本机路径，远端需要 multipart 上传文件内容。远程 Markdown 路径经 workspace/file 携带 sessionId 或 projectId 读取，避免在本机打开同名路径。远端媒体优先用带认证头的请求，避免长期 Token 进入 URL。检查 [媒体票据](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/internal/api/media_ticket.go#L46)的签发与验证是否使用同一凭据来源。处理非回环地址的代理、Relay 路径前缀和预览 URL 校验。
5. **按需补齐服务端隔离。** 自用场景的“仅项目级”指客户端只显示所选项目。当前连接凭据仍可访问同一身份的其他项目。若用于共享主机，需服务端把凭据绑定用户与项目，校验会话、文件、媒体、工具、事件与待回答问题，限制跨项目操作和全局写入。对文件系统的强隔离另需操作系统账号或容器边界。

以后若支持全自动 SSH 安装，需处理远端平台、二进制版本、配置初始化和升级。现有 [tukad 启动握手](https://github.com/arloor-dev/tuka/blob/320b9cebd0396edd168b52023e423a70f8f009f5/daemon/cmd/tukad/main.go#L120)中 token-stdin 会同时监听 stdin EOF，直接绑定 SSH 会话会在断线时关闭 daemon。要保留后台执行，需独立管理远端服务生命周期。

## 验证结果与上线前验收

本地运行了 13 个现有 Go API 测试，覆盖鉴权、模型设置、项目归属、事件过滤、断线续跑和取消等，均通过。另用临时 Go overlay、SQLite 会话目录和模拟 Agent 在进程内请求两种 HTTP handler。Git 用临时普通目录验证了接口可达性。

| 操作 | 桌面远程监听 | headless 主监听 |
| --- | --- | --- |
| 能力查询、创建和列出项目、读取工作区及 Git 状态 | 200 | 200 |
| 项目对话、按项目筛选会话、查看详情 | 200 | 200 |
| 已有会话指定其他项目 | 409 | 409 |
| 读取远程访问状态、管理端模型探测 | 403 | 403 |
| 申请媒体票据 | 200 | 401 |

测试未覆盖真实 SSH、跨机器 GPUI、Relay 和模型供应商。实际开发时优先验收以下场景。

- 本机与两台远端同时运行同名项目，切换时回答问题、上传附件、取消和查看 Git，确认所有操作落在原目标。
- 本机 sidecar 重启、SSH 断开重连、休眠再唤醒、关闭窗口后从托盘重开，确认不会串发、重复启动任务或丢失草稿。
- 对真实 Git 仓库验证 diff，对跨平台路径验证预览、下载和同名文件处理。确认换目标后图片缓存不串用。
- 旧版 daemon 缺少权限声明时保守隐藏管理操作。复测 Android 配对权限及 headless 媒体链路。
