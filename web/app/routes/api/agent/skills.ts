import type { ActionFunctionArgs, LoaderFunctionArgs } from "react-router";

import {
  agentUnauthorizedResponse,
  fetchFromTuke,
  forwardTukeResponse,
  getAuthenticatedAgentUserId,
  tukeUnavailableResponse,
} from "~/lib/tuke-agent.server";
import { readSkillUploadForm } from "~/lib/agent-skills.server";

export async function loader({ request }: LoaderFunctionArgs) {
  const userId = await getAuthenticatedAgentUserId(request);
  if (!userId) return agentUnauthorizedResponse();

  try {
    const { response } = await fetchFromTuke(request, userId, "/api/chat/skills", {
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
  if (request.method.toUpperCase() !== "POST") {
    return Response.json(
      { ok: false, error: "Method Not Allowed" },
      { status: 405, headers: { Allow: "POST" } },
    );
  }

  const parsed = await readSkillUploadForm(request);
  if (!parsed.ok) return parsed.response;

  try {
    const { response } = await fetchFromTuke(request, userId, "/api/chat/skills", {
      method: "POST",
      body: parsed.form,
    });
    return forwardTukeResponse(response);
  } catch (error) {
    return tukeUnavailableResponse(error);
  }
}
