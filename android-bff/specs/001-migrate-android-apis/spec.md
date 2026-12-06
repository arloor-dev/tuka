# Feature Specification: Migrate Android Mobile APIs

**Feature Branch**: `001-migrate-android-apis`  
**Created**: 2026-03-03  
**Status**: Draft  
**Input**: User description: "将 ../stock-vite/stock-android-native 中用到的api迁移到本仓库中。本仓库是一个rust项目，使用https://github.com/arloor/axum-bootstrap作为api项目的脚手架"

## User Scenarios & Testing *(mandatory)*

### User Story 1 - Mobile account session continuity (Priority: P1)

作为 Android Native 用户，我可以继续登录、恢复登录态、查看当前账号信息并退出登录，且
行为与迁移前一致。

**Why this priority**: 登录态是所有受保护能力的入口，若中断将导致功能整体不可用。  
**Independent Test**: 仅验证登录相关接口即可证明价值：登录成功后能取到本人信息，退出后
再次访问受保护接口被拒绝。  
**Unit Test Scope**: 认证请求校验、Token 解析与失效判断、未授权错误映射、登出幂等行为。  
**End-to-End Test Scope**: 全链路执行“登录 -> 获取个人信息 -> 退出 -> 再次获取个人信息”，
验证成功与失败分支。

**Acceptance Scenarios**:

1. **Given** 用户提供有效账号密码，**When** 发起登录，**Then** 返回可用登录令牌与用户信息。
2. **Given** 请求缺少或携带无效登录令牌，**When** 访问个人信息接口，**Then** 返回未授权错误。
3. **Given** 用户已登录，**When** 执行退出并再次访问个人信息，**Then** 接口拒绝访问。

---

### User Story 2 - Watchlist and ranking continuity (Priority: P1)

作为 Android Native 用户，我可以继续查看与维护自选股，并按日期查看人气排行，不因后端迁移
改变业务结果或主要交互。

**Why this priority**: 自选股与人气排行是核心日常使用功能，直接影响活跃留存。  
**Independent Test**: 仅验证自选股与排行接口即可证明功能可用：读取自选、保存自选、按日期查
排行。  
**Unit Test Scope**: 股票代码与持仓数量校验、空列表处理、日期格式校验、默认去重参数处理。  
**End-to-End Test Scope**: 全链路执行“读取自选 -> 保存修改后的自选 -> 再次读取确认 ->
查询指定日期排行”，验证数据一致性。

**Acceptance Scenarios**:

1. **Given** 用户已登录，**When** 读取并保存合法自选股列表，**Then** 返回持久化后的最新列表。
2. **Given** 用户提交非法股票代码或非法持仓数量，**When** 保存自选股，**Then** 返回明确的参数错误。
3. **Given** 用户提供合法日期，**When** 查询人气排行，**Then** 返回该日期的排行数据。

---

### User Story 3 - App update check and APK delivery continuity (Priority: P2)

作为 Android Native 用户，我可以继续在应用内检查新版本并获取可安装 APK，不需要切回旧服务。

**Why this priority**: 该能力保障应用持续更新与缺陷修复触达，但不阻塞日常交易观察场景。  
**Independent Test**: 仅验证版本检查与 APK 下载链路即可证明价值：能判定是否有更新并成功获取
安装包。  
**Unit Test Scope**: 版本号比较、发布版本筛选、APK 资源选择、异常场景错误消息映射。  
**End-to-End Test Scope**: 全链路执行“版本检查 -> 获取更新元信息 -> 下载 APK 资源”，验证
有更新/无更新及下载失败分支。

**Acceptance Scenarios**:

1. **Given** 客户端携带当前版本号，**When** 请求版本检查，**Then** 返回是否可更新及版本元信息。
2. **Given** 存在可用 APK 资源，**When** 请求下载链接对应的 APK，**Then** 返回可安装文件流。
3. **Given** 目标发布或 APK 不可用，**When** 请求检查或下载，**Then** 返回可理解的失败原因。

### Edge Cases

- 登录请求体不是合法 JSON，或缺少账号/密码。
- 登录令牌缺失、格式错误、签名不合法或已过期。
- 自选股列表为空、包含重复项、包含非法市场前缀或负数持仓。
- 排行查询日期格式非法，或未提供日期时需要使用默认日期。
- 更新检查上游数据源异常、无匹配发布版本、无 APK 附件、APK 下载中断。
- 迁移范围误包含 `/api/mobile/realtime` 导致不必要耦合（本次必须排除）。

## Requirements *(mandatory)*

### Functional Requirements

- **FR-001**: 系统 MUST 提供移动端登录能力，接受账号与密码并在成功时返回登录令牌和用户信息。
- **FR-002**: 系统 MUST 在登录请求缺少必要字段或 JSON 非法时返回明确的参数错误。
- **FR-003**: 系统 MUST 在账号或密码错误时返回未授权错误，且不返回可用登录令牌。
- **FR-004**: 系统 MUST 提供“获取当前用户信息”能力，并要求有效登录令牌。
- **FR-005**: 系统 MUST 在令牌缺失、失效或无效时拒绝受保护接口访问并返回未授权错误。
- **FR-006**: 系统 MUST 提供退出登录能力，且多次调用不会造成额外副作用（幂等）。
- **FR-007**: 系统 MUST 提供读取用户自选股列表能力，并返回可被 Android Native 直接消费的结构。
- **FR-008**: 系统 MUST 提供保存用户自选股列表能力，并返回最终保存结果。
- **FR-009**: 系统 MUST 对自选股输入进行校验（股票代码格式、持仓数量合法性）并拒绝非法数据。
- **FR-010**: 系统 MUST 提供按日期查询人气排行能力，并支持是否按代码去重的查询条件。
- **FR-011**: 系统 MUST 在排行日期不合法时返回明确参数错误，不返回伪造成功结果。
- **FR-012**: 系统 MUST 提供版本检查能力，返回当前版本、最新版本、是否可更新、发布信息和可选 APK 元数据。
- **FR-013**: 系统 MUST 提供 APK 下载能力，支持基于版本检查返回的信息获取安装包文件。
- **FR-014**: 系统 MUST 保持 Android Native 当前使用的移动端接口契约兼容，避免客户端因字段或语义变化失效。
- **FR-015**: 系统 MUST 明确本次迁移范围不包含 `/api/mobile/realtime`，且不得影响客户端已内置的实时行情逻辑。

### Testing Requirements *(mandatory)*

- **TR-001**: 每个用户故事 MUST 提供对应的单元测试，覆盖成功、参数错误、鉴权失败和上游失败分支。
- **TR-002**: 每个用户故事 MUST 提供至少一个端到端场景，验证真实接口边界下的关键业务流程。
- **TR-003**: 所有迁移接口 MUST 具备契约回归测试，确保请求/响应字段和语义与迁移前保持兼容。
- **TR-004**: 缺陷修复 MUST 同时补充回归单测；影响用户流程的缺陷 MUST 补充端到端回归用例。

### Key Entities *(include if feature involves data)*

- **MobileUser**: 已认证移动端用户标识信息，包含用户唯一标识、用户名、邮箱等。
- **MobileSessionToken**: 用于移动端受保护接口访问的登录令牌，承载会话有效期与用户身份。
- **StockEntry**: 用户自选股条目，包含股票代码与可选持仓数量。
- **StockRankItem**: 按日期与去重条件返回的人气排行项，包含股票标识、排名和相关统计信息。
- **AppReleaseInfo**: 版本检查结果，包含当前版本、最新版本、发布说明、是否可更新等。
- **ApkAsset**: 可下载安装包资源信息，包含文件名、下载地址、体积及元数据。

### Assumptions & Dependencies

- 迁移后的服务继续使用现有用户账号体系，账号口径与迁移前保持一致。
- 排行数据依赖的上游数据源继续可用，且数据口径不在本功能内调整。
- 发布版本元数据来源保持可访问，版本命名约定与当前客户端兼容。
- Android Native 仅迁移其已使用接口，本次不新增业务能力。

## Success Criteria *(mandatory)*

### Measurable Outcomes

- **SC-001**: Android Native 当前使用的 7 个目标移动接口在新服务全部可用，契约回归测试通过率达到 100%。
- **SC-002**: 认证、自选股、人气排行、版本检查四条关键用户路径的端到端测试通过率达到 100%。
- **SC-003**: Android Native 切换到新服务后，关键路径（登录、自选股读取与保存、排行查询）首次尝试成功率达到 95% 及以上。
- **SC-004**: 发布后 14 天内，因本次接口迁移导致的 P0/P1 线上故障数量为 0。
