import { getSession } from "~/lib/sessions.server";

const DEFAULT_TUKA_AGENT_URL = "http://127.0.0.1:8080";

export interface TukaFetchResult {
  response: Response;
}

export type BoundedJsonResult =
  | { ok: true; value: unknown }
  | { ok: false; response: Response };

export async function readBoundedJson(
  request: Request,
  maxBytes: number,
): Promise<BoundedJsonResult> {
  const contentLength = request.headers.get("Content-Length");
  if (contentLength) {
    const declaredBytes = Number(contentLength);
    if (Number.isFinite(declaredBytes) && declaredBytes > maxBytes) {
      return {
        ok: false,
        response: Response.json(
          { ok: false, error: "请求内容过大。" },
          { status: 413 },
        ),
      };
    }
  }

  if (!request.body) {
    return {
      ok: false,
      response: Response.json(
        { ok: false, error: "请求内容必须是 JSON。" },
        { status: 400 },
      ),
    };
  }

  const reader = request.body.getReader();
  const chunks: Uint8Array[] = [];
  let receivedBytes = 0;

  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      receivedBytes += value.byteLength;
      if (receivedBytes > maxBytes) {
        void reader.cancel().catch(() => undefined);
        return {
          ok: false,
          response: Response.json(
            { ok: false, error: "请求内容过大。" },
            { status: 413 },
          ),
        };
      }
      chunks.push(value);
    }

    const bytes = new Uint8Array(receivedBytes);
    let offset = 0;
    for (const chunk of chunks) {
      bytes.set(chunk, offset);
      offset += chunk.byteLength;
    }
    const text = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
    return { ok: true, value: JSON.parse(text) as unknown };
  } catch (error) {
    if (request.signal.aborted) throw error;
    return {
      ok: false,
      response: Response.json(
        { ok: false, error: "请求内容必须是有效的 JSON。" },
        { status: 400 },
      ),
    };
  }
}

export async function getAuthenticatedAgentUserId(
  request: Request,
): Promise<string | null> {
  const cookieHeader = request.headers.get("Cookie");
  const session = await getSession(cookieHeader);
  const authenticatedUserId = session.get("userId");

  if (
    typeof authenticatedUserId === "string" &&
    authenticatedUserId.trim().length > 0
  ) {
    return authenticatedUserId.trim();
  }

  return null;
}

export function agentUnauthorizedResponse(): Response {
  return Response.json(
    { ok: false, code: "auth_required", error: "请先登录后再使用 AI 助手。" },
    { status: 401, headers: { "Cache-Control": "no-store" } },
  );
}

function buildTukaUrl(path: string): URL {
  const configuredBaseUrl =
    process.env.TUKE_AGENT_URL?.trim() || DEFAULT_TUKA_AGENT_URL;
  const baseUrl = new URL(configuredBaseUrl);
  return new URL(path.startsWith("/") ? path : `/${path}`, baseUrl.origin);
}

function getTukaInternalApiKey(): string {
  const apiKey = process.env.TUKE_INTERNAL_API_KEY?.trim();
  if (!apiKey) {
    throw new Error("TUKE_INTERNAL_API_KEY is required");
  }
  return apiKey;
}

export interface TukaModelInfo {
  name: string;
  supportsImages: boolean;
  supportsFiles: boolean;
}

export interface TukaModelCatalog {
  defaultModel: string;
  models: TukaModelInfo[];
}

const MODEL_CATALOG_TTL_MS = 60_000;
// Degraded catalog when Tuka has never answered: DeepSeek is Tuka's own
// baseline default, so a chat attempt still targets a plausible provider.
const FALLBACK_MODEL_CATALOG: TukaModelCatalog = {
  defaultModel: "deepseek",
  models: [{ name: "deepseek", supportsImages: true, supportsFiles: false }],
};

let modelCatalogCache: { value: TukaModelCatalog; fetchedAt: number } | null =
  null;

// fetchTukaModelCatalog is the single source of the model list: tuka reports
// which providers its process actually assembled. The result is cached
// briefly because the catalog only changes on tuka redeploys.
export async function fetchTukaModelCatalog(): Promise<TukaModelCatalog> {
  const now = Date.now();
  if (modelCatalogCache && now - modelCatalogCache.fetchedAt < MODEL_CATALOG_TTL_MS) {
    return modelCatalogCache.value;
  }
  try {
    const response = await fetch(buildTukaUrl("/api/chat/models"), {
      headers: {
        Authorization: `Bearer ${getTukaInternalApiKey()}`,
        Accept: "application/json",
      },
    });
    if (!response.ok) {
      throw new Error(`tuka models responded ${response.status}`);
    }
    const payload = (await response.json()) as {
      defaultModel?: unknown;
      models?: unknown;
    };
    const models: TukaModelInfo[] = Array.isArray(payload.models)
      ? payload.models.flatMap((entry) => {
          if (!entry || typeof entry !== "object") return [];
          const record = entry as Record<string, unknown>;
          const name =
            typeof record.name === "string" ? record.name.trim() : "";
          if (!name) return [];
          return [
            {
              name,
              supportsImages: record.supportsImages === true,
              supportsFiles: record.supportsFiles === true,
            },
          ];
        })
      : [];
    if (models.length === 0) {
      throw new Error("tuka model catalog is empty");
    }
    const defaultModel =
      typeof payload.defaultModel === "string" &&
      models.some((model) => model.name === payload.defaultModel)
        ? payload.defaultModel
        : models[0].name;
    const value: TukaModelCatalog = { defaultModel, models };
    modelCatalogCache = { value, fetchedAt: now };
    return value;
  } catch (error) {
    console.error("Failed to load tuka model catalog:", error);
    return modelCatalogCache?.value ?? FALLBACK_MODEL_CATALOG;
  }
}

export async function fetchFromTuka(
  request: Request,
  userId: string,
  path: string,
  init: RequestInit = {},
): Promise<TukaFetchResult> {
  const headers = new Headers(init.headers);

  // Always replace caller-supplied authorization with the server-only
  // credential used between this BFF and tuka.
  headers.set("Authorization", `Bearer ${getTukaInternalApiKey()}`);
  headers.set("X-Tuke-User-ID", userId);
  if (!headers.has("Accept")) {
    headers.set("Accept", "application/json");
  }

  const response = await fetch(buildTukaUrl(path), {
    ...init,
    headers,
    signal: request.signal,
  });

  return { response };
}

// fetchSharedSessionFromTuka reads a publicly shared conversation. The share
// token itself is the capability, so no user identity header is attached —
// only the server-to-server credential.
export async function fetchSharedSessionFromTuka(
  request: Request,
  token: string,
): Promise<TukaFetchResult> {
  const response = await fetch(
    buildTukaUrl(`/api/chat/shares/${encodeURIComponent(token)}`),
    {
      headers: {
        Authorization: `Bearer ${getTukaInternalApiKey()}`,
        Accept: "application/json",
      },
      signal: request.signal,
    },
  );
  return { response };
}

// fetchSharedImageFromTuka proxies an external Markdown image for the public
// share page. tuka checks that the share token is still live.
export async function fetchSharedImageFromTuka(
  request: Request,
  token: string,
  imageUrl: string,
): Promise<TukaFetchResult> {
  const response = await fetch(
    buildTukaUrl(
      `/api/chat/shares/${encodeURIComponent(token)}/image_proxy?url=${encodeURIComponent(imageUrl)}`,
    ),
    {
      headers: {
        Authorization: `Bearer ${getTukaInternalApiKey()}`,
        Accept: "image/*",
      },
      signal: request.signal,
    },
  );
  return { response };
}

// forwardTukaImageResponse keeps tuka's cache policy for proxied image bytes;
// errors stay uncached so a transient origin failure can be retried.
export function forwardTukaImageResponse(upstream: Response): Response {
  const headers: Record<string, string> = {};
  for (const name of ["Cache-Control", "Content-Security-Policy"]) {
    const value = upstream.headers.get(name);
    if (upstream.ok && value) headers[name] = value;
  }
  headers["X-Content-Type-Options"] = "nosniff";
  return forwardTukaResponse(upstream, headers);
}

export function forwardTukaResponse(
  upstream: Response,
  overrides?: HeadersInit,
): Response {
  const headers = new Headers(overrides);
  const contentType = upstream.headers.get("Content-Type");

  if (contentType && !headers.has("Content-Type")) {
    headers.set("Content-Type", contentType);
  }
  if (!headers.has("Cache-Control")) {
    headers.set("Cache-Control", "no-store");
  }

  return new Response(upstream.body, {
    status: upstream.status,
    statusText: upstream.statusText,
    headers,
  });
}

export function makeAbortSafeStream(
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

export function tukaUnavailableResponse(error: unknown): Response {
  console.error("Tuka agent request failed:", error);
  return Response.json(
    {
      ok: false,
      error: "AI 服务暂时不可用，请稍后重试。",
    },
    {
      status: 502,
      headers: { "Cache-Control": "no-store" },
    },
  );
}
