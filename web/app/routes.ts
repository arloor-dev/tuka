import { type RouteConfig, index, route } from "@react-router/dev/routes";

export default [
  index("routes/index.tsx"), // 股票面板页面设为首页
  route("login", "routes/login.tsx"),
  route("logout", "routes/logout.tsx"),
  route("realtime", "routes/realtime.tsx"),
  route("agent/:sessionId?", "routes/agent.tsx"),
  route("stock-manager", "routes/stock-manager.tsx"), // 股票列表管理页面
  route("settings", "routes/settings.tsx"),
  route("skills", "routes/skills.tsx"), // 自定义技能管理页面
  route("data", "routes/data.tsx"), // 数据加载页面
  route("api/stock-search", "routes/api/stock-search.ts"),
  route("api/agent/tuka/*", "routes/api/agent/tuka-proxy.ts"),
  route("api/agent/sessions", "routes/api/agent/sessions.ts"),
  route("api/agent/sessions/:sessionId", "routes/api/agent/session.ts"),
  route(
    "api/agent/sessions/:sessionId/cancel",
    "routes/api/agent/cancel-session.ts",
  ),
  route(
    "api/agent/sessions/:sessionId/share",
    "routes/api/agent/share-session.ts",
  ),
  route(
    "api/agent/sessions/:sessionId/run_events",
    "routes/api/agent/run-events.ts",
  ),
  route("api/agent/run_sse", "routes/api/agent/run-sse.ts"),
  route("api/agent/settings", "routes/api/agent/settings.ts"),
  route("api/agent/media", "routes/api/agent/media.ts"),
  route("api/agent/image_proxy", "routes/api/agent/image-proxy.ts"),
  route(
    "api/agent/shares/:token/image_proxy",
    "routes/api/agent/shared-image-proxy.ts",
  ),
  route("api/agent/skills", "routes/api/agent/skills.ts"),
  route("api/agent/skills/:name", "routes/api/agent/skill.ts"),
  route("api/agent/schedules", "routes/api/agent/schedules.ts"),
  route("api/agent/schedules/:id", "routes/api/agent/schedule.ts"),
  route("api/agent/schedules/:id/run", "routes/api/agent/schedule-run.ts"),
  route("api/agent/memories", "routes/api/agent/memories.ts"),
  route("api/agent/memories/files/*", "routes/api/agent/memory-file.ts"),
  route("api/agent/sessions/:sessionId/rollback", "routes/api/agent/rollback-session.ts"),
  route("share/:token", "routes/share.tsx"),
  route("bind-feishu", "routes/bind-feishu.tsx"),
  route("api/agent/feishu/bind", "routes/api/agent/feishu-bind.ts"),
] satisfies RouteConfig;
