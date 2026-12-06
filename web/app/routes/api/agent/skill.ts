import type { ActionFunctionArgs, LoaderFunctionArgs } from "react-router";

import {
  agentUnauthorizedResponse,
  fetchFromTuke,
  forwardTukeResponse,
  getAuthenticatedAgentUserId,
  tukeUnavailableResponse,
} from "~/lib/tuke-agent.server";
import {
  readSkillUploadForm,
  validateSkillName,
} from "~/lib/agent-skills.server";

export async function loader({ request, params }: LoaderFunctionArgs) {
  const userId = await getAuthenticatedAgentUserId(request);
  if (!userId) return agentUnauthorizedResponse();

  const name = validateSkillName(params.name);
  if (!name) {
    return Response.json({ ok: false, error: "无效的技能名。" }, { status: 400 });
  }

  try {
    const { response } = await fetchFromTuke(
      request,
      userId,
      `/api/chat/skills/${encodeURIComponent(name)}`,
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

  const name = validateSkillName(params.name);
  if (!name) {
    return Response.json({ ok: false, error: "无效的技能名。" }, { status: 400 });
  }

  const method = request.method.toUpperCase();
  const path = `/api/chat/skills/${encodeURIComponent(name)}`;

  try {
    if (method === "DELETE") {
      const { response } = await fetchFromTuke(request, userId, path, {
        method: "DELETE",
      });
      return forwardTukeResponse(response);
    }

    if (method === "PUT") {
      const parsed = await readSkillUploadForm(request);
      if (!parsed.ok) return parsed.response;
      const { response } = await fetchFromTuke(request, userId, path, {
        method: "PUT",
        body: parsed.form,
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
