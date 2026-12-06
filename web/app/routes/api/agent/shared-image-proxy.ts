import type { LoaderFunctionArgs } from "react-router";

import {
  fetchSharedImageFromTuke,
  forwardTukeImageResponse,
  tukeUnavailableResponse,
} from "~/lib/tuke-agent.server";
import { MAX_PROXIED_IMAGE_URL_LENGTH } from "~/lib/agent-image-proxy";

const MAX_TOKEN_LENGTH = 64;

// Public like /share/:token itself: the live share token is the capability.
export async function loader({ request, params }: LoaderFunctionArgs) {
  const token = params.token?.trim();
  const imageUrl = new URL(request.url).searchParams.get("url")?.trim() ?? "";
  if (!token || token.length > MAX_TOKEN_LENGTH) {
    return Response.json({ ok: false, error: "分享链接不存在或已失效。" }, { status: 404 });
  }
  if (!imageUrl || imageUrl.length > MAX_PROXIED_IMAGE_URL_LENGTH) {
    return Response.json({ ok: false, error: "图片 URL 无效。" }, { status: 400 });
  }

  try {
    const { response } = await fetchSharedImageFromTuke(request, token, imageUrl);
    return forwardTukeImageResponse(response);
  } catch (error) {
    return tukeUnavailableResponse(error);
  }
}
