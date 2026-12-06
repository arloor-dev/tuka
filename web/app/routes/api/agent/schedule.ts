import type { ActionFunctionArgs, LoaderFunctionArgs } from "react-router";

import {
  agentUnauthorizedResponse,
  fetchFromTuke,
  forwardTukeResponse,
  getAuthenticatedAgentUserId,
  readBoundedJson,
  tukeUnavailableResponse,
} from "~/lib/tuke-agent.server";

function scheduleId(raw: string | undefined): string | null {
  if (!raw || !/^[1-9]\d{0,17}$/.test(raw)) return null;
  return raw;
}

export async function loader({ request, params }: LoaderFunctionArgs) {
  const userId = await getAuthenticatedAgentUserId(request);
  if (!userId) return agentUnauthorizedResponse();
  const id = scheduleId(params.id);
  if (!id) {
    return Response.json({ ok: false, error: "无效的定时任务。" }, { status: 400 });
  }

  try {
    const { response } = await fetchFromTuke(
      request,
      userId,
      `/api/chat/schedules/${id}`,
      { method: "GET" },
    );
    return forwardTukeResponse(response);
  } catch (error) {
    return tukeUnavailableResponse(error);
  }
}

export async function action({ request, params }: ActionFunctionArgs) {
  const userId = await getAuthenticatedAgentUserId(request);
  if (!userId) return agentUnauthorizedResponse();
  const id = scheduleId(params.id);
  if (!id) {
    return Response.json({ ok: false, error: "无效的定时任务。" }, { status: 400 });
  }

  const method = request.method.toUpperCase();
  const path = `/api/chat/schedules/${id}`;

  try {
    if (method === "DELETE") {
      const { response } = await fetchFromTuke(request, userId, path, {
        method: "DELETE",
      });
      return forwardTukeResponse(response);
    }
    if (method === "PUT") {
      const parsed = await readBoundedJson(request, 16 * 1024);
      if (!parsed.ok) return parsed.response;
      const { response } = await fetchFromTuke(request, userId, path, {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(parsed.value),
      });
      return forwardTukeResponse(response);
    }
    return Response.json(
      { ok: false, error: "Method Not Allowed" },
      { status: 405, headers: { Allow: "PUT, DELETE" } },
    );
  } catch (error) {
    return tukeUnavailableResponse(error);
  }
}
