import type { ActionFunctionArgs, LoaderFunctionArgs } from "react-router";

import {
  agentUnauthorizedResponse,
  fetchFromTuka,
  forwardTukaResponse,
  getAuthenticatedAgentUserId,
  readBoundedJson,
  tukaUnavailableResponse,
} from "~/lib/tuka-agent.server";

export async function loader({ request }: LoaderFunctionArgs) {
  const userId = await getAuthenticatedAgentUserId(request);
  if (!userId) return agentUnauthorizedResponse();

  const token = new URL(request.url).searchParams.get("token") ?? "";
  const path = token
    ? `/api/chat/feishu/bind?token=${encodeURIComponent(token)}`
    : "/api/chat/feishu/bind";

  try {
    const { response } = await fetchFromTuka(request, userId, path, {
      method: "GET",
    });
    return forwardTukaResponse(response);
  } catch (error) {
    return tukaUnavailableResponse(error);
  }
}

export async function action({ request }: ActionFunctionArgs) {
  const userId = await getAuthenticatedAgentUserId(request);
  if (!userId) return agentUnauthorizedResponse();

  const method = request.method.toUpperCase();
  if (method === "DELETE") {
    try {
      const { response } = await fetchFromTuka(
        request,
        userId,
        "/api/chat/feishu/bind",
        { method: "DELETE" },
      );
      return forwardTukaResponse(response);
    } catch (error) {
      return tukaUnavailableResponse(error);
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
    const { response } = await fetchFromTuka(request, userId, "/api/chat/feishu/bind", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(parsed.value),
    });
    return forwardTukaResponse(response);
  } catch (error) {
    return tukaUnavailableResponse(error);
  }
}

