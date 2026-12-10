# AGENTS.md

## 项目概览

本目录 `web/` 是 Tuka Monorepo 的 **Web 端服务能力**（原 `stock-vite`）。

- `Web`：React Router 7 应用，既包含页面，也承担服务端接口和数据访问逻辑
- `AI Agent BFF`：`/api/agent/tuka/*`（多端 `tukad` 代理）及兼容 `/api/agent/*` 服务端接口

登录鉴权、股票列表管理、人气股票、实时行情等能力，均以 Web 端页面 + 服务端逻辑实现。

## 目录结构（重点）

- `app/`: Web 应用源码（页面、服务端逻辑、API 路由）
- `app/routes.ts`: Web 路由注册入口
- `app/routes/api/agent/`: AI Agent BFF（代理 tuke）
- `public/`: Web 静态资源
- `package.json`: Web 项目脚本
- `tsconfig.json`: Web TypeScript 配置

## Web 服务端接口

Web 路由注册在 `app/routes.ts`，当前服务端接口包括：

- `/api/stock-search`：股票搜索
- `/api/agent/sessions`、`/api/agent/sessions/:sessionId`、`/api/agent/sessions/:sessionId/run_events`、`/api/agent/sessions/:sessionId/cancel`、`/api/agent/run_sse`：AI Agent BFF
- `/api/agent/sessions/:sessionId/share`：会话公开分享链接（需登录，代理 tuke `/api/chat/sessions/{id}/share`）。POST 创建，按会话幂等返回稳定 token/url；DELETE 取消分享（幂等 204），链接立即 404，重新分享恢复同一条链接。会话详情顶层 `share` 返回当前有效链接或 `null`；聊天页用它持续展示「已公开」，分享条内提供「取消分享」按钮
- `/share/:token`：分享会话公开落地页（无需登录；服务端凭内部凭据读 tuke `/api/chat/shares/{token}`，只读渲染会话内容 + 一个「回到首页」按钮）。聊天页顶栏的「分享」按钮生成链接并复制；剪贴板不可用时在顶栏下方显示可手动复制的链接条。会话渲染层（类型、投影、`EventMessage` 等）已抽到 `app/components/agent/agent-view.tsx`，由 `agent.tsx` 与 `share.tsx` 共用
- `/api/agent/settings`：读取/更新当前用户默认模型（GET/PATCH，写入 `users.default_model`）
- `/settings`：设置页（默认模型 + 飞书绑定 + 长期记忆 + 定时任务 + 自定义技能）；`/skills` 重定向到 `/settings`
 - `/api/agent/memories`、`/api/agent/memories/files/*`：长期记忆 BFF（代理 tuke `/api/chat/memories*`，Web 与移动端均可增删改查）。文件路由只放行单段 `notes/<name>.md` 并重新编码。管理入口在 `/settings`（`MemoriesManager`，格式与限制在 `app/lib/memory-notes.ts`）；查看用 `agent-view` 的 `MarkdownBlock`，所以 `settings.tsx` 也引入 `routes/agent.css`
 - `/api/agent/skills`、`/api/agent/skills/:name`：自定义技能 BFF（代理 tuke `/api/chat/skills*`；创建/更新为 multipart 透传，删除/查询直转发）。管理入口在 `/settings`（`app/routes/settings.tsx` + `app/components/SkillsManager.tsx`，含文件夹上传与 ADK 格式提示 modal；文件夹上传会自动忽略 `.DS_Store`、`__pycache__` 等系统/缓存文件）；技能的新建/修改/删除仅 Web 端提供，移动端只读
 - `/api/agent/schedules`、`/api/agent/schedules/:id`、`/api/agent/schedules/:id/run`：定时任务 BFF（代理 tuke `/api/chat/schedules*`，Web 与移动端均可 CRUD 和立即执行）。管理入口在 `/settings`（`SchedulesManager`）；到点后由 tuke 运行，也可手动执行，结果发送到已绑定飞书私聊

### 工程边界

- 根目录 TypeScript 构建以 Web 工程为边界。
- Web 相关逻辑优先落在 `app/*`。

## Web 项目（根目录）说明

### 技术栈

- React Router 7（含服务端能力）
- React 19
- Node.js 26
- MySQL（`mysql2`）
- Tailwind CSS（Web UI）

### 常用命令（根目录）

- 开发：`npm run dev`
- 构建：`npm run build`
- 运行构建产物：`npm run start`
- 类型检查：`npm run typecheck`

## 当前协作建议（给 Agent / 开发者）

### 改功能时先判断改哪一层

- Web 页面或服务端逻辑改动：优先改 `app/*`
- 登录或身份状态问题：优先检查 `app/routes/login.tsx`、`app/lib/sessions.server.ts`
- AI Agent 功能问题：优先检查 `app/routes/api/agent/*` 与 `app/lib/tuke-agent.server.ts`

## 快速排障提示

- 接口 `404`：先检查 `app/routes.ts` 是否已注册对应路由，以及 Web 是否已部署最新版本
- 实时数据异常：检查 `app/routes/realtime.tsx` 与 `app/lib/loader.server.ts`
- 股票列表或排行异常：检查 `app/lib/user-stocks.server.ts`、`app/lib/stock-rank.server.ts`
