import { useCallback, useEffect, useRef, useState } from "react";

import {
  DEFAULT_TUKA_PROBE_TIMEOUT_MS,
  TukaTimeoutError,
  isAbortError,
  probeTukaTarget,
  type TukaCapabilities,
  type TukaHealthProbeResult,
} from "~/lib/tuka-client";
import { effectiveConnectionMode, type TukaTarget } from "~/lib/tuka-targets";

export type TukaTargetHealthStatus =
  | "unknown"
  | "checking"
  | "online"
  | "offline"
  | "auth_error";

export interface TukaTargetHealthEntry {
  targetId: string;
  targetKey: string;
  status: TukaTargetHealthStatus;
  error: string | null;
  requiresLogin?: boolean;
  capabilities?: TukaCapabilities | null;
  mode?: string;
  version?: string;
  latencyMs?: number;
  checkedAt: number | null;
  consecutiveFailures: number;
}

const HEALTH_CHANGE_EVENT = "tuka-target-health-changed";
const DEFAULT_MODEL_STORAGE_KEY = "tuka_web_default_models_v1";
const DEFAULT_MODEL_CHANGE_EVENT = "tuka-target-default-model-changed";
const healthCache = new Map<string, TukaTargetHealthEntry>();
const defaultModelCache = new Map<string, string>();

export function getTukaTargetKey(target: TukaTarget): string {
  return `${target.id}|${target.baseUrl}|${target.token}|${target.connectionMode}`;
}

function readStoredDefaultModels(): Record<string, string> {
  if (typeof window === "undefined") return {};
  try {
    const raw = window.localStorage.getItem(DEFAULT_MODEL_STORAGE_KEY);
    if (!raw) return {};
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      return {};
    }
    const out: Record<string, string> = {};
    for (const [k, v] of Object.entries(parsed as Record<string, unknown>)) {
      if (typeof v === "string" && v.trim()) {
        out[k] = v.trim().toLowerCase();
      }
    }
    return out;
  } catch {
    return {};
  }
}

export function getCachedTargetDefaultModel(target: TukaTarget): string | null {
  const key = getTukaTargetKey(target);
  const inMem = defaultModelCache.get(key);
  if (inMem) return inMem;
  const stored = readStoredDefaultModels()[key];
  if (stored) {
    defaultModelCache.set(key, stored);
    return stored;
  }
  return null;
}

export function recordTargetDefaultModel(
  target: TukaTarget,
  defaultModel: string,
  options?: { notify?: boolean },
): void {
  const normalized = defaultModel.trim().toLowerCase();
  if (!normalized) return;
  const key = getTukaTargetKey(target);
  const prev = defaultModelCache.get(key);
  defaultModelCache.set(key, normalized);
  if (typeof window !== "undefined") {
    try {
      const current = readStoredDefaultModels();
      if (current[key] !== normalized) {
        current[key] = normalized;
        window.localStorage.setItem(
          DEFAULT_MODEL_STORAGE_KEY,
          JSON.stringify(current),
        );
      }
    } catch {
      // Ignore storage errors in privacy mode.
    }
    if (options?.notify !== false || prev !== normalized) {
      if (options?.notify !== false) {
        window.dispatchEvent(
          new CustomEvent<{ targetKey: string; defaultModel: string }>(
            DEFAULT_MODEL_CHANGE_EVENT,
            { detail: { targetKey: key, defaultModel: normalized } },
          ),
        );
      }
    }
  }
}

export function subscribeTargetDefaultModelChange(
  onChange: (targetKey: string, defaultModel: string) => void,
): () => void {
  if (typeof window === "undefined") return () => {};
  const onCustom = (event: Event) => {
    const detail = (
      event as CustomEvent<{ targetKey?: string; defaultModel?: string }>
    ).detail;
    if (detail?.targetKey && detail?.defaultModel) {
      defaultModelCache.set(detail.targetKey, detail.defaultModel);
      onChange(detail.targetKey, detail.defaultModel);
    }
  };
  const onStorage = (event: StorageEvent) => {
    if (event.key !== DEFAULT_MODEL_STORAGE_KEY) return;
    const nextMap = readStoredDefaultModels();
    for (const [k, v] of Object.entries(nextMap)) {
      if (defaultModelCache.get(k) !== v) {
        defaultModelCache.set(k, v);
        onChange(k, v);
      }
    }
  };
  window.addEventListener(DEFAULT_MODEL_CHANGE_EVENT, onCustom);
  window.addEventListener("storage", onStorage);
  return () => {
    window.removeEventListener(DEFAULT_MODEL_CHANGE_EVENT, onCustom);
    window.removeEventListener("storage", onStorage);
  };
}

export function computeHealthRetryDelayMs(consecutiveFailures: number): number {
  const clamped = Math.max(1, Math.min(consecutiveFailures, 4));
  const schedule = [5_000, 10_000, 20_000, 30_000];
  return schedule[clamped - 1] ?? 30_000;
}

export function computeSessionRetryDelayMs(attempt: number): number {
  const schedule = [1_200, 2_800];
  return schedule[attempt] ?? 0;
}

export const MAX_AUTO_SESSION_RETRIES = 2;
export const ONLINE_HEALTH_CHECK_INTERVAL_MS = 20_000;
export const FOREGROUND_HEALTH_RECHECK_MIN_AGE_MS = 5_000;
export const GLOBAL_SSE_IDLE_TIMEOUT_MS = 55_000;

export function shouldRefreshOnlineHealth(
  lastCheckedAt: number | null | undefined,
  nowMs = Date.now(),
  minAgeMs = FOREGROUND_HEALTH_RECHECK_MIN_AGE_MS,
): boolean {
  if (typeof lastCheckedAt !== "number" || !Number.isFinite(lastCheckedAt)) {
    return true;
  }
  const ageMs = nowMs - lastCheckedAt;
  return ageMs < 0 || ageMs >= minAgeMs;
}

export function nextOnlineHealthCheckDelayMs(
  lastCheckedAt: number | null | undefined,
  nowMs = Date.now(),
  intervalMs = ONLINE_HEALTH_CHECK_INTERVAL_MS,
): number {
  if (typeof lastCheckedAt !== "number" || !Number.isFinite(lastCheckedAt)) {
    return intervalMs;
  }
  const ageMs = nowMs - lastCheckedAt;
  if (ageMs < 0) return intervalMs;
  return Math.max(1_000, Math.min(intervalMs, intervalMs - ageMs));
}

export function isConnectivityFailure(
  error: unknown,
  httpStatus?: number,
): boolean {
  if (httpStatus === 502 || httpStatus === 503 || httpStatus === 504) {
    return true;
  }
  if (error instanceof TukaTimeoutError) return true;
  if (error instanceof TypeError) return true;
  if (error instanceof Error) {
    const msg = error.message.toLowerCase();
    if (
      msg.includes("failed to fetch") ||
      msg.includes("networkerror") ||
      msg.includes("network request failed") ||
      msg.includes("load failed") ||
      msg.includes("暂时不可用") ||
      msg.includes("超时") ||
      msg.includes("无法连接")
    ) {
      return true;
    }
  }
  return false;
}

export function formatTargetOnlineMeta(
  target: TukaTarget,
  entry?: TukaTargetHealthEntry | null,
): string {
  if (!entry || entry.status === "checking" || entry.status === "unknown") {
    return "正在检测…";
  }
  if (entry.status === "auth_error") {
    return entry.requiresLogin ? "需要登录" : "鉴权失败";
  }
  if (entry.status === "offline") {
    return "连接异常";
  }
  const base = target.isDefault
    ? "在线 · 云端实例"
    : target.token.startsWith("t2.")
      ? "在线 · 端到端加密"
      : effectiveConnectionMode(target) === "direct"
        ? "在线 · 本地直连"
        : "在线 · 远程代理";
  if (typeof entry.latencyMs === "number" && entry.latencyMs > 0) {
    return `${base} (${entry.latencyMs}ms)`;
  }
  return base;
}

function emitHealthChange(): void {
  if (typeof window !== "undefined") {
    window.dispatchEvent(new CustomEvent(HEALTH_CHANGE_EVENT));
  }
}

export function subscribeTargetHealthChange(onChange: () => void): () => void {
  if (typeof window === "undefined") return () => {};
  window.addEventListener(HEALTH_CHANGE_EVENT, onChange);
  return () => window.removeEventListener(HEALTH_CHANGE_EVENT, onChange);
}

export function getCachedTargetHealth(
  target: TukaTarget,
): TukaTargetHealthEntry | undefined {
  const key = getTukaTargetKey(target);
  const existing = healthCache.get(target.id);
  if (!existing || existing.targetKey !== key) return undefined;
  return existing;
}

export function recordTargetHealth(
  target: TukaTarget,
  update: Partial<TukaTargetHealthEntry> & { status: TukaTargetHealthStatus },
): TukaTargetHealthEntry {
  const key = getTukaTargetKey(target);
  const prev = getCachedTargetHealth(target);
  const consecutiveFailures =
    update.status === "online"
      ? 0
      : update.status === "offline"
        ? (prev?.consecutiveFailures ?? 0) + 1
        : update.status === "auth_error"
          ? 0
          : (prev?.consecutiveFailures ?? 0);

  const next: TukaTargetHealthEntry = {
    targetId: target.id,
    targetKey: key,
    status: update.status,
    error: update.error !== undefined ? update.error : (prev?.error ?? null),
    requiresLogin:
      update.requiresLogin !== undefined
        ? update.requiresLogin
        : prev?.requiresLogin,
    capabilities:
      update.capabilities !== undefined
        ? update.capabilities
        : prev?.capabilities,
    mode: update.mode !== undefined ? update.mode : prev?.mode,
    version: update.version !== undefined ? update.version : prev?.version,
    latencyMs:
      update.latencyMs !== undefined ? update.latencyMs : prev?.latencyMs,
    checkedAt:
      update.checkedAt !== undefined
        ? update.checkedAt
        : update.status === "checking"
          ? (prev?.checkedAt ?? null)
          : Date.now(),
    consecutiveFailures:
      update.consecutiveFailures !== undefined
        ? update.consecutiveFailures
        : consecutiveFailures,
  };
  healthCache.set(target.id, next);
  emitHealthChange();
  return next;
}

export function applyProbeResultToCache(
  target: TukaTarget,
  probe: TukaHealthProbeResult,
): TukaTargetHealthEntry {
  return recordTargetHealth(target, {
    status: probe.status,
    error: probe.error,
    requiresLogin: probe.requiresLogin,
    capabilities: probe.capabilities ?? null,
    mode: probe.mode,
    version: probe.version,
    latencyMs: probe.latencyMs,
    checkedAt: Date.now(),
  });
}

export async function probeAndCacheTargetHealth(
  target: TukaTarget,
  options?: { signal?: AbortSignal; timeoutMs?: number; markChecking?: boolean },
): Promise<TukaTargetHealthEntry | null> {
  const prev = getCachedTargetHealth(target);
  let checkingEntry: TukaTargetHealthEntry | null = null;
  if (options?.markChecking !== false) {
    checkingEntry = recordTargetHealth(target, { status: "checking", error: null });
  }
  const restoreIfStillChecking = () => {
    if (checkingEntry && healthCache.get(target.id) === checkingEntry) {
      if (prev) {
        healthCache.set(target.id, prev);
      } else {
        healthCache.delete(target.id);
      }
      emitHealthChange();
    }
  };
  try {
    const result = await probeTukaTarget(target, {
      signal: options?.signal,
      timeoutMs: options?.timeoutMs ?? DEFAULT_TUKA_PROBE_TIMEOUT_MS,
    });
    if (options?.signal?.aborted) {
      restoreIfStillChecking();
      return null;
    }
    return applyProbeResultToCache(target, result);
  } catch (error) {
    if (isAbortError(error) || options?.signal?.aborted) {
      restoreIfStillChecking();
      return null;
    }
    return recordTargetHealth(target, {
      status: "offline",
      error: error instanceof Error ? error.message : "无法连接到目标 Tuka 服务。",
      checkedAt: Date.now(),
    });
  }
}

export function snapshotTargetsHealth(
  targets: TukaTarget[],
): Record<string, TukaTargetHealthEntry> {
  const out: Record<string, TukaTargetHealthEntry> = {};
  for (const target of targets) {
    const cached = getCachedTargetHealth(target);
    if (cached) {
      out[target.id] = cached;
    }
  }
  return out;
}

/**
 * Probes all configured targets concurrently whenever `active` is true (e.g. Target Manager modal open),
 * streaming individual status updates as each target settles so online targets show immediately.
 */
export function useAllTargetsHealth(
  targets: TukaTarget[],
  active: boolean,
): {
  healthMap: Record<string, TukaTargetHealthEntry>;
  probingAll: boolean;
  refreshAll: () => void;
} {
  const [healthMap, setHealthMap] = useState<
    Record<string, TukaTargetHealthEntry>
  >(() => snapshotTargetsHealth(targets));
  const [probingAll, setProbingAll] = useState(false);
  const abortRef = useRef<AbortController | null>(null);
  const targetsRef = useRef(targets);
  targetsRef.current = targets;

  const targetsSignature = targets.map(getTukaTargetKey).join(";;");

  useEffect(() => {
    setHealthMap(snapshotTargetsHealth(targetsRef.current));
    if (typeof window === "undefined") return;
    const sync = () => setHealthMap(snapshotTargetsHealth(targetsRef.current));
    window.addEventListener(HEALTH_CHANGE_EVENT, sync);
    return () => window.removeEventListener(HEALTH_CHANGE_EVENT, sync);
  }, [targetsSignature]);

  const runProbeAll = useCallback(() => {
    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;
    const list = targetsRef.current;
    if (list.length === 0) {
      setProbingAll(false);
      return;
    }
    setProbingAll(true);
    void Promise.allSettled(
      list.map((target) =>
        probeAndCacheTargetHealth(target, {
          signal: controller.signal,
          timeoutMs: 6_000,
          markChecking: true,
        }),
      ),
    ).finally(() => {
      if (abortRef.current === controller) {
        abortRef.current = null;
        setProbingAll(false);
      }
    });
  }, []);

  useEffect(() => {
    if (!active) {
      abortRef.current?.abort();
      abortRef.current = null;
      setProbingAll(false);
      return;
    }
    runProbeAll();
    return () => {
      abortRef.current?.abort();
      abortRef.current = null;
    };
  }, [active, targetsSignature, runProbeAll]);

  return { healthMap, probingAll, refreshAll: runProbeAll };
}
