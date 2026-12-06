import {
  isRouteErrorResponse,
  Link,
  Links,
  Meta,
  Outlet,
  Scripts,
  ScrollRestoration,
} from "react-router";

import type { Route } from "./+types/root";
import { getSession } from "./lib/sessions.server";
import { ToasterProvider } from "./components/ui/toaster";
import "./app.css";

/** 全站共享的登录态，供 SiteHeader 决定是否展示设置/退出按钮。 */
export async function loader({ request }: Route.LoaderArgs) {
  const session = await getSession(request.headers.get("Cookie"));
  return { loggedIn: session.has("userId") };
}

export const links: Route.LinksFunction = () => [
  { rel: "icon", href: "/tuka.svg", type: "image/svg+xml" },
  { rel: "icon", href: "/favicon.ico", sizes: "any" },
  { rel: "apple-touch-icon", href: "/logo.png" },
];

export function Layout({ children }: { children: React.ReactNode }) {
  return (
    <html lang="zh-CN">
      <head>
        <meta charSet="utf-8" />
        <meta name="viewport" content="width=device-width, initial-scale=1" />
        <Meta />
        <Links />
      </head>
      <body className="min-h-screen bg-[#f7f8fb] text-[#172033]">
        {children}
        <ScrollRestoration />
        <Scripts />
      </body>
    </html>
  );
}

export default function App() {
  return (
    <ToasterProvider>
      <Outlet />
    </ToasterProvider>
  );
}

export function ErrorBoundary({ error }: Route.ErrorBoundaryProps) {
  let code = "出错了";
  let title = "页面加载遇到问题";
  let details = "发生了未预期的错误，请稍后重试。";
  let stack: string | undefined;

  if (isRouteErrorResponse(error)) {
    code = String(error.status);
    title = error.status === 404 ? "页面未找到" : "请求出错";
    details =
      error.status === 404
        ? "您访问的页面不存在或已被移除。"
        : error.statusText || details;
  } else if (import.meta.env.DEV && error && error instanceof Error) {
    details = error.message;
    stack = error.stack;
  }

  return (
    <main className="tuke-ambient-bg flex min-h-screen items-center justify-center px-4 py-12">
      <div className="w-full max-w-lg rounded-2xl border border-slate-200/80 bg-white p-8 text-center shadow-lg shadow-slate-900/5">
        <div className="mx-auto mb-4 flex h-12 w-12 items-center justify-center rounded-2xl bg-[#f3f1ff] text-sm font-bold text-[#5b49ce]">
          {code}
        </div>
        <h1 className="text-xl font-bold tracking-tight text-slate-900">
          {title}
        </h1>
        <p className="mt-2 text-sm leading-6 text-slate-500">{details}</p>
        <div className="mt-6 flex justify-center gap-3">
          <Link
            to="/"
            className="inline-flex h-10 items-center justify-center rounded-xl bg-[#5b49ce] px-5 text-sm font-medium text-white shadow-xs transition-colors hover:bg-[#4c3bb8]"
          >
            返回首页
          </Link>
        </div>
        {stack && (
          <pre className="mt-6 max-h-64 w-full overflow-auto rounded-xl border border-slate-200 bg-slate-50 p-4 text-left font-mono text-xs text-slate-700">
            <code>{stack}</code>
          </pre>
        )}
      </div>
    </main>
  );
}
