import type { LoaderFunctionArgs } from "react-router";

import {
  agentUnauthorizedResponse,
  fetchFromTuke,
  forwardTukeImageResponse,
  getAuthenticatedAgentUserId,
  tukeUnavailableResponse,
} from "~/lib/tuke-agent.server";
import { MAX_PROXIED_IMAGE_URL_LENGTH } from "~/lib/agent-image-proxy";

export async function loader({ request }: LoaderFunctionArgs) {
  const userId = await getAuthenticatedAgentUserId(request);
  if (!userId) return agentUnauthorizedResponse();

  const imageUrl = new URL(request.url).searchParams.get("url")?.trim() ?? "";
  if (!imageUrl || imageUrl.length > MAX_PROXIED_IMAGE_URL_LENGTH) {
    return Response.json({ ok: false, error: "图片 URL 无效。" }, { status: 400 });
  }

  try {
    const { response } = await fetchFromTuke(
      request,
      userId,
      `/api/chat/image_proxy?url=${encodeURIComponent(imageUrl)}`,
      { method: "GET", headers: { Accept: "image/*" } },
    );
    return forwardTukeImageResponse(response);
  } catch (error) {
    return tukeUnavailableResponse(error);
  }
}
