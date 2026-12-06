import type { ActionFunctionArgs, LoaderFunctionArgs } from "react-router";

import {
  agentUnauthorizedResponse,
  fetchFromTuke,
  forwardTukeResponse,
  getAuthenticatedAgentUserId,
  readBoundedJson,
  tukeUnavailableResponse,
} from "~/lib/tuke-agent.server";

const MAX_SESSION_ID_LENGTH = 200;
const MAX_TITLE_LENGTH = 100;

function validateSessionId(sessionId: string | undefined): string | null {
  if (!sessionId) return null;
  const normalized = sessionId.trim();
  if (!normalized || normalized.length > MAX_SESSION_ID_LENGTH) return null;
  return normalized;
}

export async function loader({ request, params }: LoaderFunctionArgs) {
  const userId = await getAuthenticatedAgentUserId(request);
  if (!userId) return agentUnauthorizedResponse();

  const sessionId = validateSessionId(params.sessionId);
  if (!sessionId) {
    return Response.json({ ok: false, error: "无效的会话 ID。" }, { status: 400 });
  }

  try {
    const { response } = await fetchFromTuke(
      request,
      userId,
      `/api/chat/sessions/${encodeURIComponent(sessionId)}`,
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

  const sessionId = validateSessionId(params.sessionId);
  if (!sessionId) {
    return Response.json({ ok: false, error: "无效的会话 ID。" }, { status: 400 });
  }

  const method = request.method.toUpperCase();
  const path = `/api/chat/sessions/${encodeURIComponent(sessionId)}`;

  try {
    if (method === "DELETE") {
      const { response } = await fetchFromTuke(request, userId, path, {
        method: "DELETE",
      });
      return forwardTukeResponse(response);
    }

    if (method === "PATCH") {
      const parsed = await readBoundedJson(request, 8 * 1024);
      if (!parsed.ok) return parsed.response;
      const body = parsed.value;

      const title =
        body && typeof body === "object" && "title" in body
          ? (body as { title?: unknown }).title
          : undefined;
      const starred =
        body && typeof body === "object" && "starred" in body
          ? (body as { starred?: unknown }).starred
          : undefined;
      const payload: { title?: string; starred?: boolean } = {};
      if (typeof title === "string") {
        const normalizedTitle = title.trim();
        if (!normalizedTitle) {
          return Response.json(
            { ok: false, error: "会话名称不能为空。" },
            { status: 400 },
          );
        }
        if (normalizedTitle.length > MAX_TITLE_LENGTH) {
          return Response.json(
            { ok: false, error: `会话名称不能超过 ${MAX_TITLE_LENGTH} 个字符。` },
            { status: 400 },
          );
        }
        payload.title = normalizedTitle;
      }
      if (typeof starred === "boolean") {
        payload.starred = starred;
      }
      if (payload.title === undefined && payload.starred === undefined) {
        return Response.json(
          { ok: false, error: "请提供会话名称或收藏状态。" },
          { status: 400 },
        );
      }

      const { response } = await fetchFromTuke(request, userId, path, {
        method: "PATCH",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(payload),
      });
      return forwardTukeResponse(response);
    }

    return Response.json(
      { ok: false, error: "Method Not Allowed" },
      { status: 405, headers: { Allow: "PATCH, DELETE" } },
    );
  } catch (error) {
    return tukeUnavailableResponse(error);
  }
}
