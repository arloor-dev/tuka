import { useEffect, useMemo, useState } from "react";

import {
  getCachedTukaBlobUrl,
  loadTukaBlobUrl,
  resolveTukaAsset,
} from "~/lib/tuka-client";
import type { TukaTarget } from "~/lib/tuka-targets";

export function useResolvedTukaImageSrc(
  rawSource: string | undefined,
  target: TukaTarget | null,
  options?: { sessionId?: string | null; thumbnailWidth?: number; original?: boolean },
): { src: string | null; loading: boolean; error: boolean } {
  const asset = useMemo(() => {
    if (!rawSource || !target) return null;
    return resolveTukaAsset(rawSource, target, {
      sessionId: options?.sessionId,
      thumbnailWidth: options?.original ? undefined : options?.thumbnailWidth,
    });
  }, [rawSource, target, options?.sessionId, options?.thumbnailWidth, options?.original]);

  const targetPath = options?.original
    ? asset?.originalProxyPath ?? asset?.proxyPath
    : asset?.proxyPath;
  const directSrc = options?.original
    ? asset?.originalDirectUrl ?? asset?.directUrl ?? null
    : asset?.directUrl ?? null;
  const cacheKey = asset
    ? `${asset.cacheKey}${options?.original ? ":orig" : ""}`
    : "";

  const [blobSrc, setBlobSrc] = useState<string | null>(() =>
    asset?.needsAuthFetch && cacheKey ? getCachedTukaBlobUrl(cacheKey) ?? null : null,
  );
  const [loading, setLoading] = useState<boolean>(
    Boolean(asset?.needsAuthFetch && !blobSrc),
  );
  const [error, setError] = useState(false);

  useEffect(() => {
    setError(false);
    if (!asset || !target) {
      setBlobSrc(null);
      setLoading(false);
      return;
    }
    if (!asset.needsAuthFetch) {
      setBlobSrc(null);
      setLoading(false);
      return;
    }
    if (!targetPath) {
      setBlobSrc(null);
      setLoading(false);
      setError(true);
      return;
    }
    const cached = getCachedTukaBlobUrl(cacheKey);
    if (cached) {
      setBlobSrc(cached);
      setLoading(false);
      return;
    }
    let cancelled = false;
    setLoading(true);
    loadTukaBlobUrl(target, targetPath, cacheKey)
      .then((url) => {
        if (!cancelled) {
          setBlobSrc(url);
          setLoading(false);
        }
      })
      .catch(() => {
        if (!cancelled) {
          setError(true);
          setLoading(false);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [asset, target, targetPath, cacheKey]);

  if (!rawSource) return { src: null, loading: false, error: false };
  if (!target) return { src: rawSource, loading: false, error: false };
  if (!asset) return { src: null, loading: false, error: true };
  if (asset.needsAuthFetch) {
    return { src: blobSrc, loading, error };
  }
  return { src: directSrc, loading: false, error: false };
}

interface TukaAssetImageProps
  extends Omit<React.ImgHTMLAttributes<HTMLImageElement>, "src"> {
  rawSource: string;
  target: TukaTarget | null;
  sessionId?: string | null;
  thumbnailWidth?: number;
  original?: boolean;
  onLoadFailed?: () => void;
}

export function TukaAssetImage({
  rawSource,
  target,
  sessionId,
  thumbnailWidth,
  original,
  onLoadFailed,
  onError,
  alt,
  ...rest
}: TukaAssetImageProps) {
  const { src, error } = useResolvedTukaImageSrc(rawSource, target, {
    sessionId,
    thumbnailWidth,
    original,
  });

  useEffect(() => {
    if (error) {
      onLoadFailed?.();
    }
  }, [error, onLoadFailed]);

  if (!src) {
    return null;
  }

  return (
    <img
      {...rest}
      src={src}
      alt={alt}
      onError={(event) => {
        onLoadFailed?.();
        onError?.(event);
      }}
    />
  );
}
