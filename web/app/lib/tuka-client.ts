import { relayFetch } from "./tuka-relay";
import {
  effectiveConnectionMode,
  normalizeTukaBaseUrl,
  type TukaTarget,
} from "~/lib/tuka-targets";

export interface AgentChatModel {
  id: string;
  thinkingLevel: string;
  thinkingLevels?: string[];
  catalogProvider?: string;
}

export interface TukaModelInfo {
  name: string;
  supportsImages: boolean;
  supportsFiles: boolean;
  chatModel?: AgentChatModel;
}

export interface TukaModelOption {
  id: string;
  supportsImages?: boolean;
  name?: string;
  aliases?: string[];
  thinkingLevels?: string[];
  defaultThinking?: string;
  inferred?: boolean;
}

export interface TukaModelCatalog {
  models: TukaModelOption[];
  defaultModel?: string;
  source?: string;
  refreshAfterSeconds?: number;
}

export function parseAgentChatModel(value: unknown): AgentChatModel | null {
  if (!value || typeof value !== "object") return null;
  const rec = value as Record<string, unknown>;
  const id = typeof rec.id === "string" ? rec.id.trim() : "";
  const thinkingLevel =
    typeof rec.thinkingLevel === "string" ? rec.thinkingLevel.trim() : "";
  if (!id || !thinkingLevel) return null;
  const levels = Array.isArray(rec.thinkingLevels)
    ? rec.thinkingLevels.filter((v): v is string => typeof v === "string" && v.trim() !== "")
    : undefined;
  const catalogProvider =
    typeof rec.catalogProvider === "string" ? rec.catalogProvider.trim() : undefined;
  return {
    id,
    thinkingLevel,
    ...(levels && levels.length > 0 ? { thinkingLevels: levels } : {}),
    ...(catalogProvider ? { catalogProvider } : {}),
  };
}

export function thinkingLevelLabel(level: string): string {
  switch (level) {
    case "auto":
      return "模型默认";
    case "off":
      return "关闭";
    case "minimal":
      return "极低";
    case "low":
      return "低";
    case "medium":
      return "中";
    case "high":
      return "高";
    case "xhigh":
      return "超高";
    case "max":
      return "最高";
    default:
      return level || "默认";
  }
}

export interface TukaModelsResponse {
  defaultModel: string;
  models: TukaModelInfo[];
}

export interface TukaCapabilities {
  app: string;
  version: string;
  mode: "desktop" | "headless" | string;
  features: {
    projects?: boolean;
    workspaceFiles?: boolean;
    git?: boolean;
    browserAgent?: boolean;
    computerAgent?: boolean;
    askUser?: boolean;
    steer?: boolean;
    manualCompaction?: boolean;
    memories?: boolean;
    schedules?: boolean;
    feishu?: boolean;
    mediaThumbnails?: boolean;
    share?: boolean;
  };
}

export interface TukaQuestionOption {
  label: string;
  description?: string;
}

export interface TukaQuestionItem {
  id: string;
  header?: string;
  question: string;
  options: TukaQuestionOption[];
  multiSelect: boolean;
  placeholder?: string;
}

export interface TukaPendingQuestion {
  requestId: string;
  sessionId: string;
  invocationId?: string;
  callId?: string;
  questions: TukaQuestionItem[];
  createdAt?: string;
}

export interface TukaQuestionAnswer {
  questionId: string;
  question: string;
  selected: string[];
  customText?: string;
}

export interface TukaTargetTestResult {
  ok: boolean;
  mode?: string;
  version?: string;
  modelCount?: number;
  latencyMs?: number;
  error?: string;
}

export interface TukaFetchInit extends RequestInit {
  /** Optional timeout (ms) waiting for response headers; distinguishes timeout from caller abort. */
  timeoutMs?: number;
}

export class TukaTimeoutError extends Error {
  readonly timeoutMs: number;
  constructor(timeoutMs: number, message = "连接目标 Tuka 超时，请检查目标是否在线。") {
    super(message);
    this.name = "TukaTimeoutError";
    this.timeoutMs = timeoutMs;
  }
}

export function isAbortError(error: unknown): boolean {
  return (
    typeof error === "object" &&
    error !== null &&
    "name" in error &&
    (error as { name?: unknown }).name === "AbortError"
  );
}

export interface TukaHealthProbeResult {
  status: "online" | "offline" | "auth_error";
  capabilities?: TukaCapabilities | null;
  mode?: string;
  version?: string;
  latencyMs: number;
  httpStatus?: number;
  requiresLogin?: boolean;
  timedOut?: boolean;
  error: string | null;
}

export const DEFAULT_TUKA_PROBE_TIMEOUT_MS = 8_000;
export const DEFAULT_TUKA_REQUEST_TIMEOUT_MS = 20_000;

export interface ResolvedTukaAsset {
  kind: "media" | "external_proxy" | "workspace_file" | "inline_data";
  /** Direct URL usable in <img src> when needsAuthFetch is false. */
  directUrl?: string;
  /** Relative Tuka API path (e.g. "media/abc?w=960") for tukaFetch when needsAuthFetch is true. */
  proxyPath?: string;
  /** Relative Tuka API path for original unscaled asset (lightbox / download). */
  originalProxyPath?: string;
  /** Direct URL for original unscaled asset when needsAuthFetch is false. */
  originalDirectUrl?: string;
  needsAuthFetch: boolean;
  cacheKey: string;
  originalRaw: string;
}

const MAX_SOURCE_URL_LENGTH = 4096;
const DATA_IMAGE_RE = /^data:image\/(png|jpeg|jpg|webp|gif);base64,/i;
const SCHEME_RE = /^[a-zA-Z][a-zA-Z0-9+.-]*:/;
const WINDOWS_DRIVE_RE = /^[a-zA-Z]:[\\/]/;

export const TUKA_PROXY_TARGET_QUERY_PARAM = "_tuka_target";

function cleanTukaPath(path: string): string {
  let cleaned = path.trim().replace(/^\/+/, "");
  if (cleaned.startsWith("api/chat/")) {
    cleaned = cleaned.slice("api/chat/".length);
  }
  return cleaned;
}

function appendProxyTargetParam(url: string, targetId: string): string {
  const trimmedId = targetId.trim();
  if (!trimmedId) return url;
  const sep = url.includes("?") ? "&" : "?";
  return `${url}${sep}${TUKA_PROXY_TARGET_QUERY_PARAM}=${encodeURIComponent(trimmedId)}`;
}

export async function tukaFetch(
  target: TukaTarget,
  path: string,
  init: TukaFetchInit = {},
): Promise<Response> {
  const { timeoutMs, signal: externalSignal, cache, ...restInit } = init;
  const cleaned = cleanTukaPath(path);
  const mode = effectiveConnectionMode(target);
  const headers = new Headers(restInit.headers);
  // Default to "no-store" so concurrent GETs (e.g. health probes across targets)
  // never block behind Chromium's single-writer HTTP cache lock on /api/agent/tuka/*.
  const effectiveCache: RequestCache = cache ?? "no-store";

  let url: string;
  if (mode === "direct") {
    const base = normalizeTukaBaseUrl(target.baseUrl);
    if (!base) {
      throw new Error("Tuka 目标地址未配置");
    }
    url =
      cleaned === "healthz" || cleaned.startsWith("healthz?")
        ? `${base}/${cleaned}`
        : `${base}/api/chat/${cleaned}`;
    if (target.token) {
      headers.set("Authorization", `Bearer ${target.token}`);
    }
  } else {
    // Server-side proxy mode via /api/agent/tuka/*
    if (!target.isDefault) {
      headers.set("X-Tuka-Target-URL", normalizeTukaBaseUrl(target.baseUrl));
      if (target.token) {
        headers.set("X-Tuka-Target-Token", target.token);
      }
    }
    // Include target id in the proxy URL (stripped by tuka-proxy.ts before upstream forwarding)
    // so browsers/proxies never coalesce or lock requests belonging to different Tuka targets.
    url = appendProxyTargetParam(`/api/agent/tuka/${cleaned}`, target.id);
  }

  if (target.token.startsWith("t2.")) headers.set("X-Tuka-Client", "Web");
  const send = target.token.startsWith("t2.")
    ? (url: string, init: RequestInit) => relayFetch(target.baseUrl, url, init)
    : fetch;
  if (!timeoutMs || timeoutMs <= 0) {
    return send(url, {
      ...restInit,
      cache: effectiveCache,
      headers,
      signal: externalSignal,
    });
  }

  const controller = new AbortController();
  let timedOut = false;
  const onExternalAbort = () => {
    controller.abort(externalSignal?.reason);
  };
  if (externalSignal) {
    if (externalSignal.aborted) {
      controller.abort(externalSignal.reason);
    } else {
      externalSignal.addEventListener("abort", onExternalAbort, { once: true });
    }
  }
  const timer = globalThis.setTimeout(() => {
    timedOut = true;
    controller.abort(new TukaTimeoutError(timeoutMs));
  }, timeoutMs);

  try {
    return await send(url, {
      ...restInit,
      cache: effectiveCache,
      headers,
      signal: controller.signal,
    });
  } catch (error) {
    if (timedOut) {
      throw new TukaTimeoutError(timeoutMs);
    }
    throw error;
  } finally {
    globalThis.clearTimeout(timer);
    if (externalSignal) {
      externalSignal.removeEventListener("abort", onExternalAbort);
    }
  }
}

export async function probeTukaTarget(
  target: TukaTarget,
  options?: { signal?: AbortSignal; timeoutMs?: number },
): Promise<TukaHealthProbeResult> {
  const timeoutMs = options?.timeoutMs ?? DEFAULT_TUKA_PROBE_TIMEOUT_MS;
  const signal = options?.signal;
  const startedAt = Date.now();
  try {
    const capResp = await tukaFetch(target, "capabilities", {
      method: "GET",
      headers: { Accept: "application/json" },
      cache: "no-store",
      signal,
      timeoutMs,
    });
    const latencyMs = Math.max(0, Date.now() - startedAt);
    if (capResp.status === 401 || capResp.status === 403) {
      const errPayload = (await capResp.json().catch(() => null)) as {
        code?: unknown;
        error?: unknown;
        message?: unknown;
      } | null;
      const requiresLogin = errPayload?.code === "auth_required";
      const serverErr =
        (typeof errPayload?.error === "string" && errPayload.error.trim()) ||
        (typeof errPayload?.message === "string" && errPayload.message.trim()) ||
        "";
      return {
        status: "auth_error",
        latencyMs,
        httpStatus: capResp.status,
        requiresLogin,
        error: requiresLogin
          ? serverErr || "请先登录后再使用默认云端 Tuka。"
          : target.isDefault
            ? serverErr || "云端默认 Tuka 鉴权失败，请重新登录或检查服务端配置。"
            : target.token.startsWith("t2.")
              ? serverErr || "本设备授权已被目标端撤销，请编辑该目标并粘贴新配对码重新配对。"
              : serverErr || "目标 Tuka 鉴权失败，请检查 Token。",
      };
    }
    if (!capResp.ok) {
      const errPayload = (await capResp.json().catch(() => null)) as {
        error?: unknown;
        message?: unknown;
        code?: unknown;
      } | null;
      const serverErr =
        (typeof errPayload?.error === "string" && errPayload.error.trim()) ||
        (typeof errPayload?.message === "string" && errPayload.message.trim()) ||
        "";
      const timedOut = capResp.status === 504 || errPayload?.code === "upstream_timeout";
      return {
        status: "offline",
        latencyMs,
        httpStatus: capResp.status,
        timedOut,
        error:
          serverErr ||
          (timedOut
            ? "连接目标 Tuka 超时，请检查目标是否在线。"
            : `目标 Tuka 响应异常（HTTP ${capResp.status}）`),
      };
    }
    const cap = (await capResp.json().catch(() => null)) as TukaCapabilities | null;
    return {
      status: "online",
      capabilities: cap,
      mode: cap?.mode || "unknown",
      version: cap?.version || "dev",
      latencyMs,
      httpStatus: capResp.status,
      error: null,
    };
  } catch (error) {
    if (signal?.aborted && !(error instanceof TukaTimeoutError)) {
      throw error;
    }
    const latencyMs = Math.max(0, Date.now() - startedAt);
    const timedOut = error instanceof TukaTimeoutError;
    const rawMsg =
      error instanceof Error && error.message
        ? error.message
        : "无法连接到目标 Tuka 服务";
    const friendly =
      !timedOut && target.token.startsWith("t2.")
        ? rawMsg
        : !timedOut && effectiveConnectionMode(target) === "direct"
          ? `${rawMsg}（请确认本机/局域网 Tuka 已启动且允许当前源访问）`
          : rawMsg;
    return {
      status: "offline",
      latencyMs,
      timedOut,
      error: friendly,
    };
  }
}

export async function testTukaTarget(
  target: TukaTarget,
  signal?: AbortSignal,
): Promise<TukaTargetTestResult> {
  const startedAt = Date.now();
  const isRelayV2 = target.token.startsWith("t2.");
  try {
    if (!isRelayV2) {
      const healthResp = await tukaFetch(target, "healthz", {
        method: "GET",
        cache: "no-store",
        signal,
        timeoutMs: DEFAULT_TUKA_PROBE_TIMEOUT_MS,
      });
      if (!healthResp.ok) {
        return {
          ok: false,
          error: `健康检查失败（HTTP ${healthResp.status}）`,
        };
      }
    }

    const capResp = await tukaFetch(target, "capabilities", {
      method: "GET",
      headers: { Accept: "application/json" },
      cache: "no-store",
      signal,
      timeoutMs: DEFAULT_TUKA_PROBE_TIMEOUT_MS,
    });
    if (capResp.status === 401 || capResp.status === 403) {
      return {
        ok: false,
        error: isRelayV2
          ? "配对码已过期、已被使用或授权已撤销，请在目标端重新生成配对码"
          : "鉴权失败（Token 无效或未填写）",
      };
    }
    if (!capResp.ok) {
      return {
        ok: false,
        error: `连接失败（HTTP ${capResp.status}）`,
      };
    }
    const cap = (await capResp.json().catch(() => null)) as TukaCapabilities | null;

    let modelCount: number | undefined;
    try {
      const modelsResp = await tukaFetch(target, "models", {
        method: "GET",
        headers: { Accept: "application/json" },
        signal,
        timeoutMs: DEFAULT_TUKA_PROBE_TIMEOUT_MS,
      });
      if (modelsResp.ok) {
        const payload = (await modelsResp.json()) as { models?: unknown[] };
        if (Array.isArray(payload.models)) {
          modelCount = payload.models.length;
        }
      }
    } catch {
      // Optional model count check.
    }

    return {
      ok: true,
      mode: cap?.mode || "unknown",
      version: cap?.version || "dev",
      modelCount,
      latencyMs: Math.max(0, Date.now() - startedAt),
    };
  } catch (error) {
    const message =
      error instanceof Error && error.message
        ? error.message
        : "无法连接到目标 Tuka 服务";
    return {
      ok: false,
      error:
        !(error instanceof TukaTimeoutError) && effectiveConnectionMode(target) === "direct"
          ? `${message}（若目标为远程地址请切换为“服务端代理”，若为本机请确认 Tuka 已启动且允许当前源 CORS）`
          : message,
    };
  }
}

export type ImageDimension = { width: number; height: number };
export type ImageDimensionsMap = Record<string, ImageDimension>;
export const THUMBNAIL_MAX_BUCKET = 1024;

export function isImageWithinThumbnailBucket(
  dims?: ImageDimension | null,
  bucket = THUMBNAIL_MAX_BUCKET,
): boolean {
  return !!dims && dims.width > 0 && dims.height > 0 &&
    Math.max(dims.width, dims.height) <= bucket;
}

export function resolveTukaAsset(
  rawSource: string,
  target: TukaTarget,
  options?: { sessionId?: string | null; thumbnailWidth?: number },
): ResolvedTukaAsset | null {
  const trimmed = rawSource.trim();
  if (!trimmed) return null;

  if (DATA_IMAGE_RE.test(trimmed)) {
    return {
      kind: "inline_data",
      directUrl: trimmed,
      originalDirectUrl: trimmed,
      needsAuthFetch: false,
      cacheKey: `inline:${trimmed.length}:${trimmed.slice(0, 64)}`,
      originalRaw: trimmed,
    };
  }

  const mode = effectiveConnectionMode(target);
  const w =
    options?.thumbnailWidth && options.thumbnailWidth > 0
      ? Math.round(options.thumbnailWidth)
      : 0;
  const makeAsset = (
    kind: ResolvedTukaAsset["kind"],
    originalRelPath: string,
    scaledRelPath: string,
    cacheKey: string,
  ): ResolvedTukaAsset => {
    if (target.isDefault) {
      return {
        kind,
        directUrl: `/api/agent/tuka/${scaledRelPath}`,
        originalDirectUrl: `/api/agent/tuka/${originalRelPath}`,
        proxyPath: scaledRelPath,
        originalProxyPath: originalRelPath,
        needsAuthFetch: false,
        cacheKey,
        originalRaw: trimmed,
      };
    }
    if (mode === "direct" && !target.token.startsWith("t2.")) {
      const base = normalizeTukaBaseUrl(target.baseUrl);
      const appendToken = (rel: string) => {
        if (!target.token) return `${base}/api/chat/${rel}`;
        const sep = rel.includes("?") ? "&" : "?";
        return `${base}/api/chat/${rel}${sep}token=${encodeURIComponent(target.token)}`;
      };
      return {
        kind,
        directUrl: appendToken(scaledRelPath),
        originalDirectUrl: appendToken(originalRelPath),
        proxyPath: scaledRelPath,
        originalProxyPath: originalRelPath,
        needsAuthFetch: false,
        cacheKey,
        originalRaw: trimmed,
      };
    }
    // Custom target in proxy mode: fetch with custom headers into Blob URL so token never enters URLs/cookies.
    return {
      kind,
      proxyPath: scaledRelPath,
      originalProxyPath: originalRelPath,
      needsAuthFetch: true,
      cacheKey,
      originalRaw: trimmed,
    };
  };

  if (trimmed.startsWith("tuka-media://")) {
    const id = trimmed.slice("tuka-media://".length).replace(/^\/+|\/+$/g, "");
    if (!id) return null;
    const orig = `media/${encodeURIComponent(id)}`;
    const scaled = w > 0 ? `${orig}?w=${w}` : orig;
    return makeAsset("media", orig, scaled, `${target.id}:media:${id}:w${w}`);
  }

  if (trimmed.startsWith("/api/chat/media/")) {
    const cleanPath = trimmed.split("?")[0];
    const id = cleanPath.slice("/api/chat/media/".length).replace(/^\/+|\/+$/g, "");
    if (!id) return null;
    const orig = `media/${encodeURIComponent(id)}`;
    const scaled = w > 0 ? `${orig}?w=${w}` : orig;
    return makeAsset("media", orig, scaled, `${target.id}:media:${id}:w${w}`);
  }

  if (trimmed.startsWith("/api/agent/tuka/")) {
    const rel = trimmed.slice("/api/agent/tuka/".length);
    return makeAsset("media", rel, rel, `${target.id}:direct:${rel}`);
  }

  if (/^https?:\/\//i.test(trimmed)) {
    if (trimmed.length > MAX_SOURCE_URL_LENGTH) return null;
    const orig = `image_proxy?url=${encodeURIComponent(trimmed)}`;
    const scaled = w > 0 ? `${orig}&w=${w}` : orig;
    return makeAsset("external_proxy", orig, scaled, `${target.id}:proxy:${trimmed}:w${w}`);
  }

  if (
    SCHEME_RE.test(trimmed) &&
    !/^file:/i.test(trimmed) &&
    !WINDOWS_DRIVE_RE.test(trimmed)
  ) {
    return null;
  }

  let localPath = trimmed;
  if (!/^file:/i.test(localPath) && localPath.includes("%")) {
    try {
      localPath = decodeURIComponent(localPath);
    } catch {
      // Keep original literal path when `%` is not valid percent-encoding.
    }
  }
  const sessionQuery = options?.sessionId?.trim()
    ? `sessionId=${encodeURIComponent(options.sessionId.trim())}&`
    : "";
  const orig = `workspace/file?${sessionQuery}path=${encodeURIComponent(localPath)}`;
  const scaled = w > 0 ? `${orig}&w=${w}` : orig;
  return makeAsset(
    "workspace_file",
    orig,
    scaled,
    `${target.id}:ws:${options?.sessionId || ""}:${localPath}:w${w}`,
  );
}

// Bounded in-memory Blob URL cache for authenticated custom proxy images.
const MAX_BLOB_CACHE = 120;
const MAX_PREDECODE_CACHE = 24;
const blobUrlCache = new Map<string, string>();
const blobInFlight = new Map<string, Promise<string>>();
const predecodedImages = new Map<string, HTMLImageElement>();
const decodedImageUrls = new Set<string>();

function touchDecodedUrl(url: string): void {
  decodedImageUrls.delete(url);
  if (decodedImageUrls.size >= MAX_BLOB_CACHE) {
    const oldest = decodedImageUrls.values().next().value;
    if (oldest) decodedImageUrls.delete(oldest);
  }
  decodedImageUrls.add(url);
}

export function isImageUrlDecoded(url: string | null | undefined): boolean {
  return Boolean(url && decodedImageUrls.has(url));
}

export function markImageUrlDecoded(url: string): void {
  if (!url) return;
  touchDecodedUrl(url);
}

export function predecodeImageUrl(url: string | null | undefined): void {
  if (!url || typeof Image === "undefined") return;
  const existing = predecodedImages.get(url);
  if (existing) {
    predecodedImages.delete(url);
    predecodedImages.set(url, existing);
    if (existing.complete && existing.naturalWidth > 0 && !decodedImageUrls.has(url)) {
      if (typeof existing.decode === "function") {
        void existing.decode().then(
          () => touchDecodedUrl(url),
          () => touchDecodedUrl(url),
        );
      } else {
        touchDecodedUrl(url);
      }
    }
    return;
  }
  if (predecodedImages.size >= MAX_PREDECODE_CACHE) {
    const oldest = predecodedImages.keys().next().value;
    if (oldest) predecodedImages.delete(oldest);
  }
  const image = new Image();
  image.decoding = "async";
  image.referrerPolicy = "no-referrer";
  predecodedImages.set(url, image);
  const finishDecode = () => {
    if (typeof image.decode === "function") {
      void image.decode().then(
        () => touchDecodedUrl(url),
        () => touchDecodedUrl(url),
      );
    } else {
      touchDecodedUrl(url);
    }
  };
  image.onload = finishDecode;
  image.onerror = () => {
    if (predecodedImages.get(url) === image) {
      predecodedImages.delete(url);
    }
    decodedImageUrls.delete(url);
  };
  image.src = url;
  if (image.complete && image.naturalWidth > 0) {
    finishDecode();
  }
}

export function prewarmTukaImage(
  rawSource: string,
  target: TukaTarget | null,
  options?: { sessionId?: string | null; original?: boolean; thumbnailWidth?: number },
): void {
  if (!target || typeof Image === "undefined") return;
  const asset = resolveTukaAsset(rawSource, target, {
    sessionId: options?.sessionId,
    thumbnailWidth: options?.original ? undefined : (options?.thumbnailWidth ?? 960),
  });
  if (!asset) return;
  if (asset.kind === "inline_data") {
    predecodeImageUrl(asset.directUrl);
    return;
  }
  if (asset.needsAuthFetch && asset.proxyPath) {
    void loadTukaBlobUrl(target, asset.proxyPath, asset.cacheKey)
      .then((blobUrl) => predecodeImageUrl(blobUrl))
      .catch(() => {});
  } else if (asset.directUrl) {
    predecodeImageUrl(asset.directUrl);
  }
}

export function getCachedTukaBlobUrl(cacheKey: string): string | undefined {
  return blobUrlCache.get(cacheKey);
}

export async function loadTukaBlobUrl(
  target: TukaTarget,
  proxyPath: string,
  cacheKey: string,
): Promise<string> {
  const existing = blobUrlCache.get(cacheKey);
  if (existing) return existing;

  const inflight = blobInFlight.get(cacheKey);
  if (inflight) return inflight;

  const promise = (async () => {
    const response = await tukaFetch(target, proxyPath, { method: "GET", cache: "default" });
    if (!response.ok) {
      throw new Error(`加载资源失败（HTTP ${response.status}）`);
    }
    const blob = await response.blob();
    const url = URL.createObjectURL(blob);
    if (blobUrlCache.size >= MAX_BLOB_CACHE) {
      const oldestKey = blobUrlCache.keys().next().value;
      if (oldestKey) {
        const oldUrl = blobUrlCache.get(oldestKey);
        blobUrlCache.delete(oldestKey);
        if (oldUrl) URL.revokeObjectURL(oldUrl);
      }
    }
    blobUrlCache.set(cacheKey, url);
    return url;
  })().finally(() => {
    blobInFlight.delete(cacheKey);
  });

  blobInFlight.set(cacheKey, promise);
  return promise;
}

export async function downloadTukaAttachment(
  target: TukaTarget,
  rawUrl: string,
  filename: string,
  sessionId?: string | null,
): Promise<void> {
  const resolved = resolveTukaAsset(rawUrl, target, { sessionId });
  if (!resolved) {
    throw new Error("附件地址无效");
  }
  const relPath = resolved.originalProxyPath;
  if (!relPath) {
    if (resolved.originalDirectUrl) {
      window.open(resolved.originalDirectUrl, "_blank", "noopener,noreferrer");
      return;
    }
    throw new Error("不支持打开该附件");
  }
  const response = await tukaFetch(target, relPath, { method: "GET" });
  if (!response.ok) {
    throw new Error(`下载附件失败（HTTP ${response.status}）`);
  }
  const blob = await response.blob();
  const blobUrl = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = blobUrl;
  link.download = filename || "attachment";
  link.target = "_blank";
  link.rel = "noopener noreferrer";
  document.body.appendChild(link);
  link.click();
  document.body.removeChild(link);
  window.setTimeout(() => URL.revokeObjectURL(blobUrl), 60_000);
}

export function normalizePendingQuestion(value: unknown): TukaPendingQuestion | null {
  if (!value || typeof value !== "object") return null;
  const record = value as Record<string, unknown>;
  // Global SSE wraps the pending question as { sessionId, requestId, question }.
  // Desktop/Android already read payload.question; unwrap here so every web
  // caller (live events, session detail, GET /questions) accepts both shapes.
  if (!Array.isArray(record.questions)) {
    const nested = record.question ?? record.pendingQuestion;
    if (nested && typeof nested === "object") {
      const fromNested = normalizePendingQuestion(nested);
      if (fromNested) return fromNested;
    }
  }
  const requestId =
    typeof record.requestId === "string"
      ? record.requestId.trim()
      : typeof record.request_id === "string"
        ? record.request_id.trim()
        : "";
  const sessionId =
    typeof record.sessionId === "string"
      ? record.sessionId.trim()
      : typeof record.session_id === "string"
        ? record.session_id.trim()
        : "";
  if (!requestId || !sessionId) return null;
  const rawQuestions = Array.isArray(record.questions) ? record.questions : [];
  const questions: TukaQuestionItem[] = rawQuestions.flatMap((entry, index) => {
    if (!entry || typeof entry !== "object") return [];
    const q = entry as Record<string, unknown>;
    const text = typeof q.question === "string" ? q.question.trim() : "";
    if (!text) return [];
    const id =
      typeof q.id === "string" && q.id.trim() ? q.id.trim() : `q-${index}`;
    const rawOptions = Array.isArray(q.options) ? q.options : [];
    const options: TukaQuestionOption[] = rawOptions.flatMap((opt) => {
      if (typeof opt === "string" && opt.trim()) {
        return [{ label: opt.trim() }];
      }
      if (!opt || typeof opt !== "object") return [];
      const o = opt as Record<string, unknown>;
      const label = typeof o.label === "string" ? o.label.trim() : "";
      if (!label) return [];
      const description =
        typeof o.description === "string" && o.description.trim()
          ? o.description.trim()
          : undefined;
      return [{ label, description }];
    });
    return [
      {
        id,
        header:
          typeof q.header === "string" && q.header.trim()
            ? q.header.trim()
            : undefined,
        question: text,
        options,
        multiSelect: q.multiSelect === true || q.multi_select === true,
        placeholder:
          typeof q.placeholder === "string" && q.placeholder.trim()
            ? q.placeholder.trim()
            : undefined,
      },
    ];
  });
  if (questions.length === 0) return null;
  return {
    requestId,
    sessionId,
    invocationId:
      typeof record.invocationId === "string" ? record.invocationId : undefined,
    callId: typeof record.callId === "string" ? record.callId : undefined,
    questions,
    createdAt:
      typeof record.createdAt === "string" ? record.createdAt : undefined,
  };
}

export interface TukaGlobalEvent {
  type: string;
  payload: unknown;
}

export async function subscribeTukaGlobalEvents(
  target: TukaTarget,
  onEvent: (event: TukaGlobalEvent) => void,
  signal: AbortSignal,
  options?: {
    onOpen?: () => void;
    connectTimeoutMs?: number;
    idleTimeoutMs?: number;
  },
): Promise<void> {
  const response = await tukaFetch(target, "events", {
    method: "GET",
    headers: { Accept: "text/event-stream" },
    signal,
    timeoutMs: options?.connectTimeoutMs ?? 15_000,
  });
  if (!response.ok || !response.body) {
    const err = new Error(`events stream HTTP ${response.status}`) as Error & {
      status?: number;
    };
    err.status = response.status;
    throw err;
  }
  options?.onOpen?.();
  const reader = response.body.getReader();
  const decoder = new TextDecoder();
  // 服务端每 25s 发送 `: ping` 保活；默认超过 55s 无任何字节即判定半开连接已失效。
  const idleTimeoutMs = options?.idleTimeoutMs ?? 55_000;
  let buffer = "";
  let eventType = "message";
  let dataLines: string[] = [];

  const flush = () => {
    if (dataLines.length === 0) return;
    const raw = dataLines.join("\n").trim();
    const type = eventType;
    eventType = "message";
    dataLines = [];
    if (!raw || raw === "[DONE]") return;
    try {
      const parsed = JSON.parse(raw) as unknown;
      if (parsed && typeof parsed === "object" && "type" in parsed) {
        const rec = parsed as { type?: unknown; payload?: unknown };
        onEvent({
          type: typeof rec.type === "string" ? rec.type : type,
          payload: "payload" in rec ? rec.payload : parsed,
        });
      } else {
        onEvent({ type, payload: parsed });
      }
    } catch {
      // Ignore malformed keepalive frames.
    }
  };

  const readChunkWithIdleTimeout = async () => {
    if (!(idleTimeoutMs > 0)) {
      return reader.read();
    }
    let timerId: ReturnType<typeof setTimeout> | null = null;
    let timedOut = false;
    try {
      const result = await Promise.race([
        reader.read(),
        new Promise<never>((_, reject) => {
          timerId = setTimeout(() => {
            timedOut = true;
            reject(new TukaTimeoutError(idleTimeoutMs));
            void reader.cancel().catch(() => {});
          }, idleTimeoutMs);
        }),
      ]);
      if (timedOut) {
        throw new TukaTimeoutError(idleTimeoutMs);
      }
      return result;
    } finally {
      if (timerId !== null) {
        clearTimeout(timerId);
      }
    }
  };

  try {
    while (!signal.aborted) {
      const { done, value } = await readChunkWithIdleTimeout();
      if (done) break;
      buffer += decoder.decode(value, { stream: true });
      let newlineIndex = buffer.indexOf("\n");
      while (newlineIndex >= 0) {
        const line = buffer.slice(0, newlineIndex).replace(/\r$/, "");
        buffer = buffer.slice(newlineIndex + 1);
        if (line === "") {
          flush();
        } else if (line.startsWith("event:")) {
          eventType = line.slice(6).trim() || "message";
        } else if (line.startsWith("data:")) {
          dataLines.push(line.slice(5).trimStart());
        }
        newlineIndex = buffer.indexOf("\n");
      }
    }
  } finally {
    try {
      reader.releaseLock();
    } catch {
      // Ignore if already cancelled or released.
    }
  }
  flush();
}
