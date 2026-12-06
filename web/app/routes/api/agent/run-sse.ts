import type { ActionFunctionArgs } from "react-router";

import {
  getAgentModelNames,
  getUserDefaultAgentModel,
} from "~/lib/agent-model-settings.server";
import {
  IMAGE_MIME_TYPES,
  MAX_ATTACHMENTS_PER_TURN,
  isSupportedDocument,
  modelSupportsFiles,
  modelSupportsImages,
} from "~/lib/agent-attachments";
import { validateStableMediaURL } from "~/lib/media-gateway.server";
import {
  agentUnauthorizedResponse,
  fetchFromTuke,
  forwardTukeResponse,
  getAuthenticatedAgentUserId,
  makeAbortSafeStream,
  readBoundedJson,
  tukeUnavailableResponse,
} from "~/lib/tuke-agent.server";

const MAX_MESSAGE_LENGTH = 32_000;
const MAX_SESSION_ID_LENGTH = 200;
const MAX_UPSTREAM_BODY_BYTES = 64 * 1024;
const MAX_RUN_REQUEST_BODY_BYTES = 64 * 1024;
const MAX_IMAGES_PER_TURN = MAX_ATTACHMENTS_PER_TURN;
const MAX_FILES_PER_TURN = MAX_ATTACHMENTS_PER_TURN;

export async function action({ request }: ActionFunctionArgs) {
  const userId = await getAuthenticatedAgentUserId(request);
  if (!userId) return agentUnauthorizedResponse();

  if (request.method.toUpperCase() !== "POST") {
    return Response.json(
      { ok: false, error: "Method Not Allowed" },
      { status: 405, headers: { Allow: "POST" } }
    );
  }

  const parsed = await readBoundedJson(request, MAX_RUN_REQUEST_BODY_BYTES);
  if (!parsed.ok) return parsed.response;
  const body = parsed.value;

  if (!body || typeof body !== "object") {
    return Response.json(
      { ok: false, error: "无效的请求内容。" },
      { status: 400 }
    );
  }

  const rawMessage = (body as { message?: unknown }).message;
  const rawSessionId = (body as { sessionId?: unknown }).sessionId;
  const rawModel = (body as { model?: unknown }).model;
  const rawImages = (body as { images?: unknown }).images;
  const rawFiles = (body as { files?: unknown }).files;
  if (rawImages !== undefined && !Array.isArray(rawImages)) {
    return Response.json(
      { ok: false, error: "图片数据格式无效。" },
      { status: 400 }
    );
  }
  if ((rawImages?.length || 0) > MAX_IMAGES_PER_TURN) {
    return Response.json(
      { ok: false, error: "每条消息最多上传 4 张图片。" },
      { status: 400 }
    );
  }
  if (rawFiles !== undefined && !Array.isArray(rawFiles)) {
    return Response.json({ ok: false, error: "文件数据格式无效。" }, { status: 400 });
  }
  if (
    (rawFiles?.length || 0) > MAX_FILES_PER_TURN ||
    (rawImages?.length || 0) + (rawFiles?.length || 0) > MAX_ATTACHMENTS_PER_TURN
  ) {
    return Response.json({ ok: false, error: "每条消息最多上传 4 个附件。" }, { status: 400 });
  }

  const images: Array<{ name: string; mimeType: string; url: string }> = [];
  for (const value of rawImages || []) {
    if (!value || typeof value !== "object") {
      return Response.json(
        { ok: false, error: "图片数据格式无效。" },
        { status: 400 }
      );
    }
    const image = value as Record<string, unknown>;
    const mimeType =
      typeof image.mimeType === "string" ? image.mimeType.trim() : "";
    const rawURL = typeof image.url === "string" ? image.url.trim() : "";
    if (!IMAGE_MIME_TYPES.has(mimeType)) {
      return Response.json(
        { ok: false, error: "仅支持 JPEG、PNG、WebP 或 GIF 图片。" },
        { status: 400 }
      );
    }
    let url: string;
    try {
      url = validateStableMediaURL(rawURL);
    } catch {
      return Response.json(
        { ok: false, error: "图片稳定 URL 无效，请重新上传。" },
        { status: 400 }
      );
    }
    const rawName = typeof image.name === "string" ? image.name.trim() : "";
    images.push({
      name: rawName && rawName.length <= 200 ? rawName : "image",
      mimeType,
      url,
    });
  }

  const files: Array<{ name: string; mimeType: string; url: string }> = [];
  for (const value of rawFiles || []) {
    if (!value || typeof value !== "object") {
      return Response.json({ ok: false, error: "文件数据格式无效。" }, { status: 400 });
    }
    const file = value as Record<string, unknown>;
    const name = typeof file.name === "string" ? file.name.trim() : "";
    const mimeType = typeof file.mimeType === "string" ? file.mimeType.trim() : "";
    const rawURL = typeof file.url === "string" ? file.url.trim() : "";
    if (!name || name.length > 200 || !isSupportedDocument(name, mimeType)) {
      return Response.json({ ok: false, error: "不支持这种文件格式。" }, { status: 400 });
    }
    let url: string;
    try {
      url = validateStableMediaURL(rawURL);
    } catch {
      return Response.json({ ok: false, error: "文件稳定 URL 无效，请重新上传。" }, { status: 400 });
    }
    files.push({ name, mimeType, url });
  }

  if (
    typeof rawMessage !== "string" ||
    (!rawMessage.trim() && images.length === 0 && files.length === 0)
  ) {
    return Response.json(
      { ok: false, error: "消息不能为空。" },
      { status: 400 }
    );
  }

  const message = rawMessage.trim();
  if (message.length > MAX_MESSAGE_LENGTH) {
    return Response.json(
      { ok: false, error: `消息不能超过 ${MAX_MESSAGE_LENGTH} 个字符。` },
      { status: 400 }
    );
  }

  let sessionId: string | undefined;
  if (rawSessionId !== undefined && rawSessionId !== null) {
    if (typeof rawSessionId !== "string" || !rawSessionId.trim()) {
      return Response.json(
        { ok: false, error: "无效的会话 ID。" },
        { status: 400 }
      );
    }
    sessionId = rawSessionId.trim();
    if (sessionId.length > MAX_SESSION_ID_LENGTH) {
      return Response.json(
        { ok: false, error: "无效的会话 ID。" },
        { status: 400 }
      );
    }
  }

  let model: string | undefined;
  if (rawModel !== undefined && rawModel !== null) {
    if (typeof rawModel !== "string" || !rawModel.trim()) {
      return Response.json(
        { ok: false, error: "不支持的 AI 模型。" },
        { status: 400 }
      );
    }
    model = rawModel.trim();
  }

  try {
    if (model) {
      const { models } = await getAgentModelNames();
      if (!models.includes(model)) {
        return Response.json(
          { ok: false, error: "不支持的 AI 模型。" },
          { status: 400 }
        );
      }
    }
    const selectedModel = model || (await getUserDefaultAgentModel(userId));
    if (
      !sessionId &&
      ((images.length > 0 && !modelSupportsImages(selectedModel)) ||
        (files.length > 0 && !modelSupportsFiles(selectedModel)))
    ) {
      return Response.json(
        { ok: false, error: "当前模型不支持附件输入。" },
        { status: 400 }
      );
    }
    const payload = sessionId
      ? {
          sessionId,
          message,
          ...(images.length > 0 ? { images } : {}),
          ...(files.length > 0 ? { files } : {}),
        }
      : {
          message,
          model: selectedModel,
          ...(images.length > 0 ? { images } : {}),
          ...(files.length > 0 ? { files } : {}),
        };
    const serializedPayload = JSON.stringify(payload);
    if (
      new TextEncoder().encode(serializedPayload).byteLength > MAX_UPSTREAM_BODY_BYTES
    ) {
      return Response.json(
        {
          ok: false,
          error: "消息或图片数据过大，请缩小后重试。",
        },
        { status: 413 }
      );
    }
    const { response } = await fetchFromTuke(
      request,
      userId,
      "/api/chat/run_sse",
      {
        method: "POST",
        headers: {
          Accept: "text/event-stream",
          "Content-Type": "application/json",
        },
        body: serializedPayload,
      }
    );

    const safeResponse = response.body
      ? new Response(makeAbortSafeStream(response.body, request.signal), {
          status: response.status,
          statusText: response.statusText,
          headers: response.headers,
        })
      : response;

    return forwardTukeResponse(safeResponse, {
      "Cache-Control": "no-cache, no-store, no-transform",
      "Content-Type":
        safeResponse.headers.get("Content-Type") ||
        "text/event-stream; charset=utf-8",
      "X-Accel-Buffering": "no",
    });
  } catch (error) {
    return tukeUnavailableResponse(error);
  }
}
