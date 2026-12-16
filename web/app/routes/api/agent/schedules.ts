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

  try {
    const { response } = await fetchFromTuka(request, userId, "/api/chat/schedules", {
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
  if (request.method.toUpperCase() !== "POST") {
    return Response.json(
      { ok: false, error: "Method Not Allowed" },
      { status: 405, headers: { Allow: "POST" } },
    );
  }

  const parsed = await readBoundedJson(request, 16 * 1024);
  if (!parsed.ok) return parsed.response;

  try {
    const { response } = await fetchFromTuka(request, userId, "/api/chat/schedules", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(parsed.value),
    });
    return forwardTukaResponse(response);
  } catch (error) {
    return tukaUnavailableResponse(error);
  }
}
