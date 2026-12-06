import type { ActionFunctionArgs } from "react-router";

import {
  agentUnauthorizedResponse,
  fetchFromTuke,
  forwardTukeResponse,
  getAuthenticatedAgentUserId,
  tukeUnavailableResponse,
} from "~/lib/tuke-agent.server";

const MAX_SESSION_ID_LENGTH = 200;

export async function action({ request, params }: ActionFunctionArgs) {
  const method = request.method.toUpperCase();
  if (method !== "POST" && method !== "DELETE") {
    return Response.json(
      { ok: false, error: "Method Not Allowed" },
      { status: 405, headers: { Allow: "POST, DELETE" } },
    );
  }

  const userId = await getAuthenticatedAgentUserId(request);
  if (!userId) return agentUnauthorizedResponse();

  const sessionId = params.sessionId?.trim();
  if (!sessionId || sessionId.length > MAX_SESSION_ID_LENGTH) {
    return Response.json({ ok: false, error: "无效的会话 ID。" }, { status: 400 });
  }

  try {
    const { response } = await fetchFromTuke(
      request,
      userId,
      `/api/chat/sessions/${encodeURIComponent(sessionId)}/share`,
      { method },
    );
    return forwardTukeResponse(response);
  } catch (error) {
    return tukeUnavailableResponse(error);
  }
}
