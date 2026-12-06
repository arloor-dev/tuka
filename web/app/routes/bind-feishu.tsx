import { Form, Link, redirect, useActionData, useLoaderData, useNavigation } from "react-router";
import type { ActionFunctionArgs, LoaderFunctionArgs, MetaFunction } from "react-router";
import {
  ArrowLeftIcon,
  CheckCircleIcon,
  ExclamationCircleIcon,
  LinkIcon,
} from "@heroicons/react/24/outline";

import { SiteHeader } from "~/components/SiteHeader";
import {
  fetchFromTuke,
  getAuthenticatedAgentUserId,
} from "~/lib/tuke-agent.server";

export const meta: MetaFunction = () => [
  { title: "绑定飞书 | Tuka Stock" },
  { name: "description", content: "把飞书机器人绑定到当前网页账号，以便使用自定义技能。" },
];

interface InspectPayload {
  valid?: boolean;
  reason?: string;
  conflict?: string;
  alreadyBound?: boolean;
  bound?: boolean;
  message?: string;
}

interface LoaderData {
  userId: string;
  token: string;
  inspect: InspectPayload | null;
  error: string | null;
}

function inspectError(payload: InspectPayload | null): string | null {
  if (!payload) return "无法校验绑定链接，请稍后重试。";
  if (payload.valid && !payload.conflict) return null;
  if (payload.reason === "expired") return "绑定链接已过期，请在飞书重新发送 /bind。";
  if (payload.reason === "not_found") return "绑定链接无效，请在飞书重新发送 /bind。";
  if (payload.conflict === "open_id_taken") {
    return "这个飞书账号已绑定其他网页账号。请先在飞书私聊发送 /unbind。";
  }
  if (payload.conflict === "user_taken") {
    return "当前网页账号已绑定其他飞书账号。请先在设置页解绑，或在另一台飞书上发送 /unbind。";
  }
  return payload.message || "绑定链接不可用，请在飞书重新发送 /bind。";
}

export async function loader({ request }: LoaderFunctionArgs) {
  const userId = await getAuthenticatedAgentUserId(request);
  const url = new URL(request.url);
  if (!userId) {
    const callback = `${url.pathname}${url.search}`;
    return redirect(`/login?callback=${encodeURIComponent(callback)}`);
  }

  const token = url.searchParams.get("token")?.trim() ?? "";
  if (!token) {
    return {
      userId,
      token: "",
      inspect: null,
      error: "缺少绑定令牌，请在飞书私聊机器人发送 /bind。",
    } satisfies LoaderData;
  }

  try {
    const { response } = await fetchFromTuke(
      request,
      userId,
      `/api/chat/feishu/bind?token=${encodeURIComponent(token)}`,
      { method: "GET" },
    );
    const payload = (await response.json().catch(() => null)) as InspectPayload | null;
    if (!response.ok) {
      return {
        userId,
        token,
        inspect: payload,
        error: payload?.message || "绑定服务暂时不可用，请稍后重试。",
      } satisfies LoaderData;
    }
    return {
      userId,
      token,
      inspect: payload,
      error: inspectError(payload?.alreadyBound ? { valid: true } : payload),
    } satisfies LoaderData;
  } catch {
    return {
      userId,
      token,
      inspect: null,
      error: "AI 服务暂时不可用，请稍后重试。",
    } satisfies LoaderData;
  }
}

export async function action({ request }: ActionFunctionArgs) {
  const userId = await getAuthenticatedAgentUserId(request);
  const url = new URL(request.url);
  if (!userId) {
    const callback = `${url.pathname}${url.search}`;
    return redirect(`/login?callback=${encodeURIComponent(callback)}`);
  }

  const form = await request.formData();
  const token = String(form.get("token") ?? "").trim();
  if (!token) {
    return { ok: false, error: "缺少绑定令牌，请在飞书重新发送 /bind。" };
  }

  try {
    const { response } = await fetchFromTuke(request, userId, "/api/chat/feishu/bind", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ token }),
    });
    const payload = (await response.json().catch(() => null)) as
      | { ok?: boolean; message?: string; bound?: boolean }
      | null;
    if (!response.ok) {
      return { ok: false, error: payload?.message || "绑定失败，请稍后重试。" };
    }
    return { ok: true, error: null };
  } catch {
    return { ok: false, error: "AI 服务暂时不可用，请稍后重试。" };
  }
}

export default function BindFeishuPage() {
  const { userId, token, inspect, error } = useLoaderData<typeof loader>();
  const actionData = useActionData<typeof action>();
  const navigation = useNavigation();
  const submitting = navigation.state === "submitting";
  const success = actionData && "ok" in actionData && actionData.ok;
  const alreadyBound = Boolean(inspect?.alreadyBound || inspect?.bound);
  const actionError =
    actionData && "error" in actionData && !actionData.ok ? actionData.error : null;
  const displayError = success ? null : actionError || (alreadyBound ? null : error);

  return (
    <div className="min-h-screen bg-[#f7f8fb]">
      <SiteHeader />
      <main className="mx-auto max-w-lg px-4 py-10">
        <div className="rounded-2xl border border-slate-200/85 bg-white p-6 shadow-sm sm:p-7">
          <div className="flex items-center gap-3">
            <span className="grid h-11 w-11 shrink-0 place-items-center rounded-2xl bg-[#f3f1ff] text-[#5b49ce]">
              <LinkIcon className="h-5 w-5" aria-hidden="true" />
            </span>
            <div>
              <h1 className="text-xl font-bold tracking-tight text-slate-900">
                绑定飞书账号
              </h1>
              <p className="mt-0.5 text-xs text-slate-500">
                绑定后飞书私聊可共享自定义技能与定时推送，会话记录保持独立
              </p>
            </div>
          </div>

          <div className="mt-5 flex items-center justify-between rounded-xl border border-slate-200/70 bg-slate-50/80 px-4 py-3 text-sm">
            <span className="text-slate-500">当前网页账号</span>
            <span className="font-mono text-xs font-semibold text-slate-900">
              {userId}
            </span>
          </div>

          {success || alreadyBound ? (
            <div className="mt-5 flex items-start gap-2.5 rounded-xl border border-emerald-200 bg-emerald-50 px-4 py-3 text-sm text-emerald-800">
              <CheckCircleIcon
                className="mt-0.5 h-5 w-5 shrink-0 text-emerald-600"
                aria-hidden="true"
              />
              <span>已绑定。现在可以回到飞书私聊使用自定义技能。</span>
            </div>
          ) : null}

          {displayError ? (
            <div
              className="mt-5 flex items-start gap-2.5 rounded-xl border border-rose-200 bg-rose-50 px-4 py-3 text-sm text-rose-700"
              role="alert"
            >
              <ExclamationCircleIcon
                className="mt-0.5 h-5 w-5 shrink-0 text-rose-500"
                aria-hidden="true"
              />
              <span>{displayError}</span>
            </div>
          ) : null}

          {!success && !alreadyBound && token && !displayError ? (
            <Form method="post" className="mt-6">
              <input type="hidden" name="token" value={token} />
              <button
                type="submit"
                disabled={submitting}
                className="inline-flex h-11 w-full items-center justify-center rounded-xl bg-[#5b49ce] px-4 text-sm font-semibold text-white shadow-xs transition-colors hover:bg-[#4c3bb8] disabled:cursor-wait disabled:opacity-70"
              >
                {submitting ? "绑定中…" : "确认绑定到当前账号"}
              </button>
            </Form>
          ) : null}

          <div className="mt-6 border-t border-slate-100 pt-4">
            <Link
              to="/settings"
              className="inline-flex items-center gap-1.5 text-sm font-medium text-[#5b49ce] transition-colors hover:text-[#4c3bb8]"
            >
              <ArrowLeftIcon className="h-4 w-4" aria-hidden="true" />
              返回设置
            </Link>
          </div>
        </div>
      </main>
    </div>
  );
}
