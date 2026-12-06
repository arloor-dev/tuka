import type { ActionFunctionArgs } from "react-router";

import {
  agentUnauthorizedResponse,
  fetchFromTuke,
  forwardTukeResponse,
  getAuthenticatedAgentUserId,
  tukeUnavailableResponse,
} from "~/lib/tuke-agent.server";

const MAX_SESSION_ID_LENGTH = 200;

/**
 * 显式取消会话当前正在运行的生成。tuke 的 run 已与 SSE 连接解耦
 * (客户端断连后仍继续跑完并持久化),停止按钮必须调用此端点才能真正停止;
 * tuke 侧幂等返回 204,重复调用安全。
 */
export async function action({ request, params }: ActionFunctionArgs) {
  const userId = await getAuthenticatedAgentUserId(request);
  if (!userId) return agentUnauthorizedResponse();

  if (request.method.toUpperCase() !== "POST") {
    return Response.json(
      { ok: false, error: "Method Not Allowed" },
      { status: 405, headers: { Allow: "POST" } },
    );
  }

  const sessionId = params.sessionId?.trim();
  if (!sessionId || sessionId.length > MAX_SESSION_ID_LENGTH) {
    return Response.json({ ok: false, error: "无效的会话 ID。" }, { status: 400 });
  }

  try {
    const { response } = await fetchFromTuke(
      request,
      userId,
      `/api/chat/sessions/${encodeURIComponent(sessionId)}/cancel`,
      { method: "POST" },
    );
    return forwardTukeResponse(response);
  } catch (error) {
    return tukeUnavailableResponse(error);
  }
}
