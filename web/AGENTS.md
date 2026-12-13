# AGENTS.md

## 项目概览

本目录 `web/` 是 Tuka Monorepo 的 **Web 端服务能力**（原 `stock-vite`）。

- `Web`：React Router 7 应用，既包含页面，也承担服务端接口和数据访问逻辑
- `AI Agent BFF`：`/api/agent/tuka/*`（多端 `tukad` 代理）及兼容 `/api/agent/*` 服务端接口

登录鉴权、股票列表管理、人气股票、实时行情等能力，均以 Web 端页面 + 服务端逻辑实现。

## 目录结构（重点）

- `app/`: Web 应用源码（页面、服务端逻辑、API 路由）
- `app/routes.ts`: Web 路由注册入口
- `app/routes/api/agent/`: AI Agent BFF（`tuka-proxy.ts` 代理 `tukad`，其余为旧 `tuke` 兼容接口）
- `public/`: Web 静态资源
- `package.json`: Web 项目脚本
- `tsconfig.json`: Web TypeScript 配置

## Web 服务端接口

路由注册在 [app/routes.ts](app/routes.ts)。`/api/stock-search` 提供股票搜索。排查 AI 功能时，先区分当前目标和旧版兼容接口。

### 当前 Tuka 工作台

- `/agent/:sessionId?` 与 `/settings` 使用 [tukaFetch](app/lib/tuka-client.ts) 访问当前目标。直连使用目标 `/api/chat/*`，同源模式通过 [`/api/agent/tuka/*`](app/routes/api/agent/tuka-proxy.ts) 转发；`healthz` 对应目标根路径 `/healthz`。
- [设置页](app/routes/settings.tsx)包含 Tuka 目标、默认模型、飞书绑定状态与解绑、长期记忆、定时任务。默认模型通过 `GET /api/chat/models` 读取，`PUT /api/chat/settings` 写入。记忆和定时任务使用目标的 `/api/chat/memories*`、`/api/chat/schedules*`。未绑定飞书时 `tukad` 仍可执行定时任务。
- [聊天页](app/routes/agent.tsx)仅在目标声明 `features.share` 时显示分享，否则显示 Markdown 导出。当前仓库的 [tukad 能力列表](../daemon/internal/api/remote.go) 未声明 `share`。
- `/skills` 重定向到 `/settings`。`app/components/SkillsManager.tsx` 仍在仓库，但设置页未挂载该组件，没有上传或管理自定义技能的入口。

### 旧 `tuke` 兼容路由

- `/api/agent/sessions` 及其子路由、`/api/agent/run_sse`、`/api/agent/media` 等为旧协议；`/api/agent/settings` 的 GET/PATCH 读写 `users.default_model`，不是当前目标的模型设置接口。
- `/api/agent/sessions/:sessionId/share` 代理旧上游的分享创建和撤销；`/share/:token` 是无需登录的只读落地页，与聊天页共用 `app/components/agent/agent-view.tsx`。`/bind-feishu` 处理旧飞书绑定链接。
- `/api/agent/memories`、`/api/agent/memories/files/*`、`/api/agent/schedules` 及其子路由、`/api/agent/skills` 和 `/api/agent/skills/:name` 仍代理旧上游。技能写接口与文件夹上传协议的保留不代表界面已接入。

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
- AI Agent 功能问题：优先检查 `app/lib/tuka-client.ts` 与 `app/routes/api/agent/tuka-proxy.ts`；旧协议再检查 `app/lib/tuke-agent.server.ts`

## 快速排障提示

- 接口 `404`：先检查 `app/routes.ts` 是否已注册对应路由，以及 Web 是否已部署最新版本
- 实时数据异常：检查 `app/routes/realtime.tsx` 与 `app/lib/loader.server.ts`
- 股票列表或排行异常：检查 `app/lib/user-stocks.server.ts`、`app/lib/stock-rank.server.ts`
