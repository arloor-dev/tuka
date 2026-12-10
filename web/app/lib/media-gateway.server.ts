const MAX_GATEWAY_RESPONSE_BYTES = 64 * 1024;

export interface GatewayUploadResponse {
  sha256: string;
  url: string;
  contentType: string;
  size: number;
  deduplicated: boolean;
	expiresAt: string;
}

export function validateStableMediaURL(raw: string): string {
  const stableURL = new URL(raw);
  if (
    stableURL.protocol !== "https:" ||
    stableURL.username ||
    stableURL.password ||
    !/\/v1\/media\/[A-Za-z0-9_-]{43}$/.test(stableURL.pathname) ||
    stableURL.search ||
    stableURL.hash
  ) {
    throw new Error("invalid stable media URL");
  }
  return stableURL.toString();
}

function gatewayBaseURL(): URL {
  return httpsOrigin("MEDIA_GATEWAY_URL");
}

function httpsOrigin(name: string): URL {
  const configured = process.env[name]?.trim();
  if (!configured) throw new Error(`${name} is required`);
  const value = new URL(configured);
  if (value.protocol !== "https:") {
    throw new Error(`${name} must use HTTPS`);
  }
  return new URL(`${value.origin}/`);
}

function gatewaySecret(): string {
  const value = process.env.MEDIA_GATEWAY_SECRET?.trim();
  if (!value || value.length < 32) {
    throw new Error("MEDIA_GATEWAY_SECRET must contain at least 32 characters");
  }
  return value;
}

export async function uploadAgentMedia(
  media: { name: string; mimeType: string; bytes: Uint8Array },
  signal: AbortSignal
): Promise<GatewayUploadResponse> {
  const baseURL = gatewayBaseURL();
  const body = new FormData();
  body.append(
    "file",
    new Blob([Buffer.from(media.bytes)], { type: media.mimeType }),
    media.name
  );
  const response = await fetch(new URL("v1/media", baseURL), {
    method: "POST",
    headers: { Authorization: `Bearer ${gatewaySecret()}` },
    body,
    signal,
  });
  const text = await response.text();
  if (new TextEncoder().encode(text).byteLength > MAX_GATEWAY_RESPONSE_BYTES) {
    throw new Error("media gateway returned an oversized response");
  }
  if (!response.ok) {
    throw new Error(`media gateway upload failed (${response.status})`);
  }
  const value = JSON.parse(text) as Partial<GatewayUploadResponse>;
  if (
    typeof value.sha256 !== "string" ||
    !/^[a-f0-9]{64}$/.test(value.sha256) ||
    typeof value.url !== "string" ||
    typeof value.contentType !== "string" ||
    typeof value.size !== "number" ||
    typeof value.deduplicated !== "boolean" ||
    typeof value.expiresAt !== "string" ||
    !Number.isFinite(Date.parse(value.expiresAt))
  ) {
    throw new Error("media gateway returned an invalid response");
  }
  validateStableMediaURL(value.url);
  return value as GatewayUploadResponse;
}
