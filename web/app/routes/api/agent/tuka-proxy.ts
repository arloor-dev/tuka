import { lookup } from "node:dns/promises";
import { isIP } from "node:net";
import type { ActionFunctionArgs, LoaderFunctionArgs } from "react-router";

import {
  etagMatches,
  formatWeakETag,
  isSingleSessionDetailPath,
  maybeSliceSessionPayload,
} from "~/lib/session-window.server";
import {
  agentUnauthorizedResponse,
  getAuthenticatedAgentUserId,
  makeAbortSafeStream,
  tukaUnavailableResponse,
} from "~/lib/tuka-agent.server";

const DNS_VALIDATION_CACHE_TTL_MS = 60_000;
const DNS_VALIDATION_CACHE_MAX = 256;
const MAX_BUFFERED_JSON_BYTES = 32 * 1024 * 1024;
const dnsValidationCache = new Map<string, { error: string | null; expiresAt: number }>();

function getDefaultTukaTarget(): { baseUrl: string; token: string } | null {
  const baseUrl = (process.env.TUKA_DEFAULT_URL?.trim() || "").replace(/\/+$/, "");
  const token = (process.env.TUKA_DEFAULT_TOKEN?.trim() || "").trim();
  if (!baseUrl || !token) {
    return null;
  }
  try {
    const parsed = new URL(baseUrl);
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
      return null;
    }
    return {
      baseUrl: `${parsed.origin}${parsed.pathname}`.replace(/\/+$/, ""),
      token,
    };
  } catch {
    return null;
  }
}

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
    // Unspecified :: or loopback ::1
    const firstSevenZero = groups.slice(0, 7).every((g) => g === 0);
    if (firstSevenZero && (groups[7] === 0 || groups[7] === 1)) return true;
    // IPv4-mapped ::ffff:0:0/96 or IPv4-compatible ::/96
    const firstFiveZero = groups.slice(0, 5).every((g) => g === 0);
    if (firstFiveZero && (groups[5] === 0xffff || groups[5] === 0)) {
      const a = (groups[6] >> 8) & 0xff;
      const b = groups[6] & 0xff;
      const c = (groups[7] >> 8) & 0xff;
      const d = groups[7] & 0xff;
      return isBlockedIpv4(`${a}.${b}.${c}.${d}`);
    }
    // NAT64 well-known prefix 64:ff9b::/96 (embedded IPv4)
    if (
      groups[0] === 0x0064 &&
      groups[1] === 0xff9b &&
      groups[2] === 0 &&
      groups[3] === 0 &&
      groups[4] === 0 &&
      groups[5] === 0
    ) {
      return true;
    }
    if ((groups[0] & 0xfe00) === 0xfc00) return true; // fc00::/7 ULA
    if ((groups[0] & 0xffc0) === 0xfe80) return true; // fe80::/10 link-local
    if ((groups[0] & 0xffc0) === 0xfec0) return true; // fec0::/10 site-local
    if ((groups[0] & 0xff00) === 0xff00) return true; // ff00::/8 multicast
    if (groups[0] === 0x0100 && groups[1] === 0 && groups[2] === 0 && groups[3] === 0) return true; // 100::/64 discard
    if (groups[0] === 0x2001 && groups[1] === 0x0db8) return true; // 2001:db8::/32 docs
    return false;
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

async function validateCustomProxyTarget(parsed: URL): Promise<string | null> {
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    return "Tuka 目标地址仅支持 http 或 https 协议。";
  }
  if (parsed.username || parsed.password) {
    return "Tuka 目标地址不允许包含用户名或密码。";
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
  const cacheKey = hostname.toLowerCase();
  const now = Date.now();
  const cached = dnsValidationCache.get(cacheKey);
  if (cached && cached.expiresAt > now) {
    return cached.error;
  }
  let resolved: Array<{ address: string }>;
  try {
    resolved = await lookup(hostname, { all: true, verbatim: true });
  } catch {
    return "无法解析目标 Tuka 域名。";
  }
  if (!resolved.length) {
    return "无法解析目标 Tuka 域名。";
  }
  for (const entry of resolved) {
    if (isBlockedIp(entry.address)) {
      const blockedErr = "出于安全限制，服务端代理不允许访问解析到内网或保留地址的目标。";
      if (dnsValidationCache.size >= DNS_VALIDATION_CACHE_MAX) {
        const oldest = dnsValidationCache.keys().next().value;
        if (oldest) dnsValidationCache.delete(oldest);
      }
      dnsValidationCache.set(cacheKey, { error: blockedErr, expiresAt: now + DNS_VALIDATION_CACHE_TTL_MS });
      return blockedErr;
    }
  }
  if (dnsValidationCache.size >= DNS_VALIDATION_CACHE_MAX) {
    const oldest = dnsValidationCache.keys().next().value;
    if (oldest) dnsValidationCache.delete(oldest);
  }
  dnsValidationCache.set(cacheKey, { error: null, expiresAt: now + DNS_VALIDATION_CACHE_TTL_MS });
  return null;
}

async function resolveUpstreamTarget(
  request: Request,
): Promise<
  | { ok: true; baseUrl: string; token: string; isDefault: boolean }
  | { ok: false; response: Response }
> {
  if (request.headers.get("X-Tuka-Target-Token")?.trim().startsWith("t2.")) {
    return { ok: false, response: Response.json({ error: "加密目标仅支持端到端连接" }, { status: 400 }) };
  }
  const headerUrl = request.headers.get("X-Tuka-Target-URL")?.trim();
  if (!headerUrl) {
    const def = getDefaultTukaTarget();
    if (!def) {
      console.error(
        "[tuka-proxy] Default cloud Tuka is misconfigured: both TUKA_DEFAULT_URL and TUKA_DEFAULT_TOKEN are required.",
      );
      return {
        ok: false,
        response: Response.json(
          { ok: false, error: "云端默认 Tuka 未配置（缺少 TUKA_DEFAULT_URL 或 TUKA_DEFAULT_TOKEN）。" },
          { status: 503, headers: { "Cache-Control": "no-store" } },
        ),
      };
    }
    return { ok: true, baseUrl: def.baseUrl, token: def.token, isDefault: true };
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
  const ssrfError = await validateCustomProxyTarget(parsed);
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
  const token = request.headers.get("X-Tuka-Target-Token")?.trim() || "";
  return { ok: true, baseUrl: normalizedBase, token, isDefault: false };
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

function buildUpstreamUrl(baseUrl: string, splat: string, search: string): string | null {
  const cleaned = splat.replace(/^\/+/, "");
  if (
    !cleaned ||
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

async function handleTukaProxy(request: Request, splat: string): Promise<Response> {
  const userId = await getAuthenticatedAgentUserId(request);
  if (!userId) return agentUnauthorizedResponse();

  const resolved = await resolveUpstreamTarget(request);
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

  const method = request.method.toUpperCase();
  const headers = new Headers();
  const accept = request.headers.get("Accept");
  if (accept) headers.set("Accept", accept);
  const contentType = request.headers.get("Content-Type");
  if (contentType) headers.set("Content-Type", contentType);
  const ifNoneMatch = request.headers.get("If-None-Match");
  if (ifNoneMatch) headers.set("If-None-Match", ifNoneMatch);
  const lastEventId = request.headers.get("Last-Event-ID");
  if (lastEventId) headers.set("Last-Event-ID", lastEventId);
  if (resolved.token) {
    headers.set("Authorization", `Bearer ${resolved.token}`);
  }
  if (resolved.isDefault) {
    headers.set("X-Tuke-User-ID", userId);
  }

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
    const fetchInit: RequestInit & { duplex?: "half" } = {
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
    const upstreamContentType = upstream.headers.get("Content-Type") || "";
    const isEventStream = upstreamContentType.toLowerCase().includes("text/event-stream");
    const isMediaPath =
      splat.startsWith("media/") ||
      splat === "image_proxy" ||
      splat === "workspace/file";

    const responseHeaders = new Headers();
    responseHeaders.set("Vary", "Cookie, X-Tuka-Target-URL");
    if (upstreamContentType) {
      responseHeaders.set("Content-Type", upstreamContentType);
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
      responseHeaders.set("Vary", "Cookie, X-Tuka-Target-URL, X-Tuka-Target-Token");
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
    const rawContentLength = Number(upstream.headers.get("Content-Length") || "");
    const withinBufferLimit =
      !Number.isFinite(rawContentLength) || rawContentLength <= MAX_BUFFERED_JSON_BYTES;
    if (method === "GET" && upstream.status === 200 && isJsonResponse && withinBufferLimit) {
      const rawBytes = new Uint8Array(await upstream.arrayBuffer());
      const isSessionDetail = isSingleSessionDetailPath(splat);
      const finalBytes = isSessionDetail
        ? maybeSliceSessionPayload(rawBytes, incomingUrl.searchParams)
        : rawBytes;
      if (isSessionDetail) {
        const slicedByProxy = finalBytes !== rawBytes;
        const effectiveETag =
          !slicedByProxy && upstreamETag ? upstreamETag : formatWeakETag(finalBytes);
        responseHeaders.set("ETag", effectiveETag);
        if (etagMatches(ifNoneMatch, effectiveETag)) {
          return new Response(null, {
            status: 304,
            headers: responseHeaders,
          });
        }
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
  } catch (error) {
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
    return tukaUnavailableResponse(error);
  }
}

export async function loader({ request, params }: LoaderFunctionArgs) {
  return handleTukaProxy(request, params["*"] ?? "");
}

export async function action({ request, params }: ActionFunctionArgs) {
  return handleTukaProxy(request, params["*"] ?? "");
}
