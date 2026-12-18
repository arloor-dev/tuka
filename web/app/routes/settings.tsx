import type { MetaFunction } from "react-router";
import { useCallback, useEffect, useRef, useState } from "react";
import {
  ArrowPathIcon,
  BookmarkSquareIcon,
  CheckIcon,
  ClockIcon,
  CpuChipIcon,
  LinkIcon,
  ServerStackIcon,
} from "@heroicons/react/24/outline";

import {
  DeepSeekLogo,
  GeminiLogo,
  GrokLogo,
  OpenAILogo,
  OpenCodeLogo,
} from "~/components/AgentModelIcons";
import { SiteHeader } from "~/components/SiteHeader";
import { MemoriesManager } from "~/components/MemoriesManager";
import { SchedulesManager, type ScheduleItem } from "~/components/SchedulesManager";
import { TukaTargetManagerModal } from "~/components/agent/TukaTargetManagerModal";
import {
  removeMemoryNote,
  upsertMemoryNote,
  type MemoryNote,
} from "~/lib/memory-notes";
import {
  DEFAULT_TUKA_PROBE_TIMEOUT_MS,
  DEFAULT_TUKA_REQUEST_TIMEOUT_MS,
  parseAgentChatModel,
  thinkingLevelLabel,
  tukaFetch,
  type AgentChatModel,
  type TukaModelCatalog,
  type TukaModelOption,
} from "~/lib/tuka-client";
import {
  FOREGROUND_HEALTH_RECHECK_MIN_AGE_MS,
  ONLINE_HEALTH_CHECK_INTERVAL_MS,
  getCachedTargetHealth,
  getTukaTargetKey,
  nextOnlineHealthCheckDelayMs,
  probeAndCacheTargetHealth,
  recordTargetDefaultModel,
  shouldRefreshOnlineHealth,
  subscribeTargetHealthChange,
} from "~/lib/tuka-health";
import {
  NO_TUKA_TARGET,
  displayTargetEndpoint,
  effectiveConnectionMode,
  useTukaTargets,
} from "~/lib/tuka-targets";
import "./agent.css";

export const meta: MetaFunction = () => [
  { title: "设置 | Tuka Stock" },
  {
    name: "description",
    content: "管理 Tuka 连接目标、AI 助手默认模型、长期记忆、定时任务和飞书绑定。",
  },
];

type AgentModel = string;

function parseAgentModel(value: unknown): AgentModel | undefined {
  return typeof value === "string" && value.trim()
    ? value.trim()
    : undefined;
}

function modelLabel(model: AgentModel): string {
  if (model === "openai") return "OpenAI";
  if (model === "grok") return "Grok";
  if (model === "opencode-go") return "OpenCode Go";
  if (model === "deepseek") return "DeepSeek";
  if (model === "gemini") return "Gemini";
  return model.startsWith("responses-") ? "三方 Responses API（不可用）" : model;
}

function modelDescription(model: AgentModel): string {
  if (model.startsWith("responses-")) return "三方 Responses API";
  if (model === "openai") return "通用对话，支持图片与文档附件";
  if (model === "grok") return "联网搜索与图像理解";
  if (model === "opencode-go") return "订阅模型，默认使用 DeepSeek V4.1 Flash";
  if (model === "deepseek") return "深度推理，支持图像理解";
  if (model === "gemini") return "多模态推理，支持图片与文档附件";
  return "";
}

function ModelLogo({ model }: { model: AgentModel }) {
  if (model.startsWith("responses-")) return <span aria-hidden="true">✦</span>;
  if (model === "openai") return <OpenAILogo className="h-6 w-6" />;
  if (model === "grok") return <GrokLogo className="h-6 w-6" />;
  if (model === "gemini") return <GeminiLogo className="h-6 w-6" />;
  if (model === "opencode-go") return <OpenCodeLogo className="h-6 w-6" />;
  return <DeepSeekLogo className="h-6 w-6" />;
}

const SECTION_IDS = [
  "section-target",
  "section-model",
  "section-feishu",
  "section-memories",
  "section-schedules",
] as const;

type SectionId = (typeof SECTION_IDS)[number];

export default function SettingsPage() {
  const {
    state: targetState,
    hydrated: targetsHydrated,
    selectTarget,
    upsertTarget,
    deleteTarget,
  } = useTukaTargets();
  const storedActiveTarget = targetState.activeTarget;
  const activeTarget = storedActiveTarget ?? NO_TUKA_TARGET;
  const hasActiveTarget = storedActiveTarget !== null;
  const activeTargetRef = useRef(activeTarget);
  activeTargetRef.current = activeTarget;
  const targetLoadStartedAtRef = useRef(0);
  const quietProbeAbortRef = useRef<AbortController | null>(null);
  const memoriesAbortRef = useRef<AbortController | null>(null);
  const lastReloadNonceRef = useRef(0);

  const [targetModalOpen, setTargetModalOpen] = useState(false);
  const [targetStatus, setTargetStatus] = useState<
    "checking" | "online" | "offline" | "auth_error"
  >("checking");
  const targetStatusRef = useRef(targetStatus);
  targetStatusRef.current = targetStatus;
  const [targetStatusDetail, setTargetStatusDetail] = useState<string>("");
  const [displayNames, setDisplayNames] = useState<Record<string, string>>({});
  const [models, setModels] = useState<AgentModel[]>(["deepseek"]);
  const [currentDefault, setCurrentDefault] = useState<AgentModel>("deepseek");
  const [savingModel, setSavingModel] = useState<AgentModel | null>(null);
  const [modelError, setModelError] = useState<string | null>(null);
  const [chatModelDefaults, setChatModelDefaults] = useState<
    Record<string, AgentChatModel>
  >({});
  const [modelCatalog, setModelCatalog] = useState<TukaModelCatalog | null>(null);
  const [catalogLoading, setCatalogLoading] = useState(false);
  const [catalogError, setCatalogError] = useState<string | null>(null);
  const [selectedChatModelId, setSelectedChatModelId] = useState("");
  const [selectedThinkingLevel, setSelectedThinkingLevel] = useState("high");
  const [savingModelChoice, setSavingModelChoice] = useState(false);
  const [modelChoiceSaved, setModelChoiceSaved] = useState(false);
  const modelChoiceSavedTimerRef = useRef<number | null>(null);
  const catalogAbortRef = useRef<AbortController | null>(null);
  const [schedules, setSchedules] = useState<ScheduleItem[]>([]);
  const [schedulesError, setSchedulesError] = useState<string | null>(null);
  const [memories, setMemories] = useState<MemoryNote[]>([]);
  const [memoriesEnabled, setMemoriesEnabled] = useState(true);
  const [memoriesLoading, setMemoriesLoading] = useState(true);
  const [memoriesError, setMemoriesError] = useState<string | null>(null);
  const [feishuBound, setFeishuBound] = useState(false);
  const [feishuOpenId, setFeishuOpenId] = useState<string | null>(null);
  const [feishuError, setFeishuError] = useState<string | null>(null);
  const [feishuBusy, setFeishuBusy] = useState(false);
  const [feishuActionError, setFeishuActionError] = useState<string | null>(null);
  const [unbindConfirmOpen, setUnbindConfirmOpen] = useState(false);
  const [activeSection, setActiveSection] = useState<SectionId>("section-target");
  const [reloadNonce, setReloadNonce] = useState(0);

  const reloadAll = useCallback(() => {
    setReloadNonce((n) => n + 1);
  }, []);

  const applyMemoriesResponse = useCallback(
    async (memoriesRes: Response | null, preserveExistingOnError = false) => {
      if (!memoriesRes) {
        if (!preserveExistingOnError) setMemories([]);
        setMemoriesEnabled(true);
        setMemoriesError("AI 服务暂时不可用，请稍后重试。");
        return;
      }
      if (memoriesRes.status === 503 || memoriesRes.status === 404) {
        setMemories([]);
        setMemoriesEnabled(false);
        setMemoriesError(null);
        return;
      }
      if (!memoriesRes.ok) {
        const payload = (await memoriesRes.json().catch(() => null)) as {
          message?: string;
        } | null;
        if (!preserveExistingOnError) setMemories([]);
        setMemoriesEnabled(true);
        setMemoriesError(payload?.message || "长期记忆加载失败，请稍后重试。");
        return;
      }
      const payload = (await memoriesRes.json().catch(() => null)) as {
        notes?: MemoryNote[];
      } | null;
      setMemories(payload?.notes ?? []);
      setMemoriesEnabled(true);
      setMemoriesError(null);
    },
    [],
  );

  const reloadMemories = useCallback(() => {
    memoriesAbortRef.current?.abort();
    const controller = new AbortController();
    memoriesAbortRef.current = controller;
    const target = activeTargetRef.current;
    void tukaFetch(target, "memories", {
      headers: { Accept: "application/json" },
      signal: controller.signal,
      timeoutMs: DEFAULT_TUKA_REQUEST_TIMEOUT_MS,
    })
      .catch(() => null)
      .then(async (res) => {
        if (controller.signal.aborted) return;
        await applyMemoriesResponse(res, true);
      })
      .finally(() => {
        if (memoriesAbortRef.current === controller) {
          memoriesAbortRef.current = null;
        }
      });
  }, [applyMemoriesResponse]);

  const handleUpsertMemory = useCallback((note: MemoryNote) => {
    setMemories((prev) => upsertMemoryNote(prev, note));
    setMemoriesEnabled(true);
    setMemoriesError(null);
  }, []);

  const handleRemoveMemory = useCallback((path: string) => {
    setMemories((prev) => removeMemoryNote(prev, path));
  }, []);

  const handleSelectTarget = useCallback(
    (id: string) => {
      if (id === activeTarget.id) {
        if (targetStatusRef.current !== "online") {
          reloadAll();
        }
        return;
      }
      selectTarget(id);
    },
    [activeTarget.id, reloadAll, selectTarget],
  );

  const activeTargetKey = getTukaTargetKey(activeTarget);

  useEffect(() => {
    if (!targetsHydrated || hasActiveTarget) return;
    quietProbeAbortRef.current?.abort();
    quietProbeAbortRef.current = null;
    memoriesAbortRef.current?.abort();
    memoriesAbortRef.current = null;
    catalogAbortRef.current?.abort();
    catalogAbortRef.current = null;
    setTargetStatus("offline");
    setTargetStatusDetail("");
    setActiveSection("section-target");
    setUnbindConfirmOpen(false);
    setFeishuActionError(null);
    setModels(["deepseek"]);
    setCurrentDefault("deepseek");
    setSchedules([]);
    setSchedulesError(null);
    setMemories([]);
    setMemoriesLoading(false);
    setMemoriesError(null);
    setFeishuBound(false);
    setFeishuError(null);
  }, [hasActiveTarget, targetsHydrated]);

  useEffect(() => {
    if (!targetsHydrated || !hasActiveTarget) return;
    targetLoadStartedAtRef.current = Date.now();
    quietProbeAbortRef.current?.abort();
    quietProbeAbortRef.current = null;
    memoriesAbortRef.current?.abort();
    memoriesAbortRef.current = null;
    const forceProbe = reloadNonce !== lastReloadNonceRef.current;
    lastReloadNonceRef.current = reloadNonce;
    const cachedHealth = !forceProbe ? getCachedTargetHealth(activeTarget) : undefined;
    const canReuseFreshOnline =
      cachedHealth?.status === "online" &&
      !shouldRefreshOnlineHealth(
        cachedHealth.checkedAt,
        Date.now(),
        ONLINE_HEALTH_CHECK_INTERVAL_MS,
      );
    const controller = new AbortController();
    if (!canReuseFreshOnline) {
      setTargetStatus("checking");
      setTargetStatusDetail("");
    }
    setModelError(null);
    setMemoriesError(null);
    setMemoriesLoading(true);
    setSchedulesError(null);
    setFeishuError(null);
    setModels(["deepseek"]);
    setCurrentDefault("deepseek");
    setChatModelDefaults({});
    setDisplayNames({});
    setSelectedChatModelId("");
    setSelectedThinkingLevel("high");
    setModelCatalog(null);
    setCatalogError(null);
    setCatalogLoading(false);
    setMemories([]);
    setSchedules([]);
    setFeishuBound(false);
    setFeishuOpenId(null);

    const loadAll = async () => {
      try {
        const entry = canReuseFreshOnline
          ? cachedHealth
          : await probeAndCacheTargetHealth(activeTarget, {
              signal: controller.signal,
              timeoutMs: DEFAULT_TUKA_PROBE_TIMEOUT_MS,
              markChecking: true,
            });
        if (!entry || controller.signal.aborted) return;

        if (entry.status === "auth_error") {
          setTargetStatus("auth_error");
          setTargetStatusDetail(entry.error || "鉴权失败，请检查 Token");
          setModelError(entry.error || "目标鉴权失败，无法加载模型列表。");
          setMemoriesError(entry.error || "目标鉴权失败，无法加载长期记忆。");
          setMemoriesLoading(false);
          setSchedulesError(entry.error || "目标鉴权失败，无法加载定时任务。");
          setFeishuError(entry.error || "目标鉴权失败，无法加载飞书绑定状态。");
          return;
        }

        if (entry.status === "offline") {
          setTargetStatus("offline");
          setTargetStatusDetail(entry.error || "无法连接到目标 Tuka 服务");
          setModelError("当前目标离线，请重新检测或切换其他在线目标。");
          setMemoriesError("当前目标离线，暂无法加载长期记忆。");
          setMemoriesLoading(false);
          setSchedulesError("当前目标离线，暂无法加载定时任务。");
          setFeishuError("当前目标离线，暂无法加载飞书绑定状态。");
          return;
        }

        const latencySuffix =
          typeof entry.latencyMs === "number" && entry.latencyMs > 0
            ? ` · ${entry.latencyMs}ms`
            : "";
        setTargetStatus("online");
        setTargetStatusDetail(
          `在线 · ${entry.mode || "tuka"} ${entry.version || ""}${latencySuffix}`.trim(),
        );

        const features = entry.capabilities?.features;
        const memoriesDisabledByCapability = features?.memories === false;
        const schedulesDisabledByCapability = features?.schedules === false;
        const feishuDisabledByCapability = features?.feishu === false;

        const [modelsRes, memoriesRes, schedulesRes, feishuRes] =
          await Promise.all([
            tukaFetch(activeTarget, "models", {
              headers: { Accept: "application/json" },
              signal: controller.signal,
              timeoutMs: DEFAULT_TUKA_REQUEST_TIMEOUT_MS,
            }).catch(() => null),
            memoriesDisabledByCapability
              ? Promise.resolve(null)
              : tukaFetch(activeTarget, "memories", {
                  headers: { Accept: "application/json" },
                  signal: controller.signal,
                  timeoutMs: DEFAULT_TUKA_REQUEST_TIMEOUT_MS,
                }).catch(() => null),
            schedulesDisabledByCapability
              ? Promise.resolve(null)
              : tukaFetch(activeTarget, "schedules", {
                  headers: { Accept: "application/json" },
                  signal: controller.signal,
                  timeoutMs: DEFAULT_TUKA_REQUEST_TIMEOUT_MS,
                }).catch(() => null),
            feishuDisabledByCapability
              ? Promise.resolve(null)
              : tukaFetch(activeTarget, "feishu/bind", {
                  headers: { Accept: "application/json" },
                  signal: controller.signal,
                  timeoutMs: DEFAULT_TUKA_REQUEST_TIMEOUT_MS,
                }).catch(() => null),
          ]);
        if (controller.signal.aborted) return;

        if (canReuseFreshOnline) {
          const settled = [modelsRes, memoriesRes, schedulesRes, feishuRes].filter(
            (res): res is Response => res !== null,
          );
          const sawAuthError = settled.some((res) => res.status === 401 || res.status === 403);
          const allFailed = settled.length === 0;
          if (sawAuthError || allFailed) {
            const fresh = await probeAndCacheTargetHealth(activeTarget, {
              signal: controller.signal,
              timeoutMs: DEFAULT_TUKA_PROBE_TIMEOUT_MS,
              markChecking: true,
            });
            if (!fresh || controller.signal.aborted) return;
            if (fresh.status === "auth_error") {
              setTargetStatus("auth_error");
              setTargetStatusDetail(fresh.error || "鉴权失败，请检查 Token");
              setModelError(fresh.error || "目标鉴权失败，无法加载模型列表。");
              setMemoriesError(fresh.error || "目标鉴权失败，无法加载长期记忆。");
              setMemoriesLoading(false);
              setSchedulesError(fresh.error || "目标鉴权失败，无法加载定时任务。");
              setFeishuError(fresh.error || "目标鉴权失败，无法加载飞书绑定状态。");
              return;
            }
            if (fresh.status === "offline") {
              setTargetStatus("offline");
              setTargetStatusDetail(fresh.error || "无法连接到目标 Tuka 服务");
              setModelError("当前目标离线，请重新检测或切换其他在线目标。");
              setMemoriesError("当前目标离线，暂无法加载长期记忆。");
              setMemoriesLoading(false);
              setSchedulesError("当前目标离线，暂无法加载定时任务。");
              setFeishuError("当前目标离线，暂无法加载飞书绑定状态。");
              return;
            }
          }
        }

        if (modelsRes?.ok) {
          const payload = (await modelsRes.json().catch(() => null)) as {
            defaultModel?: unknown;
            models?: Array<{ name?: unknown; displayName?: unknown; chatModel?: unknown }>;
          } | null;
          const entries = Array.isArray(payload?.models)
            ? payload.models.flatMap((m) => {
                const name =
                  typeof m?.name === "string" ? m.name.trim() : "";
                if (!name) return [];
                return [{ name, displayName: typeof m.displayName === "string" ? m.displayName : "", chatModel: parseAgentChatModel(m?.chatModel) }];
              })
            : [];
          const names = entries.map((entry) => entry.name);
          if (names.length > 0) {
            const nextDefaults: Record<string, AgentChatModel> = {};
            for (const entry of entries) {
              if (entry.chatModel) nextDefaults[entry.name] = entry.chatModel;
            }
            setChatModelDefaults(nextDefaults);
            setDisplayNames(Object.fromEntries(entries.map((m) => [m.name, m.displayName])));
            setModels(names);
            const def = parseAgentModel(payload?.defaultModel);
            const resolved = def && names.includes(def) ? def : names[0];
            setCurrentDefault(resolved);
            const activeChoice = nextDefaults[resolved];
            setSelectedChatModelId(activeChoice?.id || "");
            setSelectedThinkingLevel(activeChoice?.thinkingLevel || "high");
            recordTargetDefaultModel(activeTarget, resolved, { notify: false });
          } else if (Array.isArray(payload?.models)) {
            setModels([]);
            setDisplayNames({});
            setCurrentDefault("");
            setChatModelDefaults({});
            setSelectedChatModelId("");
            setModelCatalog(null);
            setModelError("当前实例尚未配置可用模型，请在桌面端设置连接。");
          }
        } else {
          setModelError("无法从当前 Tuka 目标加载模型列表。");
        }

        if (memoriesDisabledByCapability) {
          setMemories([]);
          setMemoriesEnabled(false);
          setMemoriesError(null);
        } else {
          await applyMemoriesResponse(memoriesRes, false);
        }
        setMemoriesLoading(false);

        if (schedulesDisabledByCapability) {
          setSchedules([]);
          setSchedulesError(null);
        } else if (!schedulesRes) {
          setSchedules([]);
          setSchedulesError("AI 服务暂时不可用，请稍后重试。");
        } else if (schedulesRes.status === 503 || schedulesRes.status === 404) {
          setSchedules([]);
          setSchedulesError(null);
        } else if (!schedulesRes.ok) {
          const payload = (await schedulesRes.json().catch(() => null)) as {
            message?: string;
          } | null;
          setSchedules([]);
          setSchedulesError(payload?.message || "定时任务列表加载失败，请稍后重试。");
        } else {
          const payload = (await schedulesRes.json().catch(() => null)) as {
            schedules?: ScheduleItem[];
          } | null;
          setSchedules(payload?.schedules ?? []);
          setSchedulesError(null);
        }

        if (feishuDisabledByCapability) {
          setFeishuBound(false);
          setFeishuOpenId(null);
          setFeishuError(null);
        } else if (!feishuRes) {
          setFeishuBound(false);
          setFeishuOpenId(null);
          setFeishuError("飞书绑定状态加载失败。");
        } else if (feishuRes.status === 503 || feishuRes.status === 404) {
          setFeishuBound(false);
          setFeishuOpenId(null);
          setFeishuError(null);
        } else if (!feishuRes.ok) {
          const payload = (await feishuRes.json().catch(() => null)) as {
            message?: string;
          } | null;
          setFeishuBound(false);
          setFeishuOpenId(null);
          setFeishuError(payload?.message || "飞书绑定状态加载失败。");
        } else {
          const payload = (await feishuRes.json().catch(() => null)) as {
            bound?: boolean;
            openId?: string;
          } | null;
          setFeishuBound(Boolean(payload?.bound));
          setFeishuOpenId(
            typeof payload?.openId === "string" && payload.openId.trim()
              ? payload.openId.trim()
              : null,
          );
          setFeishuError(null);
        }
      } catch {
        if (!controller.signal.aborted) {
          setTargetStatus("offline");
          setMemoriesLoading(false);
        }
      }
    };

    void loadAll();
    return () => {
      controller.abort();
      quietProbeAbortRef.current?.abort();
      quietProbeAbortRef.current = null;
      memoriesAbortRef.current?.abort();
      memoriesAbortRef.current = null;
    };
  }, [
    activeTargetKey,
    applyMemoriesResponse,
    targetsHydrated,
    reloadNonce,
  ]);

  const runQuietHealthCheck = useCallback(() => {
    if (quietProbeAbortRef.current) return;
    const target = activeTargetRef.current;
    const controller = new AbortController();
    quietProbeAbortRef.current = controller;
    void probeAndCacheTargetHealth(target, {
      signal: controller.signal,
      timeoutMs: DEFAULT_TUKA_PROBE_TIMEOUT_MS,
      markChecking: false,
    }).finally(() => {
      if (quietProbeAbortRef.current === controller) {
        quietProbeAbortRef.current = null;
      }
    });
  }, []);

  // Sync shared target health cache updates (e.g., Target Manager modal or quiet heartbeat).
  useEffect(() => {
    if (!targetsHydrated || !hasActiveTarget) return;
    return subscribeTargetHealthChange(() => {
      const target = activeTargetRef.current;
      const entry = getCachedTargetHealth(target);
      if (!entry || entry.status === "checking" || entry.status === "unknown") {
        return;
      }
      if (
        entry.checkedAt !== null &&
        entry.checkedAt < targetLoadStartedAtRef.current
      ) {
        return;
      }
      if (entry.status === "online") {
        const latencySuffix =
          typeof entry.latencyMs === "number" && entry.latencyMs > 0
            ? ` · ${entry.latencyMs}ms`
            : "";
        const wasUnavailable =
          targetStatusRef.current === "offline" ||
          targetStatusRef.current === "auth_error";
        setTargetStatus("online");
        setTargetStatusDetail(
          `在线 · ${entry.mode || "tuka"} ${entry.version || ""}${latencySuffix}`.trim(),
        );
        if (wasUnavailable) {
          reloadAll();
        }
      } else if (entry.status === "auth_error") {
        setTargetStatus("auth_error");
        setTargetStatusDetail(entry.error || "鉴权失败，请检查 Token");
      } else if (entry.status === "offline") {
        setTargetStatus("offline");
        setTargetStatusDetail(entry.error || "无法连接到目标 Tuka 服务");
      }
    });
  }, [hasActiveTarget, reloadAll, targetsHydrated]);

  // Periodic quiet heartbeat while active target is online and Settings tab is visible.
  useEffect(() => {
    if (!targetsHydrated || !hasActiveTarget || targetStatus !== "online") return;
    let timerId: number | null = null;
    let cancelled = false;

    const clearTimer = () => {
      if (timerId !== null) {
        window.clearTimeout(timerId);
        timerId = null;
      }
    };

    const scheduleNext = () => {
      clearTimer();
      if (cancelled || targetStatusRef.current !== "online") return;
      if (typeof document !== "undefined" && document.hidden) return;
      const cached = getCachedTargetHealth(activeTargetRef.current);
      const waitMs = nextOnlineHealthCheckDelayMs(
        cached?.checkedAt,
        Date.now(),
        ONLINE_HEALTH_CHECK_INTERVAL_MS,
      );
      timerId = window.setTimeout(() => {
        timerId = null;
        if (cancelled || targetStatusRef.current !== "online") return;
        if (typeof document !== "undefined" && document.hidden) return;
        const latestCached = getCachedTargetHealth(activeTargetRef.current);
        if (
          shouldRefreshOnlineHealth(
            latestCached?.checkedAt,
            Date.now(),
            ONLINE_HEALTH_CHECK_INTERVAL_MS,
          )
        ) {
          runQuietHealthCheck();
        }
        scheduleNext();
      }, waitMs);
    };

    const onVisibilityChange = () => {
      if (document.hidden) {
        clearTimer();
      } else {
        scheduleNext();
      }
    };

    scheduleNext();
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => {
      cancelled = true;
      clearTimer();
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  }, [activeTargetKey, runQuietHealthCheck, targetStatus, targetsHydrated]);

  useEffect(() => {
    if (!targetsHydrated || !hasActiveTarget) return;
    const onRecover = () => {
      if (typeof document !== "undefined" && document.hidden) return;
      if (targetStatusRef.current === "offline") {
        reloadAll();
      } else if (targetStatusRef.current === "online") {
        const cached = getCachedTargetHealth(activeTargetRef.current);
        if (
          shouldRefreshOnlineHealth(
            cached?.checkedAt,
            Date.now(),
            FOREGROUND_HEALTH_RECHECK_MIN_AGE_MS,
          )
        ) {
          runQuietHealthCheck();
        }
      }
    };
    window.addEventListener("online", onRecover);
    window.addEventListener("focus", onRecover);
    window.addEventListener("pageshow", onRecover);
    document.addEventListener("visibilitychange", onRecover);
    return () => {
      window.removeEventListener("online", onRecover);
      window.removeEventListener("focus", onRecover);
      window.removeEventListener("pageshow", onRecover);
      document.removeEventListener("visibilitychange", onRecover);
    };
  }, [hasActiveTarget, reloadAll, runQuietHealthCheck, targetsHydrated]);

  useEffect(() => {
    if (!unbindConfirmOpen) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !feishuBusy) {
        setUnbindConfirmOpen(false);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [unbindConfirmOpen, feishuBusy]);

  useEffect(() => {
    if (typeof IntersectionObserver === "undefined") return;
    const elements = SECTION_IDS.map((id) => document.getElementById(id)).filter(
      (el): el is HTMLElement => Boolean(el),
    );
    if (elements.length === 0) return;

    const observer = new IntersectionObserver(
      (entries) => {
        const visible = entries
          .filter((entry) => entry.isIntersecting)
          .sort(
            (a, b) => a.boundingClientRect.top - b.boundingClientRect.top,
          );
        if (visible[0]?.target.id) {
          setActiveSection(visible[0].target.id as SectionId);
        }
      },
      { rootMargin: "-110px 0px -55% 0px", threshold: 0.05 },
    );

    elements.forEach((el) => observer.observe(el));
    return () => observer.disconnect();
  }, [hasActiveTarget]);

  const navItems: {
    id: SectionId;
    label: string;
    icon: typeof CpuChipIcon;
    badge?: string | number;
    dot?: boolean;
  }[] = [
    {
      id: "section-target",
      label: "Tuka 目标",
      icon: ServerStackIcon,
      dot: targetStatus === "online",
    },
    { id: "section-model", label: "默认模型", icon: CpuChipIcon },
    {
      id: "section-feishu",
      label: "飞书绑定",
      icon: LinkIcon,
      dot: feishuBound,
    },
    {
      id: "section-memories",
      label: "长期记忆",
      icon: BookmarkSquareIcon,
      badge: memories.length > 0 ? memories.length : undefined,
    },
    {
      id: "section-schedules",
      label: "定时任务",
      icon: ClockIcon,
      badge: schedules.length > 0 ? schedules.length : undefined,
    },
  ];

  const saveDefaultModel = async (model: AgentModel) => {
    if (model === currentDefault || savingModel) return;
    const target = activeTargetRef.current;
    setSavingModel(model);
    setModelError(null);
    try {
      const response = await tukaFetch(target, "settings", {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ defaultModel: model }),
      });
      const payload = (await response.json().catch(() => null)) as {
        defaultModel?: unknown;
        settings?: { defaultModel?: unknown } | null;
        error?: string;
        message?: string;
      } | null;
      if (!response.ok) {
        throw new Error(payload?.message || payload?.error || "保存默认模型失败");
      }
      if (activeTargetRef.current.id !== target.id) return;
      const next =
        parseAgentModel(payload?.settings?.defaultModel ?? payload?.defaultModel) ||
        model;
      setCurrentDefault(next);
      const nextChoice = chatModelDefaults[next];
      setSelectedChatModelId(nextChoice?.id || "");
      setSelectedThinkingLevel(nextChoice?.thinkingLevel || "high");
      setModelCatalog(null);
      setCatalogError(null);
      setModelChoiceSaved(false);
      recordTargetDefaultModel(target, next, { notify: true });
    } catch (error) {
      setModelError(error instanceof Error ? error.message : "保存默认模型失败");
    } finally {
      setSavingModel(null);
    }
  };

  useEffect(() => {
    return () => {
      if (modelChoiceSavedTimerRef.current !== null) {
        window.clearTimeout(modelChoiceSavedTimerRef.current);
      }
    };
  }, []);

  useEffect(() => {
    if (!targetsHydrated || !hasActiveTarget || targetStatus !== "online" || !models.includes(currentDefault)) {
      return;
    }
    catalogAbortRef.current?.abort();
    const controller = new AbortController();
    catalogAbortRef.current = controller;
    setCatalogLoading(true);
    setCatalogError(null);
    setModelCatalog(null);
    void tukaFetch(
      activeTarget,
      `model-catalog?provider=${encodeURIComponent(currentDefault)}`,
      {
        headers: { Accept: "application/json" },
        cache: "no-store",
        signal: controller.signal,
        timeoutMs: DEFAULT_TUKA_REQUEST_TIMEOUT_MS,
      },
    )
      .then(async (response) => {
        if (controller.signal.aborted) return;
        if (!response.ok) {
          const payload = (await response.json().catch(() => null)) as
            | { message?: string; error?: string }
            | null;
          throw new Error(payload?.message || payload?.error || "加载模型目录失败");
        }
        const payload = (await response.json().catch(() => null)) as
          | { models?: unknown; defaultModel?: unknown; source?: unknown }
          | null;
        const options: TukaModelOption[] = Array.isArray(payload?.models)
          ? payload.models.flatMap((item) => {
              if (!item || typeof item !== "object") return [];
              const rec = item as Record<string, unknown>;
              const id = typeof rec.id === "string" ? rec.id.trim() : "";
              if (!id) return [];
              return [{
                id,
                name: typeof rec.name === "string" ? rec.name : undefined,
                thinkingLevels: Array.isArray(rec.thinkingLevels)
                  ? rec.thinkingLevels.filter(
                      (v): v is string => typeof v === "string" && v.trim() !== "",
                    )
                  : undefined,
                defaultThinking:
                  typeof rec.defaultThinking === "string"
                    ? rec.defaultThinking
                    : undefined,
                advertisedDefaultThinking: typeof rec.advertisedDefaultThinking === "string" ? rec.advertisedDefaultThinking : undefined,
                inferred: rec.inferred === true,
              }];
            })
          : [];
        if (!controller.signal.aborted) {
          setModelCatalog({
            models: options,
            defaultModel:
              typeof payload?.defaultModel === "string"
                ? payload.defaultModel
                : undefined,
            source:
              typeof payload?.source === "string" ? payload.source : undefined,
          });
        }
      })
      .catch((error) => {
        if (controller.signal.aborted) return;
        setModelCatalog(null);
        setCatalogError(
          error instanceof Error ? error.message : "加载模型目录失败",
        );
      })
      .finally(() => {
        if (catalogAbortRef.current === controller) {
          catalogAbortRef.current = null;
          setCatalogLoading(false);
        }
      });
    return () => controller.abort();
  }, [activeTarget, currentDefault, models, targetStatus, targetsHydrated]);

  const saveModelChoice = async () => {
    if (savingModelChoice || savingModel) return;
    const target = activeTargetRef.current;
    const provider = currentDefault;
    setSavingModelChoice(true);
    setModelError(null);
    try {
      const response = await tukaFetch(target, "settings/model-choice", {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          provider,
          model: selectedChatModelId,
          thinkingLevel: selectedThinkingLevel,
        }),
      });
      const payload = (await response.json().catch(() => null)) as {
        chatModel?: unknown;
        provider?: unknown;
        error?: string;
        message?: string;
      } | null;
      if (!response.ok) {
        throw new Error(payload?.message || payload?.error || "保存模型设置失败");
      }
      const saved = parseAgentChatModel(payload?.chatModel);
      if (saved) {
        setChatModelDefaults((current) => ({
          ...current,
          [provider]: saved,
        }));
        if (activeTargetRef.current.id === target.id && currentDefault === provider) {
          setSelectedChatModelId(saved.id);
          setSelectedThinkingLevel(saved.thinkingLevel);
          setModelChoiceSaved(true);
          if (modelChoiceSavedTimerRef.current !== null) {
            window.clearTimeout(modelChoiceSavedTimerRef.current);
          }
          modelChoiceSavedTimerRef.current = window.setTimeout(() => {
            setModelChoiceSaved(false);
            modelChoiceSavedTimerRef.current = null;
          }, 2500);
        }
      }
    } catch (error) {
      setModelError(error instanceof Error ? error.message : "保存模型设置失败");
    } finally {
      setSavingModelChoice(false);
    }
  };

  const unbindFeishu = async () => {
    if (feishuBusy) return;
    setFeishuBusy(true);
    setFeishuActionError(null);
    try {
      const response = await tukaFetch(activeTarget, "feishu/bind", {
        method: "DELETE",
      });
      const payload = (await response.json().catch(() => null)) as {
        error?: string;
        message?: string;
        ok?: boolean;
      } | null;
      if (!response.ok) {
        throw new Error(payload?.message || payload?.error || "解除绑定失败");
      }
      setUnbindConfirmOpen(false);
      reloadAll();
    } catch (error) {
      setFeishuActionError(
        error instanceof Error ? error.message : "解除绑定失败",
      );
      setUnbindConfirmOpen(false);
    } finally {
      setFeishuBusy(false);
    }
  };

  const effectiveMode = effectiveConnectionMode(activeTarget);
  const selectedDefaultChatModel = chatModelDefaults[currentDefault] ?? null;
  const catalogOptions = currentDefault.startsWith("responses-") && modelCatalog?.source !== currentDefault
    ? []
    : modelCatalog?.models ?? [];
  const chatModelOptions: TukaModelOption[] =
    catalogOptions.length > 0
      ? catalogOptions
      : selectedDefaultChatModel
        ? [{
            id: selectedDefaultChatModel.id,
            thinkingLevels: selectedDefaultChatModel.thinkingLevels,
            defaultThinking: selectedDefaultChatModel.thinkingLevel,
          }]
        : selectedChatModelId
          ? [{ id: selectedChatModelId, thinkingLevels: [selectedThinkingLevel] }]
          : [];
  const selectedCatalogOption = chatModelOptions.find(
    (item) => item.id === selectedChatModelId,
  );
  const thinkingLevels = Array.from(
    new Set([
      ...(currentDefault.startsWith("responses-") ? selectedCatalogOption?.thinkingLevels ?? []
        : selectedCatalogOption?.thinkingLevels?.length
        ? selectedCatalogOption.thinkingLevels
        : selectedDefaultChatModel?.thinkingLevels?.length
          ? selectedDefaultChatModel.thinkingLevels
          : selectedThinkingLevel
            ? [selectedThinkingLevel]
            : []),
      "auto",
    ]),
  ).filter((level) => level !== "auto" || currentDefault !== "deepseek");

  const isModelChoiceDirty =
    Boolean(selectedChatModelId && selectedThinkingLevel) &&
    (selectedChatModelId !== (selectedDefaultChatModel?.id || "") ||
      selectedThinkingLevel !== (selectedDefaultChatModel?.thinkingLevel || ""));

  const targetManager = (
    <TukaTargetManagerModal
      open={targetModalOpen}
      onClose={() => setTargetModalOpen(false)}
      targets={targetState.targets}
      activeTargetId={targetState.activeTargetId}
      onSelectTarget={handleSelectTarget}
      onSaveTarget={upsertTarget}
      onDeleteTarget={deleteTarget}
    />
  );
  if (!hasActiveTarget) {
    return (
      <div className="min-h-screen bg-[#f7f8fb]">
        <SiteHeader />
        <main className="mx-auto max-w-2xl px-5 py-12">
          {targetsHydrated && (
            <section data-testid="settings.tukaTarget" className="rounded-2xl bg-white p-6 shadow-xs">
              <h1 className="text-lg font-semibold text-slate-900">尚未配置 Tuka 目标</h1>
              <p className="my-4 text-sm text-slate-500">连接实例后，即可设置模型、绑定飞书、管理长期记忆和定时任务。</p>
              <button
                type="button"
                onClick={() => setTargetModalOpen(true)}
                data-testid="settings.manageTargets"
                className="rounded-xl bg-[#5b49ce] px-4 py-2 text-sm font-semibold text-white hover:bg-[#4c3bb8]"
              >
                添加连接目标
              </button>
            </section>
          )}
          {targetManager}
        </main>
      </div>
    );
  }

  return (
    <div className="min-h-screen bg-[#f7f8fb]">
      <SiteHeader />

      {/* 移动端横向快捷导航 */}
      <div className="sticky top-16 z-20 border-b border-slate-200/80 bg-[#f7f8fb]/95 backdrop-blur-md lg:hidden">
        <nav
          aria-label="设置分组导航"
          className="flex items-center gap-1 overflow-x-auto px-3 py-2 [scrollbar-width:none] [&::-webkit-scrollbar]:hidden sm:gap-1.5 sm:px-4"
        >
          {navItems.map((item) => {
            const active = activeSection === item.id;
            return (
              <a
                key={item.id}
                href={`#${item.id}`}
                onClick={() => setActiveSection(item.id)}
                className={`inline-flex shrink-0 items-center gap-1 rounded-full px-2.5 py-1 text-[11px] font-medium transition-all sm:px-3 sm:py-1.5 sm:text-xs ${
                  active
                    ? "bg-[#5b49ce] text-white shadow-2xs"
                    : "border border-slate-200/80 bg-white text-slate-600 hover:text-slate-900"
                }`}
              >
                <span>{item.label}</span>
                {item.badge !== undefined && (
                  <span
                    className={`rounded-full px-1 text-[10px] tabular-nums ${
                      active
                        ? "bg-white/20 text-white"
                        : "bg-slate-100 text-slate-500"
                    }`}
                  >
                    {item.badge}
                  </span>
                )}
              </a>
            );
          })}
        </nav>
      </div>

      <main className="mx-auto max-w-6xl px-4 py-7 sm:px-6">
        <div className="mb-7">
          <h1 className="text-2xl font-bold tracking-tight text-slate-900">
            设置
          </h1>
          <p className="mt-1 text-sm text-slate-500">
            管理 Tuka 连接目标、AI 助手默认模型、飞书绑定、长期记忆与定时任务。
          </p>
        </div>

        <div className="lg:grid lg:grid-cols-[216px_minmax(0,1fr)] lg:items-start lg:gap-8">
          {/* 桌面端左侧粘性目录 */}
          <aside className="hidden lg:sticky lg:top-24 lg:block">
            <nav
              aria-label="设置分组目录"
              className="space-y-1 rounded-2xl border border-slate-200/80 bg-white p-2 shadow-xs"
            >
              {navItems.map((item) => {
                const Icon = item.icon;
                const active = activeSection === item.id;
                return (
                  <a
                    key={item.id}
                    href={`#${item.id}`}
                    onClick={() => setActiveSection(item.id)}
                    className={`flex items-center justify-between gap-2 rounded-xl px-3 py-2.5 text-sm font-medium transition-all ${
                      active
                        ? "bg-[#f3f1ff] text-[#5b49ce]"
                        : "text-slate-600 hover:bg-slate-50 hover:text-slate-900"
                    }`}
                  >
                    <span className="flex min-w-0 items-center gap-2.5">
                      <Icon
                        className={`h-[18px] w-[18px] shrink-0 ${
                          active ? "text-[#5b49ce]" : "text-slate-400"
                        }`}
                        aria-hidden="true"
                      />
                      <span className="truncate">{item.label}</span>
                    </span>
                    {item.badge !== undefined ? (
                      <span
                        className={`rounded-full px-2 py-0.5 text-[11px] font-semibold tabular-nums ${
                          active
                            ? "bg-white text-[#5b49ce]"
                            : "bg-slate-100 text-slate-500"
                        }`}
                      >
                        {item.badge}
                      </span>
                    ) : item.dot ? (
                      <span className="h-2 w-2 rounded-full bg-emerald-500" />
                    ) : null}
                  </a>
                );
              })}
            </nav>
          </aside>

          {/* 右侧内容区 */}
          <div className="min-w-0 space-y-10">
            {/* Tuka 连接目标 */}
            <section id="section-target" className="scroll-mt-32 lg:scroll-mt-24">
              <div>
                <h2 className="text-lg font-semibold text-slate-900">
                  Tuka 连接目标
                </h2>
                <p className="mt-1 text-sm text-slate-500">
                  AI 助手对话、模型配置、长期记忆和定时任务均连接到当前选中的 Tuka 实例。
                </p>
              </div>
              <div
                data-testid="settings.tukaTarget"
                className="mt-4 flex flex-col gap-4 rounded-2xl border border-slate-200/85 bg-white p-5 shadow-xs sm:flex-row sm:items-center sm:justify-between"
              >
                <div className="min-w-0">
                  <div className="flex flex-wrap items-center gap-2">
                    <span
                      className={`inline-flex items-center gap-1.5 rounded-full px-2.5 py-0.5 text-xs font-semibold ${
                        targetStatus === "online"
                          ? "bg-emerald-50 text-emerald-700 ring-1 ring-inset ring-emerald-200/70"
                          : targetStatus === "offline" || targetStatus === "auth_error"
                            ? "bg-rose-50 text-rose-700 ring-1 ring-inset ring-rose-200/70"
                            : "bg-amber-50 text-amber-700 ring-1 ring-inset ring-amber-200/70"
                      }`}
                    >
                      <span
                        className={`h-1.5 w-1.5 rounded-full ${
                          targetStatus === "online"
                            ? "bg-emerald-500"
                            : targetStatus === "offline" || targetStatus === "auth_error"
                              ? "bg-rose-500"
                              : "bg-amber-500"
                        }`}
                      />
                      {targetStatus === "online"
                        ? targetStatusDetail || "在线"
                        : targetStatus === "offline" || targetStatus === "auth_error"
                          ? targetStatusDetail || "连接异常"
                          : "检测中…"}
                    </span>
                    <span className="text-sm font-semibold text-slate-900">
                      {activeTarget.name}
                    </span>
                    <span className="rounded-full bg-[#f3f1ff] px-2 py-0.5 text-[11px] font-medium text-[#5b49ce]">
                      {effectiveMode === "direct" ? "浏览器直连" : "服务端代理"}
                    </span>
                  </div>
                  <p className="mt-1.5 truncate font-mono text-xs text-slate-500">
                    {displayTargetEndpoint(activeTarget)}
                  </p>
                </div>
                <div className="flex shrink-0 items-center gap-2 self-start sm:self-auto">
                  <button
                    type="button"
                    onClick={reloadAll}
                    disabled={targetStatus === "checking"}
                    data-testid="settings.retryTarget"
                    className="inline-flex items-center gap-1.5 rounded-xl border border-slate-200 bg-white px-3 py-2 text-xs font-semibold text-slate-700 transition-colors hover:bg-slate-50 disabled:opacity-60"
                  >
                    <ArrowPathIcon
                      className={`h-3.5 w-3.5 ${
                        targetStatus === "checking" ? "animate-spin" : ""
                      }`}
                      aria-hidden="true"
                    />
                    {targetStatus === "checking" ? "检测中…" : "重新检测"}
                  </button>
                  <button
                    type="button"
                    onClick={() => setTargetModalOpen(true)}
                    data-testid="settings.manageTargets"
                    className="rounded-xl bg-[#5b49ce] px-4 py-2 text-xs font-semibold text-white shadow-xs transition-colors hover:bg-[#4c3bb8]"
                  >
                    切换 / 管理目标
                  </button>
                </div>
              </div>
            </section>

            {/* 默认模型 */}
            <section id="section-model" className="scroll-mt-32 lg:scroll-mt-24">
              <div>
                <h2 className="text-lg font-semibold text-slate-900">
                  默认模型
                </h2>
                <p className="mt-1 text-sm text-slate-500">
                  写入当前 Tuka 实例全局配置，影响该实例所有用户与设备；仅对新对话及未单独覆盖的会话生效，已有对话的会话级选择不会被改写。
                </p>
              </div>
              <div
                className={`mt-4 grid grid-cols-1 gap-3 ${
                  models.length === 2 || models.length === 4
                    ? "sm:grid-cols-2"
                    : "sm:grid-cols-3"
                }`}
              >
                {models.map((model) => {
                  const selected = currentDefault === model;
                  const saving = savingModel === model;
                  return (
                    <button
                      key={model}
                      type="button"
                      onClick={() => void saveDefaultModel(model)}
                      disabled={savingModel !== null}
                      className={`group relative flex items-start gap-3 rounded-2xl border p-4 text-left transition-all disabled:cursor-wait ${
                        selected
                          ? "border-[#5b49ce] bg-[#f7f5ff] shadow-xs ring-1 ring-[#5b49ce]/20"
                          : "border-slate-200/85 bg-white shadow-2xs hover:border-[#cfc8f4] hover:bg-[#fbfaff]"
                      }`}
                    >
                      <span
                        className={`grid h-10 w-10 shrink-0 place-items-center rounded-xl border transition-colors ${
                          selected
                            ? "border-[#ded8fb] bg-white text-slate-900"
                            : "border-slate-100 bg-slate-50 text-slate-800 group-hover:bg-white"
                        }`}
                      >
                        <ModelLogo model={model} />
                      </span>
                      <span className="min-w-0 flex-1 pr-5">
                        <span
                          className={`block text-sm font-semibold ${
                            selected ? "text-[#5b49ce]" : "text-slate-900"
                          }`}
                        >
                          {displayNames[model] || modelLabel(model)}
                        </span>
                        {modelDescription(model) && (
                          <span className="mt-0.5 block text-xs leading-5 text-slate-500">
                            {modelDescription(model)}
                          </span>
                        )}
                      </span>
                      <span className="absolute top-3.5 right-3.5">
                        {saving ? (
                          <span className="text-[11px] font-medium text-slate-400">
                            保存中
                          </span>
                        ) : selected ? (
                          <span className="grid h-5 w-5 place-items-center rounded-full bg-[#5b49ce] text-white">
                            <CheckIcon
                              className="h-3.5 w-3.5 stroke-[2.5]"
                              aria-hidden="true"
                            />
                          </span>
                        ) : null}
                      </span>
                    </button>
                  );
                })}
              </div>
              <div className="mt-4 rounded-2xl border border-slate-200/85 bg-white p-5 shadow-2xs">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex items-center gap-2">
                    <h3 className="text-sm font-semibold text-slate-900">
                      {displayNames[currentDefault] || modelLabel(currentDefault)} 具体模型与思考强度
                    </h3>
                    {catalogLoading && (
                      <span className="text-xs text-slate-400">加载目录中…</span>
                    )}
                  </div>
                  {selectedDefaultChatModel && (
                    <span className="inline-flex items-center gap-1.5 rounded-full bg-slate-100 px-2.5 py-0.5 text-xs font-medium text-slate-600">
                      <span>当前生效</span>
                      <span className="font-mono text-slate-800">
                        {selectedDefaultChatModel.id}
                      </span>
                      <span>·</span>
                      <span>
                        {thinkingLevelLabel(selectedDefaultChatModel.thinkingLevel)}
                      </span>
                    </span>
                  )}
                </div>
                <div className="mt-4 grid grid-cols-1 gap-4 md:grid-cols-2">
                  <label className="flex flex-col gap-1.5 text-xs font-medium text-slate-600">
                    具体模型
                    <select
                      value={selectedChatModelId}
                      onChange={(event) => {
                        const nextId = event.target.value;
                        setSelectedChatModelId(nextId);
                        setModelChoiceSaved(false);
                        const option = chatModelOptions.find((item) => item.id === nextId);
                        if (option?.defaultThinking) {
                          setSelectedThinkingLevel(option.defaultThinking);
                        }
                      }}
                      disabled={catalogLoading || savingModelChoice || savingModel !== null}
                      aria-label="具体模型"
                      className="h-10 rounded-xl border border-slate-200 bg-white px-3 text-sm text-slate-800 outline-none transition-colors focus:border-[#5b49ce] focus:ring-2 focus:ring-[#5b49ce]/15 disabled:opacity-60"
                    >
                      {chatModelOptions.length === 0 && (
                        <option value={selectedChatModelId}>
                          {selectedChatModelId || "暂无可用模型"}
                        </option>
                      )}
                      {chatModelOptions.map((option) => (
                        <option key={option.id} value={option.id}>
                          {option.name && option.name !== option.id
                            ? `${option.name} (${option.id})`
                            : option.id}
                        </option>
                      ))}
                    </select>
                  </label>
                  <div className="flex flex-col gap-1.5">
                    <span className="text-xs font-medium text-slate-600">
                      思考强度
                    </span>
                    <div
                      role="radiogroup"
                      aria-label="思考强度"
                      className="flex flex-wrap items-center gap-1.5"
                    >
                      {thinkingLevels.map((level) => {
                        const active = selectedThinkingLevel === level;
                        return (
                          <button
                            key={level}
                            type="button"
                            role="radio"
                            aria-checked={active}
                            disabled={savingModelChoice || savingModel !== null}
                            onClick={() => {
                              setSelectedThinkingLevel(level);
                              setModelChoiceSaved(false);
                            }}
                            className={`h-10 min-w-[54px] flex-1 rounded-xl border px-3 text-xs font-semibold transition-all disabled:opacity-60 ${
                              active
                                ? "border-[#5b49ce] bg-[#f5f2ff] text-[#5b49ce] shadow-2xs"
                                : "border-slate-200 bg-white text-slate-600 hover:border-[#cfc8f4] hover:bg-[#fbfaff] hover:text-slate-900"
                            }`}
                          >
                            {thinkingLevelLabel(level, selectedCatalogOption)}{selectedCatalogOption?.inferred && level !== "auto" && "（推断）"}
                          </button>
                        );
                      })}
                    </div>
                  </div>
                </div>
                <div className="mt-4 flex flex-wrap items-center justify-between gap-3 border-t border-slate-100 pt-3.5">
                  <div className="flex flex-wrap items-center gap-2.5">
                    <button
                      type="button"
                      onClick={() => void saveModelChoice()}
                      disabled={
                        !isModelChoiceDirty ||
                        savingModelChoice ||
                        savingModel !== null
                      }
                      className="rounded-xl bg-[#5b49ce] px-4 py-2 text-xs font-semibold text-white shadow-2xs transition-colors hover:bg-[#4c3bb8] disabled:cursor-not-allowed disabled:bg-slate-100 disabled:text-slate-400 disabled:shadow-none"
                    >
                      {savingModelChoice ? "保存中…" : "保存模型与思考强度"}
                    </button>
                    {modelChoiceSaved && !isModelChoiceDirty && (
                      <span
                        role="status"
                        className="inline-flex items-center gap-1 text-xs font-medium text-emerald-600"
                      >
                        <CheckIcon className="h-3.5 w-3.5 stroke-[2.5]" aria-hidden="true" />
                        已保存并生效
                      </span>
                    )}
                    {isModelChoiceDirty && !savingModelChoice && (
                      <span className="text-xs text-slate-500">
                        有未保存的更改
                      </span>
                    )}
                  </div>
                  {catalogError && !catalogLoading && (
                    <span className="text-xs text-amber-600">
                      {catalogError}，仍可直接保存当前模型
                    </span>
                  )}
                </div>
              </div>
              {modelError && (
                <p className="mt-3 text-sm text-rose-600" role="alert">
                  {modelError}
                </p>
              )}
            </section>

            {/* 飞书绑定 */}
            <section id="section-feishu" className="scroll-mt-32 lg:scroll-mt-24">
              <div>
                <h2 className="text-lg font-semibold text-slate-900">
                  飞书绑定
                </h2>
                <p className="mt-1 text-sm text-slate-500">
                  在飞书私聊发送{" "}
                  <code className="rounded-md bg-slate-200/70 px-1.5 py-0.5 font-mono text-xs text-slate-700">
                    /bind
                  </code>
                  。绑定后定时任务结果会发送到已绑定的飞书私聊。
                </p>
              </div>
              <div className="mt-4 flex flex-col gap-4 rounded-2xl border border-slate-200/85 bg-white p-5 shadow-xs sm:flex-row sm:items-center sm:justify-between">
                <div className="min-w-0">
                  <div className="flex flex-wrap items-center gap-2">
                    <span
                      className={`inline-flex items-center gap-1.5 rounded-full px-2.5 py-0.5 text-xs font-semibold ${
                        feishuBound
                          ? "bg-emerald-50 text-emerald-700 ring-1 ring-inset ring-emerald-200/70"
                          : "bg-slate-100 text-slate-600"
                      }`}
                    >
                      <span
                        className={`h-1.5 w-1.5 rounded-full ${
                          feishuBound ? "bg-emerald-500" : "bg-slate-400"
                        }`}
                      />
                      {feishuBound ? "已绑定" : "未绑定"}
                    </span>
                    <span className="text-sm font-medium text-slate-800">
                      {feishuBound
                        ? "已关联当前 Tuka 实例"
                        : "尚未绑定飞书账号"}
                    </span>
                  </div>
                  {feishuBound && feishuOpenId ? (
                    <p className="mt-2 text-xs text-slate-500">
                      飞书 Open ID：
                      <span className="ml-1 inline-block rounded-md bg-slate-100 px-2 py-0.5 font-mono text-slate-700 break-all">
                        {feishuOpenId}
                      </span>
                    </p>
                  ) : null}
                </div>
                {feishuBound ? (
                  <button
                    type="button"
                    onClick={() => setUnbindConfirmOpen(true)}
                    disabled={feishuBusy}
                    className="shrink-0 self-start rounded-xl border border-rose-200 bg-rose-50/70 px-3.5 py-2 text-xs font-semibold text-rose-600 transition-colors hover:bg-rose-100/80 disabled:opacity-60 sm:self-auto"
                  >
                    {feishuBusy ? "解绑中…" : "解除绑定"}
                  </button>
                ) : null}
              </div>
              {(feishuError || feishuActionError) && (
                <p className="mt-3 text-sm text-rose-600" role="alert">
                  {feishuActionError || feishuError}
                </p>
              )}
            </section>

            {/* 长期记忆 */}
            <div id="section-memories" className="scroll-mt-32 lg:scroll-mt-24">
              <MemoriesManager
                key={activeTarget.id}
                notes={memories}
                enabled={memoriesEnabled}
                loading={memoriesLoading}
                loadError={memoriesError}
                activeTarget={activeTarget}
                onReload={reloadMemories}
                onUpsertNote={handleUpsertMemory}
                onRemoveNote={handleRemoveMemory}
              />
            </div>

            {/* 定时任务 */}
            <div id="section-schedules" className="scroll-mt-32 lg:scroll-mt-24">
              <SchedulesManager
                schedules={schedules}
                loadError={schedulesError}
                feishuBound={feishuBound}
                activeTarget={activeTarget}
                onReload={reloadAll}
              />
            </div>
          </div>
        </div>

        {/* 解除飞书绑定确认弹窗 */}
        {unbindConfirmOpen && (
          <div
            className="fixed inset-0 z-50 flex items-center justify-center bg-slate-900/40 p-4 backdrop-blur-[2px]"
            role="alertdialog"
            aria-modal="true"
            aria-label="解除飞书绑定"
            onClick={() => {
              if (!feishuBusy) setUnbindConfirmOpen(false);
            }}
          >
            <div
              className="w-full max-w-sm rounded-2xl border border-slate-200/80 bg-white p-6 shadow-2xl"
              onClick={(event) => event.stopPropagation()}
            >
              <h2 className="text-base font-semibold text-slate-900">
                解除飞书绑定
              </h2>
              <p className="mt-2 text-sm leading-6 text-slate-600">
                确定解除绑定
                {feishuOpenId ? (
                  <>
                    {" "}
                    <span className="font-mono font-medium text-slate-900 break-all">
                      {feishuOpenId}
                    </span>{" "}
                  </>
                ) : null}
                ？可随时在飞书私聊发送{" "}
                <code className="rounded bg-slate-100 px-1 font-mono text-xs">
                  /bind
                </code>{" "}
                重新绑定。
              </p>
              <div className="mt-5 flex justify-end gap-2">
                <button
                  type="button"
                  onClick={() => setUnbindConfirmOpen(false)}
                  disabled={feishuBusy}
                  className="rounded-xl border border-slate-200 px-4 py-2 text-sm font-medium text-slate-700 transition-colors hover:bg-slate-50 disabled:opacity-50"
                >
                  取消
                </button>
                <button
                  type="button"
                  onClick={() => void unbindFeishu()}
                  disabled={feishuBusy}
                  className="rounded-xl bg-rose-600 px-4 py-2 text-sm font-medium text-white shadow-xs transition-colors hover:bg-rose-700 disabled:opacity-50"
                >
                  {feishuBusy ? "解绑中…" : "确认解绑"}
                </button>
              </div>
            </div>
          </div>
        )}

        {targetManager}
      </main>
    </div>
  );
}
