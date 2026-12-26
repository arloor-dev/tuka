import dns from "node:dns";
import { isIP } from "node:net";
import { Agent } from "undici";
import type { ActionFunctionArgs, LoaderFunctionArgs } from "react-router";

import {
  etagMatches,
  formatWeakETag,
  isSingleSessionDetailPath,
  maybeSliceSessionPayload,
} from "~/lib/session-window.server";

const MAX_BUFFERED_JSON_BYTES = 32 * 1024 * 1024;

// Validate the actual socket addresses, not a preliminary DNS result that fetch
// would resolve again. Keep the original hostname for Host and TLS verification.
const proxyAgent = new Agent({
  maxOrigins: 128,
  connections: 16,
  connect: {
    lookup(hostname, options, callback) {
      dns.lookup(hostname, { ...options, all: true }, (error, addresses) => {
        if (error) return callback(error, "");
        if (!addresses.length || addresses.some(({ address }) => isBlockedIp(address))) {
          return callback(new Error("非公网目标地址"), "");
        }
        if (options.all) return callback(null, addresses);
        callback(null, addresses[0].address, addresses[0].family);
      });
    },
  },
});

function isBlockedIpv4(ip: string): boolean {
  const parts = ip.split(".");
  if (parts.length !== 4) return true;
  const nums = parts.map((p) => Number(p));
  if (nums.some((n) => !Number.isInteger(n) || n < 0 || n > 255)) return true;
  const [a, b, c] = nums;
  if (a === 0) return true; // 0.0.0.0/8
  if (a === 10) return true; // 10.0.0.0/8 private
  if (a === 100 && b >= 64 && b <= 127) return true; // 100.64.0.0/10 CGNAT / Tailscale
  if (a === 127) return true; // 127.0.0.0/8 loopback
  if (a === 169 && b === 254) return true; // 169.254.0.0/16 link-local & cloud metadata
  if (a === 172 && b >= 16 && b <= 31) return true; // 172.16.0.0/12 private
  if (a === 192 && b === 0 && (c === 0 || c === 2)) return true; // IETF / TEST-NET-1
  if (a === 192 && b === 88 && c === 99) return true; // deprecated 6to4 relay
  if (a === 192 && b === 168) return true; // 192.168.0.0/16 private
  if (a === 198 && (b === 18 || b === 19)) return true; // 198.18.0.0/15 benchmark
  if (a === 198 && b === 51 && c === 100) return true; // TEST-NET-2
  if (a === 203 && b === 0 && c === 113) return true; // TEST-NET-3
  if (a >= 224) return true; // multicast + reserved + broadcast
  return false;
}

function expandIpv6(raw: string): number[] | null {
  const cleaned = raw.toLowerCase().split("%")[0];
  if (cleaned.includes(".")) {
    const lastColon = cleaned.lastIndexOf(":");
    if (lastColon < 0) return null;
    const v4Part = cleaned.slice(lastColon + 1);
    const v4Octets = v4Part.split(".").map((p) => Number(p));
    if (v4Octets.length !== 4 || v4Octets.some((n) => !Number.isInteger(n) || n < 0 || n > 255)) {
      return null;
    }
    const hi = ((v4Octets[0] << 8) | v4Octets[1]).toString(16);
    const lo = ((v4Octets[2] << 8) | v4Octets[3]).toString(16);
    return expandIpv6(`${cleaned.slice(0, lastColon)}:${hi}:${lo}`);
  }
  const halves = cleaned.split("::");
  if (halves.length > 2) return null;
  const left = halves[0] ? halves[0].split(":") : [];
  const right = halves.length === 2 && halves[1] ? halves[1].split(":") : [];
  const missing = 8 - (left.length + right.length);
  if (halves.length === 1 ? missing !== 0 : missing < 1) return null;
  const groups = [...left, ...Array<string>(missing).fill("0"), ...right];
  if (groups.length !== 8) return null;
  const parsed = groups.map((g) => (/^[0-9a-f]{1,4}$/.test(g) ? Number.parseInt(g, 16) : -1));
  if (parsed.some((n) => n < 0 || n > 0xffff)) return null;
  return parsed;
}

function isBlockedIp(rawIp: string): boolean {
  const ip = rawIp.trim().replace(/^\[|\]$/g, "");
  const kind = isIP(ip);
  if (kind === 4) {
    return isBlockedIpv4(ip);
  }
  if (kind === 6) {
    const groups = expandIpv6(ip);
    if (!groups) return true;
    // Only global unicast, excluding transition and documentation prefixes.
    if ((groups[0] & 0xe000) !== 0x2000) return true;
    if (groups[0] === 0x2002 || (groups[0] === 0x3fff && groups[1] < 0x1000)) return true;
    return groups[0] === 0x2001 && (groups[1] < 0x200 || groups[1] === 0x0db8);
  }
  return true;
}

function isBlockedHostname(rawHost: string): boolean {
  const host = rawHost.trim().toLowerCase().replace(/\.+$/, "");
  if (!host) return true;
  if (
    host === "localhost" ||
    host.endsWith(".localhost") ||
    host.endsWith(".local") ||
    host.endsWith(".internal") ||
    host.endsWith(".home.arpa")
  ) {
    return true;
  }
  return false;
}

function validateCustomProxyTarget(parsed: URL): string | null {
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    return "Tuka 目标地址仅支持 http 或 https 协议。";
  }
  if (parsed.username || parsed.password) {
    return "Tuka 目标地址不允许包含用户名或密码。";
  }
  if (parsed.search || parsed.hash || /%(?:00|25|2f|5c|3f|23)/i.test(parsed.pathname)) {
    return "Tuka 目标地址只能包含主机、端口和路径前缀。";
  }
  const hostname = parsed.hostname.replace(/^\[|\]$/g, "");
  if (isBlockedHostname(hostname)) {
    return "出于安全限制，服务端代理不允许访问本机或内网地址（本机 Tuka 请使用浏览器直连模式）。";
  }
  if (isIP(hostname) !== 0) {
    if (isBlockedIp(hostname)) {
      return "出于安全限制，服务端代理不允许访问本机或内网 IP（本机 Tuka 请使用浏览器直连模式）。";
    }
    return null;
  }
  if (!hostname.includes(".")) {
    return "出于安全限制，服务端代理不允许访问内网短主机名。";
  }
  return null;
}

function resolveUpstreamTarget(
  request: Request,
):
  | { ok: true; baseUrl: string; token: string }
  | { ok: false; response: Response } {
  const token = request.headers.get("X-Tuka-Target-Token")?.trim() || "";
  if (token.startsWith("t2.")) {
    return { ok: false, response: Response.json({ error: "加密目标仅支持端到端连接" }, { status: 400 }) };
  }
  const headerUrl = request.headers.get("X-Tuka-Target-URL")?.trim();
  if (!headerUrl) {
    return {
      ok: false,
      response: Response.json(
        { ok: false, error: "缺少 Tuka 目标地址。" },
        { status: 400, headers: { "Cache-Control": "no-store" } },
      ),
    };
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
  const ssrfError = validateCustomProxyTarget(parsed);
  if (ssrfError) {
    return {
      ok: false,
      response: Response.json(
        { ok: false, error: ssrfError },
        { status: 400, headers: { "Cache-Control": "no-store" } },
      ),
    };
  }
  const normalizedBase = `${parsed.origin}${parsed.pathname}`.replace(/\/+$/, "");
  if (!token) {
    return { ok: false, response: Response.json({ error: "请填写目标实例的访问 Token。" }, { status: 401 }) };
  }
  return { ok: true, baseUrl: normalizedBase, token };
}

const INTERNAL_PROXY_QUERY_PARAM = "_tuka_target";

/**
 * Removes proxy-only query parameters (like `_tuka_target`, used to isolate browser cache/connection
 * keys across Tuka targets) while preserving all other query parameters byte-for-byte.
 */
export function stripInternalProxyParams(search: string): string {
  if (!search || !search.includes(INTERNAL_PROXY_QUERY_PARAM)) {
    return search;
  }
  const raw = search.startsWith("?") ? search.slice(1) : search;
  const kept = raw.split("&").filter((part) => {
    if (!part) return false;
    const eq = part.indexOf("=");
    const key = eq >= 0 ? part.slice(0, eq) : part;
    return key !== INTERNAL_PROXY_QUERY_PARAM;
  });
  return kept.length > 0 ? `?${kept.join("&")}` : "";
}

// Only forward the routes used by the Web workbench, never a generic HTTP path.
const allowedRoutes: Record<string, RegExp[]> = {
  GET: [
    /^sessions\/[A-Za-z0-9@._:+-]{1,160}\/subagent-sessions\/[A-Za-z0-9@._:+-]{1,160}$/,
    /^sessions\/[A-Za-z0-9@._:+-]{1,160}\/async-tasks(\/[a-f0-9-]{36}\/output)?$/,
    /^sessions\/[A-Za-z0-9@._:+-]{1,160}\/async-tasks\/[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}\/output\/raw$/,
    /^(healthz|capabilities|events|models|model-catalog|projects|questions|memories)$/,
    /^sessions(\/[^/]+(\/(run_events|export))?)?$/,
    /^(media\/[^/]+|image_proxy|workspace\/file|feishu\/bind)$/,
    /^memories\/files\/notes\/[^/]+\.md$/,
    /^schedules(\/[^/]+)?$/,
  ],
  POST: [
    /^sessions\/[A-Za-z0-9@._:+-]{1,160}\/async-tasks\/[a-f0-9-]{36}\/cancel$/,
    /^(media|run_sse|schedules|schedules\/[^/]+\/run)$/,
    /^sessions\/[^/]+\/(cancel|compact|rollback|share|questions\/[^/]+\/answer)$/,
  ],
  PUT: [/^settings(\/model-choice)?$/, /^memories\/files\/notes\/[^/]+\.md$/, /^schedules\/[^/]+$/],
  PATCH: [/^sessions\/[^/]+(\/navigation)?$/],
  DELETE: [/^sessions\/[^/]+(\/share)?$/, /^feishu\/bind$/, /^memories\/files\/notes\/[^/]+\.md$/, /^schedules\/[^/]+$/],
};

function buildUpstreamUrl(baseUrl: string, cleaned: string, search: string): string | null {
  if (
    !cleaned ||
    /%[0-9a-f]{2}/i.test(cleaned) ||
    cleaned.includes("\\") ||
    cleaned.includes("?") ||
    cleaned.includes("#") ||
    /[\x00-\x1f\x7f]/.test(cleaned) ||
    /[\x00-\x1f\x7f]/.test(search)
  ) {
    return null;
  }
  for (const segment of cleaned.split("/")) {
    if (!segment || segment === "." || segment === "..") {
      return null;
    }
  }
  const normalizedBase = baseUrl.replace(/\/+$/, "");
  const candidate =
    cleaned === "healthz"
      ? `${normalizedBase}/healthz${search}`
      : `${normalizedBase}/api/chat/${cleaned}${search}`;
  try {
    const baseOrigin = new URL(normalizedBase).origin;
    const finalUrl = new URL(candidate);
    if (finalUrl.origin !== baseOrigin) {
      return null;
    }
    return finalUrl.toString();
  } catch {
    return null;
  }
}

const HEALTH_HEADER_TIMEOUT_MS = 8_000;
const SSE_HEADER_TIMEOUT_MS = 15_000;
const DEFAULT_HEADER_TIMEOUT_MS = 25_000;
const LONG_HEADER_TIMEOUT_MS = 60_000;

function upstreamHeaderTimeoutMs(splat: string): number {
  const cleaned = splat.replace(/^\/+/, "");
  if (cleaned === "healthz" || cleaned === "capabilities") {
    return HEALTH_HEADER_TIMEOUT_MS;
  }
  if (cleaned === "events" || cleaned === "run_sse") {
    return SSE_HEADER_TIMEOUT_MS;
  }
  if (cleaned === "media" || cleaned.endsWith("/rollback")) {
    return LONG_HEADER_TIMEOUT_MS;
  }
  return DEFAULT_HEADER_TIMEOUT_MS;
}

function makeAbortSafeStream(
  body: ReadableStream<Uint8Array>,
  signal: AbortSignal,
): ReadableStream<Uint8Array> {
  const reader = body.getReader();
  let closed = false;

  return new ReadableStream<Uint8Array>({
    async pull(controller) {
      try {
        const { done, value } = await reader.read();
        if (closed) return;
        if (done) {
          closed = true;
          controller.close();
        } else {
          controller.enqueue(value);
        }
      } catch (error) {
        if (closed) return;
        closed = true;
        if (signal.aborted || (error as { name?: string }).name === "AbortError") {
          controller.close();
        } else {
          controller.error(error);
        }
      }
    },
    async cancel(reason) {
      if (closed) return;
      closed = true;
      try {
        await reader.cancel(reason);
      } catch {
        // A disconnect commonly races the upstream AbortSignal.
      }
    },
  });
}

async function handleTukaProxy(request: Request, splat: string): Promise<Response> {
  const method = request.method.toUpperCase();
  const rawOutput = splat.endsWith("/output/raw");
  const routeMethod = method === "HEAD" && !rawOutput ? "GET" : method;
  if (!allowedRoutes[routeMethod]?.some((path) => path.test(splat))) {
    return Response.json({ error: "不支持的 Tuka 接口或请求方法。" }, { status: 400 });
  }
  const resolved = resolveUpstreamTarget(request);
  if (!resolved.ok) return resolved.response;

  const incomingUrl = new URL(request.url);
  const upstreamSearch = stripInternalProxyParams(incomingUrl.search);
  const upstreamUrl = buildUpstreamUrl(resolved.baseUrl, splat, upstreamSearch);
  if (!upstreamUrl) {
    return Response.json(
      { ok: false, error: "无效的 Tuka 接口路径。" },
      { status: 400, headers: { "Cache-Control": "no-store" } },
    );
  }

  const headers = new Headers();
  headers.set("Accept-Encoding", "identity");
  const accept = request.headers.get("Accept");
  if (accept) headers.set("Accept", accept);
  const contentType = request.headers.get("Content-Type");
  if (contentType) headers.set("Content-Type", contentType);
  const ifNoneMatch = request.headers.get("If-None-Match");
  if (ifNoneMatch) headers.set("If-None-Match", ifNoneMatch);
  const lastEventId = request.headers.get("Last-Event-ID");
  if (lastEventId) headers.set("Last-Event-ID", lastEventId);
  headers.set("Authorization", `Bearer ${resolved.token}`);
  const hasBody = method !== "GET" && method !== "HEAD" && request.body !== null;
  const upstreamController = new AbortController();
  let timedOut = false;
  const onClientAbort = () => {
    upstreamController.abort(request.signal.reason);
  };
  if (request.signal.aborted) {
    upstreamController.abort(request.signal.reason);
  } else {
    request.signal.addEventListener("abort", onClientAbort, { once: true });
  }
  const timeoutMs = upstreamHeaderTimeoutMs(splat);
  const headerTimer = setTimeout(() => {
    timedOut = true;
    upstreamController.abort(new Error(`upstream_timeout_${timeoutMs}ms`));
  }, timeoutMs);

  try {
    const fetchInit: RequestInit & { duplex?: "half"; dispatcher: Agent } = {
      dispatcher: proxyAgent,
      method,
      headers,
      redirect: "manual",
      signal: upstreamController.signal,
    };
    if (hasBody) {
      fetchInit.body = request.body;
      fetchInit.duplex = "half";
    }

    const upstream = await fetch(upstreamUrl, fetchInit);
    clearTimeout(headerTimer);
    if (upstream.status >= 300 && upstream.status < 400 && upstream.status !== 304) {
      await upstream.body?.cancel();
      return Response.json({ error: "目标返回重定向，请填写最终地址。" }, { status: 502 });
    }
    const upstreamContentType = upstream.headers.get("Content-Type") || "";
    const isEventStream = upstreamContentType.toLowerCase().includes("text/event-stream");
    const isMediaPath =
      splat.startsWith("media/") ||
      splat === "image_proxy" ||
      splat === "workspace/file";

    const responseHeaders = new Headers();
    responseHeaders.set("Vary", "X-Tuka-Target-URL, X-Tuka-Target-Token");
    responseHeaders.set("X-Content-Type-Options", "nosniff");
    responseHeaders.set("Content-Security-Policy", "default-src 'none'; sandbox");
    if (upstreamContentType) {
      responseHeaders.set("Content-Type", upstreamContentType);
    }

    if (rawOutput) {
      for (const name of ["X-Tuka-Total-Bytes", "X-Tuka-From-Bytes", "X-Tuka-Log-Truncated", "X-Tuka-Logs-Expired"]) {
        const value = upstream.headers.get(name);
        if (value !== null) responseHeaders.set(name, value);
      }
    }

    if (isEventStream) {
      responseHeaders.set("Cache-Control", "no-cache, no-store, no-transform");
      responseHeaders.set("X-Accel-Buffering", "no");
      const safeBody = upstream.body
        ? makeAbortSafeStream(upstream.body, upstreamController.signal)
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
        "ETag",
      ]) {
        const val = upstream.headers.get(name);
        if (val && (upstream.ok || upstream.status === 304)) {
          responseHeaders.set(name, val);
        }
      }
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
    const upstreamETag = upstream.headers.get("ETag");
    if (upstreamETag && (upstream.ok || upstream.status === 304)) {
      responseHeaders.set("ETag", upstreamETag);
    }
    responseHeaders.set("Cache-Control", "no-store");

    if (upstream.status === 304) {
      return new Response(null, {
        status: 304,
        statusText: upstream.statusText,
        headers: responseHeaders,
      });
    }

    const isJsonResponse = upstreamContentType.toLowerCase().includes("json");
    const rawContentLength = Number(upstream.headers.get("Content-Length"));
    if (method === "GET" && upstream.status === 200 && isJsonResponse && upstream.body &&
        isSingleSessionDetailPath(splat) && rawContentLength <= MAX_BUFFERED_JSON_BYTES) {
      // Chunked and compressed responses can exceed their declared size.
      let size = 0;
      const limited = upstream.body.pipeThrough(new TransformStream<Uint8Array, Uint8Array>({
        transform(chunk, controller) {
          size += chunk.byteLength;
          if (size > MAX_BUFFERED_JSON_BYTES) throw new Error("Session response too large");
          controller.enqueue(chunk);
        },
      }));
      const rawBytes = new Uint8Array(await new Response(limited).arrayBuffer());
      const finalBytes = maybeSliceSessionPayload(rawBytes, incomingUrl.searchParams);
      const effectiveETag = finalBytes === rawBytes && upstreamETag ? upstreamETag : formatWeakETag(finalBytes);
      responseHeaders.set("ETag", effectiveETag);
      if (etagMatches(ifNoneMatch, effectiveETag)) {
        return new Response(null, { status: 304, headers: responseHeaders });
      }
      return new Response(finalBytes, {
        status: upstream.status,
        statusText: upstream.statusText,
        headers: responseHeaders,
      });
    }

    return new Response(upstream.body, {
      status: upstream.status,
      statusText: upstream.statusText,
      headers: responseHeaders,
    });
  } catch {
    clearTimeout(headerTimer);
    request.signal.removeEventListener("abort", onClientAbort);
    if (timedOut) {
      return Response.json(
        {
          ok: false,
          code: "upstream_timeout",
          error: "连接目标 Tuka 超时，请检查目标是否在线。",
        },
        { status: 504, headers: { "Cache-Control": "no-store" } },
      );
    }
    if (request.signal.aborted) {
      return new Response(null, { status: 499 });
    }
    return Response.json({ error: "无法连接到目标 Tuka，请检查公网地址与网络。" }, { status: 502 });
  }
}

export async function loader({ request, params }: LoaderFunctionArgs) {
  return handleTukaProxy(request, params["*"] ?? "");
}

export async function action({ request, params }: ActionFunctionArgs) {
  return handleTukaProxy(request, params["*"] ?? "");
}
