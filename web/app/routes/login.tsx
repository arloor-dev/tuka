import { data, Link, redirect, useNavigation } from "react-router";
import type { MetaFunction } from "react-router";
import { useEffect, useState } from "react";
import {
  ArrowLeftIcon,
  ExclamationCircleIcon,
  ExclamationTriangleIcon,
  EyeIcon,
  EyeSlashIcon,
  InformationCircleIcon,
} from "@heroicons/react/24/outline";
import type { Route } from "./+types/login";

import {
  getSession,
  commitSession,
  validateCredentials,
} from "../lib/sessions.server";

export const meta: MetaFunction = () => [
  { title: "登录 | Tuka Stock" },
  { name: "description", content: "登录 Tuka Stock 查看实时行情与 AI 助手。" },
];

export async function loader({ request }: Route.LoaderArgs) {
  const session = await getSession(request.headers.get("Cookie"));

  if (session.has("userId")) {
    // Redirect to the home page if they are already signed in.
    return redirect("/");
  }

  return data(
    { error: session.get("error") },
    {
      headers: {
        "Set-Cookie": await commitSession(session),
      },
    },
  );
}

export async function action({ request }: Route.ActionArgs) {
  const session = await getSession(request.headers.get("Cookie"));
  const form = await request.formData();
  const username = form.get("username");
  const password = form.get("password");

  const userInfo = await validateCredentials(username, password);

  if (userInfo == null) {
    session.flash("error", "用户名或密码不正确，请检查后重试");

    // Redirect back to the login page with errors.
    return redirect("/login", {
      headers: {
        "Set-Cookie": await commitSession(session),
      },
    });
  }

  session.set("userId", userInfo.email);
  session.set("username", userInfo.username);
  session.set("email", userInfo.email);
  session.set("id", userInfo.id);

  // Get callback URL from query parameters or form data
  const url = new URL(request.url);
  const callbackUrl = url.searchParams.get("callback") || form.get("callback");

  // Validate callback URL to prevent open redirects
  let redirectUrl = "/"; // default fallback
  if (callbackUrl && typeof callbackUrl === "string") {
    try {
      const parsedUrl = new URL(callbackUrl, request.url);
      // Only allow same-origin redirects for security
      if (parsedUrl.origin === url.origin) {
        redirectUrl = callbackUrl;
        console.log("Redirecting to callback URL:", redirectUrl);
      } else {
        console.warn("Invalid callback URL origin, using default redirect.");
      }
    } catch {
      // Invalid URL, use default
      console.warn("Invalid callback URL, using default redirect.");
    }
  }

  // Login succeeded, redirect to callback URL or default
  return redirect(redirectUrl, {
    headers: {
      "Set-Cookie": await commitSession(session),
    },
  });
}

export default function Login({ loaderData }: Route.ComponentProps) {
  const { error } = loaderData;
  const navigation = useNavigation();
  const submitting = navigation.state === "submitting";
  const [showPassword, setShowPassword] = useState(false);
  const [storageAccessStatus, setStorageAccessStatus] = useState<
    "checking" | "granted" | "denied" | "requesting" | "not-needed"
  >("checking");

  useEffect(() => {
    async function requestStorageAccess() {
      // 检查是否在 iframe 中
      const isInIframe = window.self !== window.top;

      if (!isInIframe) {
        setStorageAccessStatus("not-needed");
        return;
      }

      // 检查浏览器是否支持 Storage Access API
      if (!document.hasStorageAccess || !document.requestStorageAccess) {
        console.warn("Storage Access API 不被支持");
        setStorageAccessStatus("not-needed");
        return;
      }

      try {
        // 检查是否已有存储访问权限
        const hasAccess = await document.hasStorageAccess();
        if (hasAccess) {
          setStorageAccessStatus("granted");
          return;
        }

        // 请求存储访问权限
        setStorageAccessStatus("requesting");
        await document.requestStorageAccess();
        setStorageAccessStatus("granted");
        console.log("存储访问权限已获取");
      } catch (err) {
        console.error("请求存储访问权限失败:", err);
        setStorageAccessStatus("denied");
      }
    }

    requestStorageAccess();
  }, []);

  return (
    <div className="tuke-ambient-bg flex min-h-screen flex-col items-center justify-center px-4 py-12">
      <div className="w-full max-w-[420px]">
        <div className="rounded-2xl border border-slate-200/80 bg-white p-7 shadow-xl shadow-slate-900/5 sm:p-8">
          <div className="flex flex-col items-center text-center">
            <Link
              to="/"
              className="group mb-4 inline-flex items-center gap-2.5"
              aria-label="返回首页"
            >
              <img
                src="/logo.png"
                alt="Tuka Stock"
                className="h-11 w-11 rounded-2xl ring-1 ring-slate-900/8 shadow-sm transition-transform group-hover:scale-[1.03]"
              />
            </Link>
            <div className="flex items-center gap-1.5">
              <span className="text-xl font-bold tracking-tight text-slate-900">
                Tuka
              </span>
              <span className="rounded-md bg-[#f3f1ff] px-1.5 py-0.5 text-[10px] font-bold uppercase tracking-[0.1em] text-[#5b49ce]">
                Stock
              </span>
            </div>
            <h1 className="mt-3 text-lg font-semibold text-slate-900">
              欢迎回来
            </h1>
            <p className="mt-1 text-sm text-slate-500">
              登录以查看实时自选行情与 AI 投资助手
            </p>
          </div>

          <div className="mt-6 space-y-3">
            {storageAccessStatus === "denied" && (
              <div
                className="rounded-xl border border-amber-200 bg-amber-50 p-3.5 text-sm text-amber-800"
                role="alert"
              >
                <div className="flex items-start gap-2.5">
                  <ExclamationTriangleIcon
                    className="mt-0.5 h-5 w-5 shrink-0 text-amber-600"
                    aria-hidden="true"
                  />
                  <div className="flex-1">
                    <p>
                      存储访问权限被拒绝，登录功能可能无法正常工作。请在浏览器设置中允许第三方
                      Cookie 或点击重试。
                    </p>
                    <button
                      type="button"
                      onClick={async () => {
                        try {
                          await document.requestStorageAccess();
                          setStorageAccessStatus("granted");
                        } catch {
                          setStorageAccessStatus("denied");
                        }
                      }}
                      className="mt-2 text-xs font-semibold text-amber-900 underline underline-offset-2 hover:no-underline"
                    >
                      重新请求存储访问权限
                    </button>
                  </div>
                </div>
              </div>
            )}

            {storageAccessStatus === "requesting" && (
              <div
                className="flex items-center gap-2.5 rounded-xl border border-[#ded8fb] bg-[#f5f3ff] p-3.5 text-sm text-[#4c3bb8]"
                role="status"
              >
                <InformationCircleIcon
                  className="h-5 w-5 shrink-0"
                  aria-hidden="true"
                />
                <span>正在请求存储访问权限…</span>
              </div>
            )}

            {error ? (
              <div
                className="flex items-start gap-2.5 rounded-xl border border-rose-200 bg-rose-50 p-3.5 text-sm text-rose-700"
                role="alert"
              >
                <ExclamationCircleIcon
                  className="mt-0.5 h-5 w-5 shrink-0 text-rose-500"
                  aria-hidden="true"
                />
                <span>{error}</span>
              </div>
            ) : null}
          </div>

          <form className="mt-6 space-y-4" method="POST">
            <div>
              <label
                htmlFor="username"
                className="mb-1.5 block text-sm font-medium text-slate-700"
              >
                用户名 / 邮箱
              </label>
              <input
                id="username"
                name="username"
                type="text"
                required
                autoFocus
                className="h-11 w-full rounded-xl border border-slate-200 bg-white px-3.5 text-sm text-slate-900 placeholder:text-slate-400 transition-all focus:border-[#5b49ce] focus:outline-none focus:ring-3 focus:ring-[#5b49ce]/15"
                placeholder="请输入用户名或邮箱"
                autoComplete="username"
              />
            </div>

            <div>
              <label
                htmlFor="password"
                className="mb-1.5 block text-sm font-medium text-slate-700"
              >
                密码
              </label>
              <div className="relative">
                <input
                  id="password"
                  name="password"
                  type={showPassword ? "text" : "password"}
                  required
                  className="h-11 w-full rounded-xl border border-slate-200 bg-white pl-3.5 pr-10 text-sm text-slate-900 placeholder:text-slate-400 transition-all focus:border-[#5b49ce] focus:outline-none focus:ring-3 focus:ring-[#5b49ce]/15"
                  placeholder="请输入密码"
                  autoComplete="current-password"
                />
                <button
                  type="button"
                  onClick={() => setShowPassword((prev) => !prev)}
                  className="absolute inset-y-0 right-1 my-auto grid h-9 w-9 place-items-center rounded-lg text-slate-400 transition-colors hover:bg-slate-100 hover:text-slate-600"
                  aria-label={showPassword ? "隐藏密码" : "显示密码"}
                >
                  {showPassword ? (
                    <EyeSlashIcon className="h-4 w-4" aria-hidden="true" />
                  ) : (
                    <EyeIcon className="h-4 w-4" aria-hidden="true" />
                  )}
                </button>
              </div>
            </div>

            <button
              type="submit"
              disabled={submitting}
              className="mt-2 inline-flex h-11 w-full items-center justify-center gap-2 rounded-xl bg-[#5b49ce] px-4 text-sm font-semibold text-white shadow-sm shadow-[#5b49ce]/20 transition-all hover:bg-[#4c3bb8] focus:outline-none focus:ring-3 focus:ring-[#5b49ce]/25 disabled:cursor-wait disabled:opacity-70"
            >
              {submitting && (
                <span
                  className="h-4 w-4 animate-spin rounded-full border-2 border-white/80 border-t-transparent"
                  aria-hidden="true"
                />
              )}
              {submitting ? "登录中…" : "登录"}
            </button>
          </form>
        </div>

        <div className="mt-5 text-center">
          <Link
            to="/"
            className="inline-flex items-center gap-1.5 text-sm font-medium text-slate-500 transition-colors hover:text-[#5b49ce]"
          >
            <ArrowLeftIcon className="h-4 w-4" aria-hidden="true" />
            返回人气股票首页
          </Link>
        </div>
      </div>
    </div>
  );
}
