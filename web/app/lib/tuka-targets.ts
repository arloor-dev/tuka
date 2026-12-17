import { useCallback, useEffect, useState } from "react";

export const DEFAULT_CLOUD_TUKA_TARGET_ID = "default-cloud-tuka";
const STORAGE_KEY = "tuka_web_targets_v1";
const CHANGE_EVENT = "tuka-targets-changed";

export type TukaConnectionMode = "auto" | "proxy" | "direct";

export interface TukaTarget {
  id: string;
  name: string;
  /** Empty for the built-in server-configured default cloud target. */
  baseUrl: string;
  /** Empty for the built-in server-configured default cloud target. */
  token: string;
  isDefault: boolean;
  connectionMode: TukaConnectionMode;
  createdAt: number;
}

export interface TukaTargetStoreState {
  targets: TukaTarget[];
  activeTargetId: string;
  activeTarget: TukaTarget;
}

export interface ParsedTukaConnectUri {
  version: "1" | "2";
  baseUrl: string;
  token: string;
  name: string;
}

export interface RelayEndpointInfo {
  host: string;
  fingerprint: string;
}

export function parseRelayEndpointInfo(baseUrl: string): RelayEndpointInfo | null {
  if (!baseUrl) return null;
  try {
    const parsed = new URL(baseUrl);
    if (parsed.protocol !== "https:") return null;
    const match = /^\/i\/([a-f0-9]{64})$/.exec(parsed.pathname);
    if (!match) return null;
    return { host: parsed.host, fingerprint: match[1] };
  } catch {
    return null;
  }
}

export function shortRelayFingerprint(fingerprint: string): string {
  if (fingerprint.length >= 12) {
    return `${fingerprint.slice(0, 8)}…${fingerprint.slice(-4)}`;
  }
  return fingerprint;
}

export function isRelayV2Target(target: Pick<TukaTarget, "baseUrl" | "token">): boolean {
  return target.token.startsWith("t2.") || parseRelayEndpointInfo(target.baseUrl) !== null;
}

export const BUILTIN_DEFAULT_TUKA_TARGET: TukaTarget = {
  id: DEFAULT_CLOUD_TUKA_TARGET_ID,
  name: "云端 Tuka（默认）",
  baseUrl: "",
  token: "",
  isDefault: true,
  connectionMode: "proxy",
  createdAt: 0,
};

export function normalizeTukaBaseUrl(raw: string): string {
  let trimmed = raw.trim();
  if (!trimmed) return "";
  if (!/^https?:\/\//i.test(trimmed)) {
    trimmed = `https://${trimmed}`;
  }
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
      return "";
    }
    let path = parsed.pathname.replace(/\/+$/, "");
    for (const suffix of ["/api/chat", "/api", "/healthz"]) {
      if (path.endsWith(suffix)) {
        path = path.slice(0, -suffix.length);
        break;
      }
    }
    return `${parsed.origin}${path}`.replace(/\/+$/, "");
  } catch {
    return "";
  }
}

export function isLoopbackTukaUrl(baseUrl: string): boolean {
  if (!baseUrl) return false;
  try {
    const host = new URL(baseUrl).hostname.toLowerCase();
    return host === "localhost" || host === "127.0.0.1" || host === "::1" || host === "[::1]";
  } catch {
    return false;
  }
}

export function effectiveConnectionMode(target: TukaTarget): "proxy" | "direct" {
  if (target.isDefault) return "proxy";
  if (target.token.startsWith("t2.")) return "direct";
  if (target.connectionMode === "direct") return "direct";
  if (target.connectionMode === "proxy") return "proxy";
  return isLoopbackTukaUrl(target.baseUrl) ? "direct" : "proxy";
}

export function displayTargetEndpoint(target: TukaTarget): string {
  if (target.isDefault) {
    return "云端无头 Tuka（服务端代理，需登录）";
  }
  if (isRelayV2Target(target)) {
    const info = parseRelayEndpointInfo(target.baseUrl);
    if (info) {
      return `${info.host} · 指纹 ${shortRelayFingerprint(info.fingerprint)}`;
    }
  }
  return target.baseUrl || "未配置地址";
}

export function parseTukaConnectUri(raw: string): ParsedTukaConnectUri | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  let candidate = trimmed;
  if (!/^tuka:\/\//i.test(candidate)) {
    const idx = candidate.toLowerCase().indexOf("tuka://");
    if (idx < 0) return null;
    candidate = candidate.slice(idx).split(/\s+/)[0];
  }
  try {
    // Replace custom scheme with https so standard URL parser extracts query cleanly.
    const parsed = new URL(candidate.replace(/^tuka:\/\//i, "https://"));
    if (parsed.hostname.toLowerCase() !== "connect") return null;
    const rawUrl = parsed.searchParams.get("url") || "";
    const baseUrl = normalizeTukaBaseUrl(rawUrl);
    if (!baseUrl) return null;
    for (const key of ["url", "token", "pair", "v"]) {
      if (parsed.searchParams.getAll(key).length > 1) return null;
    }
    const version = parsed.searchParams.get("v") ?? "1";
    let token = (parsed.searchParams.get("token") || "").trim();
    if (version === "2") {
      const pin = /^https:\/\/[^/]+\/i\/([a-f0-9]{64})$/.exec(baseUrl)?.[1];
      const pair = parsed.searchParams.get("pair") ?? "";
      if (token || !pin || rawUrl !== baseUrl || !/^[a-f0-9]{64}$/.test(pair)) return null;
      const random = Array.from(crypto.getRandomValues(new Uint8Array(32)), b => b.toString(16).padStart(2, "0")).join("");
      token = `t2.${pin}.${pair}.${random}`;
    } else if (version !== "1" || parsed.searchParams.has("pair") || token.startsWith("t2.")) return null;
    const name =
      (parsed.searchParams.get("name") || "").trim() ||
      (version === "2"
        ? parseRelayEndpointInfo(baseUrl)?.host || deriveTargetName(baseUrl)
        : deriveTargetName(baseUrl));
    return { version: version === "2" ? "2" : "1", baseUrl, token, name };
  } catch {
    return null;
  }
}

export function deriveTargetName(baseUrl: string): string {
  try {
    const parsed = new URL(baseUrl);
    const pathPart = parsed.pathname.replace(/^\/+|\/+$/g, "");
    return pathPart ? `${parsed.host}/${pathPart}` : parsed.host;
  } catch {
    return "自定义 Tuka";
  }
}

interface PersistedTargets {
  activeTargetId?: string;
  customTargets?: Array<Partial<TukaTarget>>;
}

function readPersistedState(): TukaTargetStoreState {
  if (typeof window === "undefined") {
    return {
      targets: [BUILTIN_DEFAULT_TUKA_TARGET],
      activeTargetId: DEFAULT_CLOUD_TUKA_TARGET_ID,
      activeTarget: BUILTIN_DEFAULT_TUKA_TARGET,
    };
  }
  let persisted: PersistedTargets = {};
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (raw) {
      persisted = JSON.parse(raw) as PersistedTargets;
    }
  } catch {
    persisted = {};
  }

  const customs: TukaTarget[] = [];
  const seen = new Set<string>([DEFAULT_CLOUD_TUKA_TARGET_ID]);
  if (Array.isArray(persisted.customTargets)) {
    for (const item of persisted.customTargets) {
      if (!item || typeof item !== "object") continue;
      const id = typeof item.id === "string" ? item.id.trim() : "";
      const baseUrl =
        typeof item.baseUrl === "string" ? normalizeTukaBaseUrl(item.baseUrl) : "";
      if (!id || !baseUrl || seen.has(id)) continue;
      seen.add(id);
      const mode: TukaConnectionMode =
        item.connectionMode === "direct" ||
        item.connectionMode === "proxy" ||
        item.connectionMode === "auto"
          ? item.connectionMode
          : "auto";
      customs.push({
        id,
        name:
          (typeof item.name === "string" ? item.name.trim() : "") ||
          deriveTargetName(baseUrl),
        baseUrl,
        token: typeof item.token === "string" ? item.token.trim() : "",
        isDefault: false,
        connectionMode: mode,
        createdAt: typeof item.createdAt === "number" ? item.createdAt : Date.now(),
      });
    }
  }

  const targets = [BUILTIN_DEFAULT_TUKA_TARGET, ...customs];
  const requestedActiveId =
    typeof persisted.activeTargetId === "string"
      ? persisted.activeTargetId.trim()
      : DEFAULT_CLOUD_TUKA_TARGET_ID;
  const activeTarget =
    targets.find((item) => item.id === requestedActiveId) ?? BUILTIN_DEFAULT_TUKA_TARGET;

  return {
    targets,
    activeTargetId: activeTarget.id,
    activeTarget,
  };
}

function writePersistedState(state: TukaTargetStoreState): void {
  if (typeof window === "undefined") return;
  const payload: PersistedTargets = {
    activeTargetId: state.activeTargetId,
    customTargets: state.targets.filter((t) => !t.isDefault),
  };
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(payload));
  } catch {
    // Ignore quota / privacy mode storage errors.
  }
  window.dispatchEvent(new CustomEvent(CHANGE_EVENT));
}

function makeTargetId(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return `tuka-${crypto.randomUUID().slice(0, 8)}`;
  }
  return `tuka-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 6)}`;
}

export function getTukaTargetsState(): TukaTargetStoreState {
  return readPersistedState();
}

export function selectTukaTarget(targetId: string): TukaTargetStoreState {
  const current = readPersistedState();
  const matched = current.targets.find((item) => item.id === targetId);
  if (!matched) return current;
  const next: TukaTargetStoreState = {
    ...current,
    activeTargetId: matched.id,
    activeTarget: matched,
  };
  writePersistedState(next);
  return next;
}

export function upsertCustomTukaTarget(input: {
  id?: string | null;
  name: string;
  baseUrl: string;
  token: string;
  connectionMode?: TukaConnectionMode;
  activate?: boolean;
}): { state: TukaTargetStoreState; target: TukaTarget } {
  const normalizedUrl = normalizeTukaBaseUrl(input.baseUrl);
  if (!normalizedUrl) {
    throw new Error("请输入有效的 http(s):// 地址");
  }
  const current = readPersistedState();
  const customs = current.targets.filter((t) => !t.isDefault);
  const existingById = input.id
    ? customs.find((t) => t.id === input.id)
    : undefined;
  const existingByUrl =
    !existingById && !input.id
      ? customs.find((t) => t.baseUrl === normalizedUrl)
      : undefined;
  const existing = existingById ?? existingByUrl;

  const target: TukaTarget = {
    id: existing?.id ?? makeTargetId(),
    name: input.name.trim() || deriveTargetName(normalizedUrl),
    baseUrl: normalizedUrl,
    token: input.token.trim(),
    isDefault: false,
    connectionMode: input.connectionMode ?? existing?.connectionMode ?? "auto",
    createdAt: existing?.createdAt ?? Date.now(),
  };

  const nextCustoms = existing
    ? customs.map((item) => (item.id === existing.id ? target : item))
    : [...customs, target];
  const targets = [BUILTIN_DEFAULT_TUKA_TARGET, ...nextCustoms];
  const activeTarget =
    input.activate !== false
      ? target
      : targets.find((t) => t.id === current.activeTargetId) ??
        BUILTIN_DEFAULT_TUKA_TARGET;

  const nextState: TukaTargetStoreState = {
    targets,
    activeTargetId: activeTarget.id,
    activeTarget,
  };
  writePersistedState(nextState);
  return { state: nextState, target };
}

export function deleteCustomTukaTarget(targetId: string): TukaTargetStoreState {
  if (targetId === DEFAULT_CLOUD_TUKA_TARGET_ID) return readPersistedState();
  const current = readPersistedState();
  const targets = current.targets.filter((item) => item.id !== targetId);
  const activeTarget =
    targets.find((item) => item.id === current.activeTargetId) ??
    BUILTIN_DEFAULT_TUKA_TARGET;
  const next: TukaTargetStoreState = {
    targets,
    activeTargetId: activeTarget.id,
    activeTarget,
  };
  writePersistedState(next);
  return next;
}

export function useTukaTargets(): {
  state: TukaTargetStoreState;
  hydrated: boolean;
  selectTarget: (id: string) => void;
  upsertTarget: (input: {
    id?: string | null;
    name: string;
    baseUrl: string;
    token: string;
    connectionMode?: TukaConnectionMode;
    activate?: boolean;
  }) => TukaTarget;
  deleteTarget: (id: string) => void;
} {
  // Initial SSR state always matches built-in default to avoid hydration mismatch.
  const [state, setState] = useState<TukaTargetStoreState>({
    targets: [BUILTIN_DEFAULT_TUKA_TARGET],
    activeTargetId: DEFAULT_CLOUD_TUKA_TARGET_ID,
    activeTarget: BUILTIN_DEFAULT_TUKA_TARGET,
  });
  const [hydrated, setHydrated] = useState(false);

  useEffect(() => {
    setState(readPersistedState());
    setHydrated(true);
    const sync = () => setState(readPersistedState());
    window.addEventListener(CHANGE_EVENT, sync);
    window.addEventListener("storage", sync);
    return () => {
      window.removeEventListener(CHANGE_EVENT, sync);
      window.removeEventListener("storage", sync);
    };
  }, []);

  const selectTarget = useCallback((id: string) => {
    setState(selectTukaTarget(id));
  }, []);

  const upsertTarget = useCallback(
    (input: {
      id?: string | null;
      name: string;
      baseUrl: string;
      token: string;
      connectionMode?: TukaConnectionMode;
      activate?: boolean;
    }) => {
      const result = upsertCustomTukaTarget(input);
      setState(result.state);
      return result.target;
    },
    [],
  );

  const deleteTarget = useCallback((id: string) => {
    setState(deleteCustomTukaTarget(id));
  }, []);

  return { state, hydrated, selectTarget, upsertTarget, deleteTarget };
}
