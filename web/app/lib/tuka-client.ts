import {
  effectiveConnectionMode,
  normalizeTukaBaseUrl,
  type TukaTarget,
} from "~/lib/tuka-targets";

export interface TukaModelInfo {
  name: string;
  supportsImages: boolean;
  supportsFiles: boolean;
}

export interface TukaModelCatalog {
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
  error?: string;
}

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

function cleanTukaPath(path: string): string {
  let cleaned = path.trim().replace(/^\/+/, "");
  if (cleaned.startsWith("api/chat/")) {
    cleaned = cleaned.slice("api/chat/".length);
  }
  return cleaned;
}

export function tukaFetch(
  target: TukaTarget,
  path: string,
  init: RequestInit = {},
): Promise<Response> {
  const cleaned = cleanTukaPath(path);
  const mode = effectiveConnectionMode(target);
  const headers = new Headers(init.headers);

  if (mode === "direct") {
    const base = normalizeTukaBaseUrl(target.baseUrl);
    if (!base) {
      return Promise.reject(new Error("Tuka 目标地址未配置"));
    }
    const url =
      cleaned === "healthz" || cleaned.startsWith("healthz?")
        ? `${base}/${cleaned}`
        : `${base}/api/chat/${cleaned}`;
    if (target.token) {
      headers.set("Authorization", `Bearer ${target.token}`);
    }
    return fetch(url, { ...init, headers });
  }

  // Server-side proxy mode via /api/agent/tuka/*
  if (!target.isDefault) {
    headers.set("X-Tuka-Target-URL", normalizeTukaBaseUrl(target.baseUrl));
    if (target.token) {
      headers.set("X-Tuka-Target-Token", target.token);
    }
  }
  return fetch(`/api/agent/tuka/${cleaned}`, { ...init, headers });
}

export async function testTukaTarget(
  target: TukaTarget,
  signal?: AbortSignal,
): Promise<TukaTargetTestResult> {
  try {
    const healthResp = await tukaFetch(target, "healthz", {
      method: "GET",
      signal,
    });
    if (!healthResp.ok) {
      return {
        ok: false,
        error: `健康检查失败（HTTP ${healthResp.status}）`,
      };
    }

    const capResp = await tukaFetch(target, "capabilities", {
      method: "GET",
      headers: { Accept: "application/json" },
      signal,
    });
    if (capResp.status === 401 || capResp.status === 403) {
      return {
        ok: false,
        error: "鉴权失败（Token 无效或未填写）",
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
    };
  } catch (error) {
    const message =
      error instanceof Error && error.message
        ? error.message
        : "无法连接到目标 Tuka 服务";
    return {
      ok: false,
      error:
        effectiveConnectionMode(target) === "direct"
          ? `${message}（若目标为远程地址请切换为“服务端代理”，若为本机请确认 Tuka 已启动且允许当前源 CORS）`
          : message,
    };
  }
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
    if (mode === "direct") {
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
    const rel = `image_proxy?url=${encodeURIComponent(trimmed)}`;
    return makeAsset("external_proxy", rel, rel, `${target.id}:proxy:${trimmed}`);
  }

  if (
    SCHEME_RE.test(trimmed) &&
    !/^file:/i.test(trimmed) &&
    !WINDOWS_DRIVE_RE.test(trimmed)
  ) {
    return null;
  }

  const sessionQuery = options?.sessionId?.trim()
    ? `sessionId=${encodeURIComponent(options.sessionId.trim())}&`
    : "";
  const orig = `workspace/file?${sessionQuery}path=${encodeURIComponent(trimmed)}`;
  const scaled = w > 0 ? `${orig}&w=${w}` : orig;
  return makeAsset(
    "workspace_file",
    orig,
    scaled,
    `${target.id}:ws:${options?.sessionId || ""}:${trimmed}:w${w}`,
  );
}

// Bounded in-memory Blob URL cache for authenticated custom proxy images.
const MAX_BLOB_CACHE = 120;
const blobUrlCache = new Map<string, string>();
const blobInFlight = new Map<string, Promise<string>>();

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
    const response = await tukaFetch(target, proxyPath, { method: "GET" });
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
): Promise<void> {
  const response = await tukaFetch(target, "events", {
    method: "GET",
    headers: { Accept: "text/event-stream" },
    signal,
  });
  if (!response.ok || !response.body) {
    throw new Error(`events stream HTTP ${response.status}`);
  }
  const reader = response.body.getReader();
  const decoder = new TextDecoder();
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

  while (!signal.aborted) {
    const { done, value } = await reader.read();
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
  flush();
}
