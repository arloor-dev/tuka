import type { ActionFunctionArgs } from "react-router";

import {
  agentUnauthorizedResponse,
  fetchFromTuke,
  forwardTukeResponse,
  getAuthenticatedAgentUserId,
  tukeUnavailableResponse,
} from "~/lib/tuke-agent.server";

function scheduleId(raw: string | undefined): string | null {
  if (!raw || !/^[1-9]\d{0,17}$/.test(raw)) return null;
  return raw;
}

export async function action({ request, params }: ActionFunctionArgs) {
  const userId = await getAuthenticatedAgentUserId(request);
  if (!userId) return agentUnauthorizedResponse();
  const id = scheduleId(params.id);
  if (!id) {
    return Response.json({ ok: false, error: "无效的定时任务。" }, { status: 400 });
  }
  if (request.method.toUpperCase() !== "POST") {
    return Response.json(
      { ok: false, error: "Method Not Allowed" },
      { status: 405, headers: { Allow: "POST" } },
    );
  }

  try {
    const { response } = await fetchFromTuke(
      request,
      userId,
      `/api/chat/schedules/${id}/run`,
      { method: "POST" },
    );
    return forwardTukeResponse(response);
  } catch (error) {
    return tukeUnavailableResponse(error);
  }
}
