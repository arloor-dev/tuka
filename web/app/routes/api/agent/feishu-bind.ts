import type { ActionFunctionArgs, LoaderFunctionArgs } from "react-router";

import {
  agentUnauthorizedResponse,
  fetchFromTuke,
  forwardTukeResponse,
  getAuthenticatedAgentUserId,
  readBoundedJson,
  tukeUnavailableResponse,
} from "~/lib/tuke-agent.server";

export async function loader({ request }: LoaderFunctionArgs) {
  const userId = await getAuthenticatedAgentUserId(request);
  if (!userId) return agentUnauthorizedResponse();

  const token = new URL(request.url).searchParams.get("token") ?? "";
  const path = token
    ? `/api/chat/feishu/bind?token=${encodeURIComponent(token)}`
    : "/api/chat/feishu/bind";

  try {
    const { response } = await fetchFromTuke(request, userId, path, {
      method: "GET",
    });
    return forwardTukeResponse(response);
  } catch (error) {
    return tukeUnavailableResponse(error);
  }
}

export async function action({ request }: ActionFunctionArgs) {
  const userId = await getAuthenticatedAgentUserId(request);
  if (!userId) return agentUnauthorizedResponse();

  const method = request.method.toUpperCase();
  if (method === "DELETE") {
    try {
      const { response } = await fetchFromTuke(
        request,
        userId,
        "/api/chat/feishu/bind",
        { method: "DELETE" },
      );
      return forwardTukeResponse(response);
    } catch (error) {
      return tukeUnavailableResponse(error);
    }
  }
  if (method !== "POST") {
    return Response.json(
      { ok: false, error: "Method Not Allowed" },
      { status: 405, headers: { Allow: "GET, POST, DELETE" } },
    );
  }

  const parsed = await readBoundedJson(request, 4096);
  if (!parsed.ok) return parsed.response;

  try {
    const { response } = await fetchFromTuke(request, userId, "/api/chat/feishu/bind", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(parsed.value),
    });
    return forwardTukeResponse(response);
  } catch (error) {
    return tukeUnavailableResponse(error);
  }
}

