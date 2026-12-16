import type { ActionFunctionArgs, LoaderFunctionArgs } from "react-router";

import {
  agentUnauthorizedResponse,
  fetchFromTuka,
  forwardTukaResponse,
  getAuthenticatedAgentUserId,
  tukaUnavailableResponse,
} from "~/lib/tuka-agent.server";
import { readSkillUploadForm } from "~/lib/agent-skills.server";

export async function loader({ request }: LoaderFunctionArgs) {
  const userId = await getAuthenticatedAgentUserId(request);
  if (!userId) return agentUnauthorizedResponse();

  try {
    const { response } = await fetchFromTuka(request, userId, "/api/chat/skills", {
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

  const parsed = await readSkillUploadForm(request);
  if (!parsed.ok) return parsed.response;

  try {
    const { response } = await fetchFromTuka(request, userId, "/api/chat/skills", {
      method: "POST",
      body: parsed.form,
    });
    return forwardTukaResponse(response);
  } catch (error) {
    return tukaUnavailableResponse(error);
  }
}
