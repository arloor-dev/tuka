import { type RouteConfig, index, route } from "@react-router/dev/routes";

export default [
  index("routes/index.tsx"), // 股票面板页面设为首页
  route("login", "routes/login.tsx"),
  route("logout", "routes/logout.tsx"),
  route("realtime", "routes/realtime.tsx"),
  route("agent/:sessionId?", "routes/agent.tsx"),
  route("stock-manager", "routes/stock-manager.tsx"), // 股票列表管理页面
  route("settings", "routes/settings.tsx"),
  route("data", "routes/data.tsx"), // 数据加载页面
  route("api/stock-search", "routes/api/stock-search.ts"),
  route("api/agent/tuka/*", "routes/api/agent/tuka-proxy.ts"),
] satisfies RouteConfig;
