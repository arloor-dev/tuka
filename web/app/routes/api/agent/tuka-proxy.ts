import type { ActionFunctionArgs, LoaderFunctionArgs } from "react-router";

import {
  agentUnauthorizedResponse,
  getAuthenticatedAgentUserId,
  makeAbortSafeStream,
  tukeUnavailableResponse,
} from "~/lib/tuke-agent.server";

const DEFAULT_TUKA_URL = "http://127.0.0.1:18789";

function getDefaultTukaTarget(): { baseUrl: string; token: string } {
  const baseUrl = (
    process.env.TUKA_DEFAULT_URL?.trim() ||
    process.env.TUKE_AGENT_URL?.trim() ||
    DEFAULT_TUKA_URL
  ).replace(/\/+$/, "");
  const token = (
    process.env.TUKA_DEFAULT_TOKEN?.trim() ||
    process.env.TUKE_INTERNAL_API_KEY?.trim() ||
    ""
  ).trim();
  return { baseUrl, token };
}

function resolveUpstreamTarget(
  request: Request,
): { ok: true; baseUrl: string; token: string } | { ok: false; response: Response } {
  const headerUrl = request.headers.get("X-Tuka-Target-URL")?.trim();
  if (!headerUrl) {
    const def = getDefaultTukaTarget();
    if (!def.token) {
      return {
        ok: false,
        response: Response.json(
          { ok: false, error: "云端默认 Tuka 凭据未配置。" },
          { status: 503, headers: { "Cache-Control": "no-store" } },
        ),
      };
    }
    return { ok: true, baseUrl: def.baseUrl, token: def.token };
  }
  let parsed: URL;
  try {
    parsed = new URL(headerUrl);
  } catch {
    return {
      ok: false,
      response: Response.json(
        { ok: false, error: "无效的 Tuka 目标地址。" },
        { status: 400, headers: { "Cache-Control": "no-store" } },
      ),
    };
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    return {
      ok: false,
      response: Response.json(
        { ok: false, error: "Tuka 目标地址仅支持 http 或 https 协议。" },
        { status: 400, headers: { "Cache-Control": "no-store" } },
      ),
    };
  }
  const normalizedBase = `${parsed.origin}${parsed.pathname}`.replace(/\/+$/, "");
  const token = request.headers.get("X-Tuka-Target-Token")?.trim() || "";
  return { ok: true, baseUrl: normalizedBase, token };
}

function buildUpstreamUrl(baseUrl: string, splat: string, search: string): string | null {
  const cleaned = splat.replace(/^\/+/, "");
  if (!cleaned || cleaned.includes("..")) {
    return null;
  }
  const normalizedBase = baseUrl.replace(/\/+$/, "");
  if (cleaned === "healthz") {
    return `${normalizedBase}/healthz${search}`;
  }
  return `${normalizedBase}/api/chat/${cleaned}${search}`;
}

async function handleTukaProxy(request: Request, splat: string): Promise<Response> {
  const userId = await getAuthenticatedAgentUserId(request);
  if (!userId) return agentUnauthorizedResponse();

  const resolved = resolveUpstreamTarget(request);
  if (!resolved.ok) return resolved.response;

  const incomingUrl = new URL(request.url);
  const upstreamUrl = buildUpstreamUrl(resolved.baseUrl, splat, incomingUrl.search);
  if (!upstreamUrl) {
    return Response.json(
      { ok: false, error: "无效的 Tuka 接口路径。" },
      { status: 400, headers: { "Cache-Control": "no-store" } },
    );
  }

  const method = request.method.toUpperCase();
  const headers = new Headers();
  const accept = request.headers.get("Accept");
  if (accept) headers.set("Accept", accept);
  const contentType = request.headers.get("Content-Type");
  if (contentType) headers.set("Content-Type", contentType);
  const ifNoneMatch = request.headers.get("If-None-Match");
  if (ifNoneMatch) headers.set("If-None-Match", ifNoneMatch);
  if (resolved.token) {
    headers.set("Authorization", `Bearer ${resolved.token}`);
  }

  const hasBody = method !== "GET" && method !== "HEAD" && request.body !== null;
  try {
    const fetchInit: RequestInit & { duplex?: "half" } = {
      method,
      headers,
      signal: request.signal,
    };
    if (hasBody) {
      fetchInit.body = request.body;
      fetchInit.duplex = "half";
    }

    const upstream = await fetch(upstreamUrl, fetchInit);
    const upstreamContentType = upstream.headers.get("Content-Type") || "";
    const isEventStream = upstreamContentType.toLowerCase().includes("text/event-stream");
    const isMediaPath =
      splat.startsWith("media/") ||
      splat === "image_proxy" ||
      splat === "workspace/file";

    const responseHeaders = new Headers();
    if (upstreamContentType) {
      responseHeaders.set("Content-Type", upstreamContentType);
    }

    if (isEventStream) {
      responseHeaders.set("Cache-Control", "no-cache, no-store, no-transform");
      responseHeaders.set("X-Accel-Buffering", "no");
      const safeBody = upstream.body
        ? makeAbortSafeStream(upstream.body, request.signal)
        : null;
      return new Response(safeBody, {
        status: upstream.status,
        statusText: upstream.statusText,
        headers: responseHeaders,
      });
    }

    if (isMediaPath) {
      for (const name of [
        "Cache-Control",
        "Content-Disposition",
        "Content-Length",
        "Content-Security-Policy",
        "ETag",
      ]) {
        const val = upstream.headers.get(name);
        if (val && (upstream.ok || upstream.status === 304)) {
          responseHeaders.set(name, val);
        }
      }
      responseHeaders.set("X-Content-Type-Options", "nosniff");
      if (!responseHeaders.has("Cache-Control")) {
        responseHeaders.set("Cache-Control", "private, no-store");
      }
      return new Response(upstream.body, {
        status: upstream.status,
        statusText: upstream.statusText,
        headers: responseHeaders,
      });
    }

    const contentDisposition = upstream.headers.get("Content-Disposition");
    if (contentDisposition) {
      responseHeaders.set("Content-Disposition", contentDisposition);
    }
    responseHeaders.set("Cache-Control", "no-store");

    return new Response(upstream.body, {
      status: upstream.status,
      statusText: upstream.statusText,
      headers: responseHeaders,
    });
  } catch (error) {
    return tukeUnavailableResponse(error);
  }
}

export async function loader({ request, params }: LoaderFunctionArgs) {
  return handleTukaProxy(request, params["*"] ?? "");
}

export async function action({ request, params }: ActionFunctionArgs) {
  return handleTukaProxy(request, params["*"] ?? "");
}
