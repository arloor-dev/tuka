import { Form, Link, redirect, useNavigation } from "react-router";
import type { MetaFunction } from "react-router";
import { ArrowRightStartOnRectangleIcon } from "@heroicons/react/24/outline";
import { getSession, destroySession } from "../lib/sessions.server";
import type { Route } from "./+types/logout";

export const meta: MetaFunction = () => [
  { title: "退出登录 | Tuka Stock" },
];

export async function action({ request }: Route.ActionArgs) {
  const session = await getSession(request.headers.get("Cookie"));
  return redirect("/", {
    headers: {
      "Set-Cookie": await destroySession(session),
    },
  });
}

export function LogoutLink() {
  return (
    <Link
      to="/logout"
      aria-label="退出登录"
      title="退出登录"
      className="inline-flex h-9 items-center justify-center gap-1.5 rounded-xl border border-slate-200/90 bg-white px-2.5 text-sm font-medium text-slate-600 shadow-2xs transition-all hover:border-slate-300 hover:bg-slate-50 hover:text-slate-900 md:px-3.5"
    >
      <ArrowRightStartOnRectangleIcon
        className="h-[18px] w-[18px] shrink-0"
        aria-hidden="true"
      />
      <span className="hidden md:inline">退出</span>
    </Link>
  );
}

export function LogoutButton() {
  return (
    <Form method="post" action="/logout">
      <button
        type="submit"
        aria-label="退出登录"
        className="inline-flex h-9 items-center justify-center gap-1.5 rounded-xl border border-slate-200/90 bg-white px-2.5 text-sm font-medium text-slate-600 shadow-2xs transition-all hover:border-slate-300 hover:bg-slate-50 hover:text-slate-900 md:px-3.5"
      >
        <ArrowRightStartOnRectangleIcon
          className="h-[18px] w-[18px] shrink-0"
          aria-hidden="true"
        />
        <span className="hidden md:inline">退出</span>
      </button>
    </Form>
  );
}

export default function LogoutRoute() {
  const navigation = useNavigation();
  const submitting = navigation.state === "submitting";

  return (
    <div className="tuke-ambient-bg flex min-h-screen items-center justify-center px-4 py-12">
      <div className="w-full max-w-sm rounded-2xl border border-slate-200/80 bg-white p-7 text-center shadow-lg shadow-slate-900/5 sm:p-8">
        <div className="mx-auto mb-4 grid h-12 w-12 place-items-center rounded-2xl bg-rose-50 text-rose-600 ring-1 ring-inset ring-rose-200/70">
          <ArrowRightStartOnRectangleIcon
            className="h-6 w-6"
            aria-hidden="true"
          />
        </div>
        <h1 className="text-xl font-bold tracking-tight text-slate-900">
          确认退出登录
        </h1>
        <p className="mt-2 text-sm leading-6 text-slate-500">
          退出后需要重新输入账号密码，才能查看自选实时数据、设置与 AI 助手记录。
        </p>
        <div className="mt-6 flex flex-col-reverse gap-2.5 sm:flex-row sm:justify-center">
          <Link
            to="/"
            className="inline-flex h-10 flex-1 items-center justify-center rounded-xl border border-slate-200 bg-white px-4 text-sm font-medium text-slate-700 transition-colors hover:bg-slate-50"
          >
            返回首页
          </Link>
          <Form method="post" className="flex-1">
            <button
              type="submit"
              disabled={submitting}
              className="inline-flex h-10 w-full items-center justify-center rounded-xl bg-rose-600 px-4 text-sm font-medium text-white shadow-xs transition-colors hover:bg-rose-700 disabled:cursor-wait disabled:opacity-60"
            >
              {submitting ? "正在退出…" : "确认退出"}
            </button>
          </Form>
        </div>
      </div>
    </div>
  );
}
