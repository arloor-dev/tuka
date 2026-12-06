// External images in agent answers are never loaded from their origin
// directly; the browser fetches them through tuke's image proxy instead.
export const MAX_PROXIED_IMAGE_URL_LENGTH = 4096;

export type ImageProxyUrlBuilder = (source: string) => string | null;

function proxiedImageSource(source: string | undefined): string | null {
  const trimmed = source?.trim() ?? "";
  if (!/^https?:\/\//i.test(trimmed) || trimmed.length > MAX_PROXIED_IMAGE_URL_LENGTH) {
    return null;
  }
  return trimmed;
}

export const agentImageProxyUrl: ImageProxyUrlBuilder = (source) => {
  const target = proxiedImageSource(source);
  return target ? `/api/agent/image_proxy?url=${encodeURIComponent(target)}` : null;
};

export function sharedImageProxyUrl(token: string): ImageProxyUrlBuilder {
  return (source) => {
    const target = proxiedImageSource(source);
    return target
      ? `/api/agent/shares/${encodeURIComponent(token)}/image_proxy?url=${encodeURIComponent(target)}`
      : null;
  };
}
