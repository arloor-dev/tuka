import type { ActionFunctionArgs } from "react-router";

import {
  MAX_ATTACHMENT_BYTES,
  normalizedAttachmentMimeType,
} from "~/lib/agent-attachments";
import { uploadAgentMedia } from "~/lib/media-gateway.server";
import {
  agentUnauthorizedResponse,
  getAuthenticatedAgentUserId,
  tukeUnavailableResponse,
} from "~/lib/tuke-agent.server";

const MAX_MULTIPART_BYTES = MAX_ATTACHMENT_BYTES + 1024 * 1024;

export async function action({ request }: ActionFunctionArgs) {
  const userId = await getAuthenticatedAgentUserId(request);
  if (!userId) return agentUnauthorizedResponse();
  if (request.method.toUpperCase() !== "POST") {
    return Response.json({ ok: false, error: "Method Not Allowed" }, { status: 405, headers: { Allow: "POST" } });
  }
  const declaredLength = Number(request.headers.get("content-length") || "0");
  if (Number.isFinite(declaredLength) && declaredLength > MAX_MULTIPART_BYTES) {
    return Response.json({ ok: false, error: "单个文件不能超过 10 MiB。" }, { status: 413 });
  }
  try {
    const form = await request.formData();
    const file = form.get("file");
    if (!(file instanceof File)) {
      return Response.json({ ok: false, error: "缺少文件。" }, { status: 400 });
    }
    const mimeType = normalizedAttachmentMimeType(file.name, file.type);
    if (!mimeType) {
      return Response.json({ ok: false, error: "不支持这种文件格式。" }, { status: 400 });
    }
    if (file.size <= 0 || file.size > MAX_ATTACHMENT_BYTES) {
      return Response.json({ ok: false, error: "单个文件不能超过 10 MiB。" }, { status: 413 });
    }
    const uploaded = await uploadAgentMedia({
      name: file.name || "file",
      mimeType,
      bytes: new Uint8Array(await file.arrayBuffer()),
    }, request.signal);
    return Response.json({
      name: file.name || "file",
      mimeType: uploaded.contentType,
      url: uploaded.url,
      size: uploaded.size,
      sha256: uploaded.sha256,
      deduplicated: uploaded.deduplicated,
      expiresAt: uploaded.expiresAt,
    }, { status: uploaded.deduplicated ? 200 : 201 });
  } catch (error) {
    return tukeUnavailableResponse(error);
  }
}
