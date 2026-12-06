import type { ActionFunctionArgs, LoaderFunctionArgs } from "react-router";

import {
  agentUnauthorizedResponse,
  fetchFromTuke,
  forwardTukeResponse,
  getAuthenticatedAgentUserId,
  readBoundedJson,
  tukeUnavailableResponse,
} from "~/lib/tuke-agent.server";

// tuke accepts notes up to 32 KiB; JSON escaping can roughly double that.
const MAX_MEMORY_BODY_BYTES = 2 * 32 * 1024 + 4096;

// Only `notes/<name>.md` is addressable. Rejecting dot-leading names also
// rejects `..`, which fetch would otherwise normalize into another endpoint.
function memoryFilePath(raw: string | undefined): string | null {
  if (!raw || new TextEncoder().encode(raw).length > 200) return null;
  const match = /^notes\/([^/\\:\r\n\0]+\.md)$/.exec(raw);
  if (!match || match[1].startsWith(".")) return null;
  return `notes/${encodeURIComponent(match[1])}`;
}

function invalidPathResponse(): Response {
  return Response.json({ ok: false, error: "无效的记忆文件。" }, { status: 400 });
}

export async function loader({ request, params }: LoaderFunctionArgs) {
  const userId = await getAuthenticatedAgentUserId(request);
  if (!userId) return agentUnauthorizedResponse();
  const path = memoryFilePath(params["*"]);
  if (!path) return invalidPathResponse();

  const incoming = new URL(request.url).searchParams;
  const query = new URLSearchParams();
  for (const name of ["offset", "limit"]) {
    const value = incoming.get(name);
    if (value !== null) query.set(name, value);
  }
  const suffix = query.toString() ? `?${query}` : "";

  try {
    const { response } = await fetchFromTuke(
      request,
      userId,
      `/api/chat/memories/files/${path}${suffix}`,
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
  const path = memoryFilePath(params["*"]);
  if (!path) return invalidPathResponse();

  const method = request.method.toUpperCase();
  if (method !== "PUT" && method !== "DELETE") {
    return Response.json(
      { ok: false, error: "Method Not Allowed" },
      { status: 405, headers: { Allow: "PUT, DELETE" } },
    );
  }
  const parsed = await readBoundedJson(request, MAX_MEMORY_BODY_BYTES);
  if (!parsed.ok) return parsed.response;

  try {
    const { response } = await fetchFromTuke(
      request,
      userId,
      `/api/chat/memories/files/${path}`,
      {
        method,
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(parsed.value),
      },
    );
    return forwardTukeResponse(response);
  } catch (error) {
    return tukeUnavailableResponse(error);
  }
}
