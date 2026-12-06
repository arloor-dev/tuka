import type { LoaderFunctionArgs } from "react-router";

import {
  agentUnauthorizedResponse,
  fetchFromTuke,
  forwardTukeResponse,
  getAuthenticatedAgentUserId,
  tukeUnavailableResponse,
} from "~/lib/tuke-agent.server";

const MAX_SESSION_ID_LENGTH = 200;

export async function loader({ request, params }: LoaderFunctionArgs) {
  const userId = await getAuthenticatedAgentUserId(request);
  if (!userId) return agentUnauthorizedResponse();

  const sessionId = params.sessionId?.trim();
  if (!sessionId || sessionId.length > MAX_SESSION_ID_LENGTH) {
    return Response.json({ ok: false, error: "无效的会话 ID。" }, { status: 400 });
  }

  const rawCursor = new URL(request.url).searchParams.get("cursor");
  if (rawCursor !== null && !/^\d+$/.test(rawCursor)) {
    return Response.json({ ok: false, error: "无效的 event cursor。" }, { status: 400 });
  }
  const query = rawCursor === null ? "" : `?cursor=${encodeURIComponent(rawCursor)}`;

  try {
    const { response } = await fetchFromTuke(
      request,
      userId,
      `/api/chat/sessions/${encodeURIComponent(sessionId)}/run_events${query}`,
      { method: "GET" },
    );
    return forwardTukeResponse(response);
  } catch (error) {
    return tukeUnavailableResponse(error);
  }
}
