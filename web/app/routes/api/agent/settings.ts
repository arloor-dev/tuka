import type { ActionFunctionArgs, LoaderFunctionArgs } from "react-router";

import {
  agentModelSettingsResponse,
  getAgentModelNames,
  getUserDefaultAgentModel,
  setUserDefaultAgentModel,
} from "~/lib/agent-model-settings.server";
import {
  agentUnauthorizedResponse,
  getAuthenticatedAgentUserId,
  readBoundedJson,
} from "~/lib/tuke-agent.server";

const MAX_SETTINGS_BODY_BYTES = 1024;
const SETTINGS_HEADERS = {
  "Cache-Control": "private, no-store",
  Vary: "Cookie",
} as const;

async function settingsResponse(defaultModel: string) {
  return Response.json(await agentModelSettingsResponse(defaultModel), {
    headers: SETTINGS_HEADERS,
  });
}

export async function loader({ request }: LoaderFunctionArgs) {
  const userId = await getAuthenticatedAgentUserId(request);
  if (!userId) return agentUnauthorizedResponse();
  return settingsResponse(await getUserDefaultAgentModel(userId));
}

export async function action({ request }: ActionFunctionArgs) {
  const userId = await getAuthenticatedAgentUserId(request);
  if (!userId) return agentUnauthorizedResponse();
  if (request.method.toUpperCase() !== "PATCH") {
    return Response.json(
      { ok: false, error: "Method Not Allowed" },
      { status: 405, headers: { Allow: "PATCH" } },
    );
  }

  const parsed = await readBoundedJson(request, MAX_SETTINGS_BODY_BYTES);
  if (!parsed.ok) return parsed.response;
  const body = parsed.value;
  if (!body || typeof body !== "object") {
    return Response.json(
      { ok: false, error: "无效的请求内容。" },
      { status: 400 },
    );
  }

  const rawModel = (body as { defaultModel?: unknown }).defaultModel;
  const requested =
    typeof rawModel === "string" ? rawModel.trim().toLowerCase() : "";
  const { models } = await getAgentModelNames();
  if (!requested || !models.includes(requested)) {
    return Response.json(
      { ok: false, error: "不支持该模型。" },
      { status: 400 },
    );
  }
  const model = requested;

  try {
    const saved = await setUserDefaultAgentModel(userId, model);
    if (!saved) {
      return Response.json(
        { ok: false, error: "用户不存在。" },
        { status: 404 },
      );
    }
    return settingsResponse(saved);
  } catch (error) {
    console.error("Failed to update default agent model:", error);
    return Response.json(
      { ok: false, error: "保存默认模型失败。" },
      { status: 500 },
    );
  }
}
