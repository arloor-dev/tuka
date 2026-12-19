import { useEffect, useState } from "react";
import {
  ArrowPathIcon,
  CheckCircleIcon,
  GlobeAltIcon,
  PencilSquareIcon,
  PlusIcon,
  ServerStackIcon,
  ShieldCheckIcon,
  TrashIcon,
  XMarkIcon,
} from "@heroicons/react/24/outline";

import {
  deriveTargetName,
  displayTargetEndpoint,
  effectiveConnectionMode,
  isRelayV2Target,
  normalizeTukaBaseUrl,
  parseRelayEndpointInfo,
  parseTukaConnectUri,
  type TukaConnectionMode,
  type TukaTarget,
} from "~/lib/tuka-targets";
import { testTukaTarget, type TukaTargetTestResult } from "~/lib/tuka-client";
import {
  useAllTargetsHealth,
  type TukaTargetHealthEntry,
} from "~/lib/tuka-health";

interface TukaTargetManagerModalProps {
  open: boolean;
  onClose: () => void;
  targets: TukaTarget[];
  activeTargetId: string;
  onSelectTarget: (id: string) => void;
  onSaveTarget: (input: {
    id?: string | null;
    name: string;
    baseUrl: string;
    token: string;
    connectionMode: TukaConnectionMode;
    activate: boolean;
  }) => void;
  onDeleteTarget: (id: string) => void;
  initialImportUri?: string | null;
}

function targetHealthBadge(entry?: TukaTargetHealthEntry): {
  dotClass: string;
  pillClass: string;
  label: string;
} {
  if (!entry || entry.status === "checking") {
    return {
      dotClass: "bg-amber-400 animate-pulse",
      pillClass: "bg-amber-50 text-amber-700 ring-1 ring-inset ring-amber-200/80",
      label: "检测中…",
    };
  }
  if (entry.status === "online") {
    const latency =
      typeof entry.latencyMs === "number" && entry.latencyMs > 0
        ? ` · ${entry.latencyMs}ms`
        : "";
    return {
      dotClass: "bg-emerald-500",
      pillClass:
        "bg-emerald-50 text-emerald-700 ring-1 ring-inset ring-emerald-200/80",
      label: `在线${latency}`,
    };
  }
  if (entry.status === "auth_error") {
    return {
      dotClass: "bg-rose-500",
      pillClass: "bg-rose-50 text-rose-700 ring-1 ring-inset ring-rose-200/80",
      label: "鉴权失败",
    };
  }
  if (entry.status === "offline") {
    return {
      dotClass: "bg-rose-500",
      pillClass: "bg-rose-50 text-rose-700 ring-1 ring-inset ring-rose-200/80",
      label: "离线",
    };
  }
  return {
    dotClass: "bg-slate-300",
    pillClass: "bg-slate-100 text-slate-600",
    label: "未检测",
  };
}

type EditorMode = "pair" | "manual";

interface ParsedV2Pair {
  raw: string;
  baseUrl: string;
  token: string;
  defaultName: string;
  relayHost: string;
  fingerprint: string;
}

interface EditorState {
  id: string | null;
  mode: EditorMode;
  connectUri: string;
  parsedPair: ParsedV2Pair | null;
  pairError: string | null;
  autoFilledName: string | null;
  name: string;
  baseUrl: string;
  token: string;
  connectionMode: TukaConnectionMode;
}

const emptyEditor = (): EditorState => ({
  id: null,
  mode: "pair",
  connectUri: "",
  parsedPair: null,
  pairError: null,
  autoFilledName: null,
  name: "",
  baseUrl: "",
  token: "",
  connectionMode: "auto",
});

function formatFingerprintTwoLines(fingerprint: string): string {
  if (fingerprint.length === 64) {
    return `${fingerprint.slice(0, 32)}\n${fingerprint.slice(32)}`;
  }
  return fingerprint;
}

function buildEditorFromImportUri(rawUri: string): EditorState {
  const parsed = parseTukaConnectUri(rawUri);
  if (!parsed) {
    return {
      ...emptyEditor(),
      connectUri: rawUri,
      pairError: "配对链接格式无效，请检查是否完整复制了 tuka://connect 链接",
    };
  }
  if (parsed.version === "2") {
    const info = parseRelayEndpointInfo(parsed.baseUrl);
    if (!info) {
      return {
        ...emptyEditor(),
        connectUri: rawUri,
        pairError: "配对链接中的中继地址无效",
      };
    }
    return {
      id: null,
      mode: "pair",
      connectUri: rawUri,
      parsedPair: {
        raw: rawUri.trim(),
        baseUrl: parsed.baseUrl,
        token: parsed.token,
        defaultName: parsed.name,
        relayHost: info.host,
        fingerprint: info.fingerprint,
      },
      pairError: null,
      autoFilledName: parsed.name,
      name: parsed.name,
      baseUrl: parsed.baseUrl,
      token: parsed.token,
      connectionMode: "direct",
    };
  }
  return {
    id: null,
    mode: "manual",
    connectUri: "",
    parsedPair: null,
    pairError: null,
    autoFilledName: parsed.name,
    name: parsed.name,
    baseUrl: parsed.baseUrl,
    token: parsed.token,
    connectionMode: "auto",
  };
}

export function TukaTargetManagerModal({
  open,
  onClose,
  targets,
  activeTargetId,
  onSelectTarget,
  onSaveTarget,
  onDeleteTarget,
  initialImportUri,
}: TukaTargetManagerModalProps) {
  const [editing, setEditing] = useState<EditorState | null>(null);
  const [formError, setFormError] = useState<string | null>(null);
  const [formInfo, setFormInfo] = useState<string | null>(null);
  const [testing, setTesting] = useState(false);
  const [pairing, setPairing] = useState(false);
  const [testResult, setTestResult] = useState<TukaTargetTestResult | null>(null);
  const { healthMap, probingAll, refreshAll } = useAllTargetsHealth(
    targets,
    open && !editing,
  );

  useEffect(() => {
    if (!open) {
      setEditing(null);
      setFormError(null);
      setFormInfo(null);
      setTestResult(null);
      setPairing(false);
      return;
    }
    if (initialImportUri) {
      setEditing(buildEditorFromImportUri(initialImportUri));
      setFormError(null);
      setFormInfo(null);
      setTestResult(null);
    }
  }, [open, initialImportUri]);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        if (editing) {
          if (pairing) return;
          setEditing(null);
          setFormError(null);
          setFormInfo(null);
          setTestResult(null);
        } else {
          onClose();
        }
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [open, editing, pairing, onClose]);

  if (!open) return null;

  const openAdd = () => {
    setEditing(emptyEditor());
    setFormError(null);
    setFormInfo(null);
    setTestResult(null);
  };

  const openEdit = (target: TukaTarget) => {
    const relay = isRelayV2Target(target);
    setEditing({
      id: target.id,
      mode: relay ? "pair" : "manual",
      connectUri: "",
      parsedPair: null,
      pairError: null,
      autoFilledName: null,
      name: target.name,
      baseUrl: target.baseUrl,
      token: target.token,
      connectionMode: target.connectionMode,
    });
    setFormError(null);
    setFormInfo(null);
    setTestResult(null);
  };

  const handleConnectUriChange = (value: string) => {
    if (!editing) return;
    const trimmed = value.trim();
    setFormError(null);
    setFormInfo(null);
    setTestResult(null);

    if (!trimmed) {
      setEditing({
        ...editing,
        connectUri: value,
        parsedPair: null,
        pairError: null,
      });
      return;
    }

    // Keep the previously generated one-time device credential when only whitespace changed.
    if (editing.parsedPair && editing.parsedPair.raw === trimmed) {
      setEditing({ ...editing, connectUri: value, pairError: null });
      return;
    }

    const parsed = parseTukaConnectUri(trimmed);
    if (!parsed) {
      setEditing({
        ...editing,
        connectUri: value,
        parsedPair: null,
        pairError: "配对链接格式无效，请完整复制 tuka://connect 链接",
      });
      return;
    }

    if (parsed.version === "2") {
      const info = parseRelayEndpointInfo(parsed.baseUrl);
      if (!info) {
        setEditing({
          ...editing,
          connectUri: value,
          parsedPair: null,
          pairError: "配对链接中的中继地址无效",
        });
        return;
      }
      if (editing.id) {
        const existingInfo = parseRelayEndpointInfo(editing.baseUrl);
        if (existingInfo && existingInfo.fingerprint !== info.fingerprint) {
          setEditing({
            ...editing,
            connectUri: value,
            parsedPair: null,
            pairError:
              "该配对链接属于另一台设备（设备指纹不匹配），如需连接新设备请返回后添加新目标",
          });
          return;
        }
      }
      const shouldAutofillName =
        !editing.id &&
        (!editing.name.trim() || editing.autoFilledName === editing.name.trim());
      setEditing({
        ...editing,
        connectUri: value,
        parsedPair: {
          raw: trimmed,
          baseUrl: parsed.baseUrl,
          token: parsed.token,
          defaultName: parsed.name,
          relayHost: info.host,
          fingerprint: info.fingerprint,
        },
        pairError: null,
        autoFilledName: shouldAutofillName ? parsed.name : editing.autoFilledName,
        name: shouldAutofillName ? parsed.name : editing.name,
      });
      return;
    }

    // Legacy v=1 direct/LAN link pasted in Pair tab.
    if (!editing.id) {
      setEditing({
        ...editing,
        mode: "manual",
        connectUri: "",
        parsedPair: null,
        pairError: null,
        baseUrl: parsed.baseUrl,
        token: parsed.token,
        name: editing.name.trim() || parsed.name,
        connectionMode: "auto",
      });
      setFormInfo("已识别局域网 / HTTP(S) 直连链接，已自动切换到「手动连接」并预填。");
    } else {
      setEditing({
        ...editing,
        connectUri: value,
        parsedPair: null,
        pairError: "当前为端到端加密中继目标，请粘贴公网中继（v=2）配对链接",
      });
    }
  };

  const needsProxyToken = editing?.mode === "manual" && !editing.token.trim() &&
    effectiveConnectionMode({ ...editing, baseUrl: normalizeTukaBaseUrl(editing.baseUrl) }) === "proxy";

  const runTest = async () => {
    if (!editing || testing || editing.mode === "pair") return;
    const normalizedUrl = normalizeTukaBaseUrl(editing.baseUrl);
    if (!normalizedUrl) {
      setFormError("请先输入有效的 http(s):// 地址");
      return;
    }
    if (needsProxyToken) {
      setFormError("使用服务端代理时，请填写目标实例的访问 Token。");
      return;
    }
    if (parseRelayEndpointInfo(normalizedUrl)) {
      setFormError("公网中继地址需通过配对链接添加，请切换到「配对连接」标签页");
      return;
    }
    setFormError(null);
    setTestResult(null);
    setTesting(true);
    try {
      const candidate: TukaTarget = {
        id: editing.id || "test-candidate",
        name: editing.name.trim() || deriveTargetName(normalizedUrl),
        baseUrl: normalizedUrl,
        token: editing.token.trim(),
        connectionMode: editing.connectionMode,
        createdAt: Date.now(),
      };
      const result = await testTukaTarget(candidate);
      setTestResult(result);
    } finally {
      setTesting(false);
    }
  };

  const handleSave = async () => {
    if (!editing || pairing) return;
    setFormError(null);

    if (editing.mode === "pair") {
      // Edit mode without a new pairing link -> rename only.
      if (editing.id && !editing.parsedPair) {
        const nextName = editing.name.trim();
        if (!nextName) {
          setFormError("请输入目标名称");
          return;
        }
        onSaveTarget({
          id: editing.id,
          name: nextName,
          baseUrl: editing.baseUrl,
          token: editing.token,
          connectionMode: "direct",
          activate: true,
        });
        setEditing(null);
        setFormError(null);
        setFormInfo(null);
        setTestResult(null);
        onClose();
        return;
      }

      const pair = editing.parsedPair;
      if (!pair) {
        setFormError("请先粘贴有效的公网中继配对链接");
        return;
      }

      const resolvedName = editing.name.trim() || pair.defaultName || pair.relayHost;
      setPairing(true);
      try {
        const candidate: TukaTarget = {
          id: editing.id || "pair-candidate",
          name: resolvedName,
          baseUrl: pair.baseUrl,
          token: pair.token,
          connectionMode: "direct",
          createdAt: Date.now(),
        };
        const result = await testTukaTarget(candidate);
        if (!result.ok) {
          setFormError(result.error || "端到端配对失败，请确认目标在线且配对码未过期");
          return;
        }
        onSaveTarget({
          id: editing.id,
          name: resolvedName,
          baseUrl: pair.baseUrl,
          token: pair.token,
          connectionMode: "direct",
          activate: true,
        });
        setEditing(null);
        setFormError(null);
        setFormInfo(null);
        setTestResult(null);
        onClose();
      } catch (error) {
        setFormError(error instanceof Error ? error.message : "端到端配对失败");
      } finally {
        setPairing(false);
      }
      return;
    }

    const normalizedUrl = normalizeTukaBaseUrl(editing.baseUrl);
    if (!normalizedUrl) {
      setFormError("请输入有效的 http(s):// 地址，例如 https://tuka.arloor.com");
      return;
    }
    if (needsProxyToken) {
      setFormError("使用服务端代理时，请填写目标实例的访问 Token。");
      return;
    }
    if (parseRelayEndpointInfo(normalizedUrl)) {
      setFormError("公网中继地址需通过配对链接添加，请切换到「配对连接」标签页");
      return;
    }
    try {
      onSaveTarget({
        id: editing.id,
        name: editing.name.trim() || deriveTargetName(normalizedUrl),
        baseUrl: normalizedUrl,
        token: editing.token.trim(),
        connectionMode: editing.connectionMode,
        activate: true,
      });
      setEditing(null);
      setFormError(null);
      setFormInfo(null);
      setTestResult(null);
      onClose();
    } catch (error) {
      setFormError(error instanceof Error ? error.message : "保存目标失败");
    }
  };

  const existingRelayInfo =
    editing?.id && editing.mode === "pair"
      ? parseRelayEndpointInfo(editing.baseUrl)
      : null;

  const modalTitle = !editing
    ? "Tuka 连接目标"
    : editing.id
      ? editing.mode === "pair"
        ? "编辑加密中继目标"
        : "编辑 Tuka 目标"
      : "添加 Tuka 目标";

  const modalSubtitle = !editing
    ? "选择 AI 助手连接的 Tuka 实例，切换后会话与设置会同步切换"
    : editing.id && editing.mode === "pair"
      ? "可修改显示名称，或在授权被撤销后粘贴新配对链接原地重新配对"
      : "推荐通过公网中继配对链接接入（端到端加密），也支持手动直连";

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-slate-900/45 p-4 backdrop-blur-[2px]"
      role="dialog"
      aria-modal="true"
      aria-label="Tuka 连接目标"
      data-testid="tuka.targetModal"
      onClick={() => {
        if (!pairing) onClose();
      }}
    >
      <div
        className="flex max-h-[88vh] w-full max-w-lg flex-col overflow-hidden rounded-2xl border border-slate-200/90 bg-white shadow-2xl"
        onClick={(event) => event.stopPropagation()}
      >
        <div className="flex items-center justify-between border-b border-slate-100 px-5 py-4">
          <div className="flex items-center gap-2.5">
            <span className="grid h-8 w-8 place-items-center rounded-xl bg-[#f3f1ff] text-[#5b49ce]">
              {editing?.mode === "pair" ? (
                <ShieldCheckIcon className="h-4 w-4" aria-hidden="true" />
              ) : (
                <ServerStackIcon className="h-4 w-4" aria-hidden="true" />
              )}
            </span>
            <div>
              <h2 className="text-base font-semibold text-slate-900">
                {modalTitle}
              </h2>
              <p className="text-xs text-slate-500">{modalSubtitle}</p>
            </div>
          </div>
          <button
            type="button"
            onClick={onClose}
            disabled={pairing}
            aria-label="关闭弹窗"
            className="rounded-lg p-1.5 text-slate-400 transition-colors hover:bg-slate-100 hover:text-slate-700 disabled:opacity-40"
          >
            <XMarkIcon className="h-5 w-5" />
          </button>
        </div>

        <div className="flex-1 overflow-y-auto px-5 py-4">
          {!editing ? (
            <div className="space-y-2.5">
              {targets.length === 0 && (
                <div className="rounded-xl border border-dashed border-slate-300 px-4 py-6 text-center text-xs text-slate-500">
                  尚未添加 Tuka 目标。点击右上角「添加」，粘贴配对链接或手动填写地址与 Token。
                </div>
              )}
              {targets.map((target) => {
                const selected = target.id === activeTargetId;
                const relayV2 = isRelayV2Target(target);
                const relayInfo = relayV2
                  ? parseRelayEndpointInfo(target.baseUrl)
                  : null;
                const effectiveMode = effectiveConnectionMode(target);
                const health = healthMap[target.id];
                const badge = targetHealthBadge(health);
                const isUnhealthy =
                  health?.status === "offline" || health?.status === "auth_error";
                return (
                  <div
                    key={target.id}
                    data-testid={`tuka.target.${target.id}`}
                    className={`flex items-center gap-3 rounded-xl border p-3.5 transition-all ${
                      selected
                        ? isUnhealthy
                          ? "border-rose-300 bg-rose-50/40 ring-1 ring-rose-200/70"
                          : "border-[#5b49ce] bg-[#f7f5ff] ring-1 ring-[#5b49ce]/20"
                        : "border-slate-200/85 bg-white hover:border-slate-300"
                    }`}
                  >
                    <button
                      type="button"
                      onClick={() => {
                        onSelectTarget(target.id);
                        onClose();
                      }}
                      className="flex min-w-0 flex-1 items-start gap-3 text-left"
                    >
                      <span
                        className={`mt-1.5 h-2.5 w-2.5 shrink-0 rounded-full ${badge.dotClass}`}
                        title={badge.label}
                      />
                      <span className="min-w-0 flex-1">
                        <span className="flex flex-wrap items-center gap-1.5">
                          <span className="truncate text-sm font-semibold text-slate-900">
                            {target.name}
                          </span>
                          {selected && (
                            <span className="rounded-full bg-[#5b49ce] px-2 py-0.5 text-[10px] font-medium text-white">
                              当前
                            </span>
                          )}
                          <span className="inline-flex items-center gap-1 rounded-full bg-[#f3f1ff] px-2 py-0.5 text-[10px] font-medium text-[#5b49ce]">
                            {relayV2 && (
                              <ShieldCheckIcon
                                className="h-3 w-3"
                                aria-hidden="true"
                              />
                            )}
                            {relayV2
                              ? "端到端加密"
                              : effectiveMode === "direct"
                                ? "浏览器直连"
                                : "服务端代理"}
                          </span>
                          <span
                            data-testid={`tuka.target.${target.id}.status`}
                            className={`rounded-full px-2 py-0.5 text-[10px] font-medium ${badge.pillClass}`}
                          >
                            {badge.label}
                          </span>
                          {health?.status === "online" &&
                            health.capabilities?.features?.mcpTools && (
                              <span
                                className="rounded-full bg-slate-100 px-2 py-0.5 text-[10px] font-medium text-slate-600 ring-1 ring-inset ring-slate-200/80"
                                title="此实例支持 MCP 工具；MCP 服务配置需在托管该实例的本机桌面端管理"
                              >
                                MCP（本机桌面管理）
                              </span>
                            )}
                        </span>
                        <span
                          className="mt-0.5 block truncate font-mono text-xs text-slate-500"
                          title={
                            relayInfo
                              ? `${relayInfo.host} · 设备指纹 ${relayInfo.fingerprint}`
                              : target.baseUrl || undefined
                          }
                        >
                          {displayTargetEndpoint(target)}
                        </span>
                        {isUnhealthy && health?.error && (
                          <span className="mt-1 block truncate text-[11px] text-rose-600">
                            {health.error}
                          </span>
                        )}
                      </span>
                    </button>
                    <div className="flex shrink-0 items-center gap-1">
                      <button
                        type="button"
                        onClick={() => openEdit(target)}
                        aria-label={`编辑 ${target.name}`}
                        title="编辑"
                        className="rounded-lg p-1.5 text-slate-400 transition-colors hover:bg-slate-100 hover:text-slate-700"
                      >
                        <PencilSquareIcon className="h-4 w-4" />
                      </button>
                      <button
                        type="button"
                        onClick={() => onDeleteTarget(target.id)}
                        aria-label={`删除 ${target.name}`}
                        title="移除"
                        className="rounded-lg p-1.5 text-slate-400 transition-colors hover:bg-rose-50 hover:text-rose-600"
                      >
                        <TrashIcon className="h-4 w-4" />
                      </button>
                    </div>
                  </div>
                );
              })}
            </div>
          ) : (
            <div className="space-y-4">
              {!editing.id && (
                <div
                  role="tablist"
                  aria-label="添加方式"
                  className="grid grid-cols-2 gap-1 rounded-xl border border-slate-200/80 bg-slate-50 p-1"
                >
                  <button
                    type="button"
                    role="tab"
                    aria-selected={editing.mode === "pair"}
                    data-testid="tuka.editor.tab.pair"
                    onClick={() => {
                      setEditing({ ...editing, mode: "pair" });
                      setFormError(null);
                      setFormInfo(null);
                      setTestResult(null);
                    }}
                    className={`inline-flex items-center justify-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-medium transition-all ${
                      editing.mode === "pair"
                        ? "bg-white text-[#5b49ce] shadow-xs ring-1 ring-slate-200/80"
                        : "text-slate-600 hover:text-slate-900"
                    }`}
                  >
                    <ShieldCheckIcon className="h-3.5 w-3.5" aria-hidden="true" />
                    配对连接（推荐）
                  </button>
                  <button
                    type="button"
                    role="tab"
                    aria-selected={editing.mode === "manual"}
                    data-testid="tuka.editor.tab.manual"
                    onClick={() => {
                      setEditing({
                        ...editing,
                        mode: "manual",
                        token: editing.token.startsWith("t2.") ? "" : editing.token,
                        baseUrl: parseRelayEndpointInfo(editing.baseUrl)
                          ? ""
                          : editing.baseUrl,
                      });
                      setFormError(null);
                      setFormInfo(null);
                      setTestResult(null);
                    }}
                    className={`inline-flex items-center justify-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-medium transition-all ${
                      editing.mode === "manual"
                        ? "bg-white text-slate-900 shadow-xs ring-1 ring-slate-200/80"
                        : "text-slate-600 hover:text-slate-900"
                    }`}
                  >
                    <GlobeAltIcon className="h-3.5 w-3.5" aria-hidden="true" />
                    手动直连
                  </button>
                </div>
              )}

              {editing.mode === "pair" ? (
                editing.id ? (
                  <>
                    <div>
                      <label className="block text-xs font-medium text-slate-700">
                        名称
                      </label>
                      <input
                        type="text"
                        value={editing.name}
                        onChange={(e) =>
                          setEditing({ ...editing, name: e.target.value })
                        }
                        placeholder="例如：我的台式机 Tuka"
                        data-testid="tuka.editor.name"
                        className="mt-1.5 w-full rounded-xl border border-slate-200 px-3 py-2 text-sm text-slate-900 outline-none transition-all focus:border-[#5b49ce] focus:ring-3 focus:ring-[#5b49ce]/15"
                      />
                    </div>

                    {existingRelayInfo && (
                      <div className="space-y-2 rounded-xl border border-slate-200/90 bg-slate-50/75 p-3.5">
                        <div className="flex items-center gap-1.5 text-xs font-semibold text-slate-800">
                          <ShieldCheckIcon
                            className="h-4 w-4 text-[#5b49ce]"
                            aria-hidden="true"
                          />
                          端到端加密 · 浏览器直连中继
                        </div>
                        <div className="flex items-center justify-between gap-2 text-xs">
                          <span className="text-slate-500">中继节点</span>
                          <span className="font-mono text-slate-800">
                            {existingRelayInfo.host}
                          </span>
                        </div>
                        <div>
                          <span className="block text-xs text-slate-500">
                            目标设备指纹
                          </span>
                          <pre className="mt-1 overflow-x-auto rounded-lg border border-slate-200/80 bg-white px-2.5 py-1.5 font-mono text-[11px] leading-relaxed text-slate-700">
                            {formatFingerprintTwoLines(existingRelayInfo.fingerprint)}
                          </pre>
                        </div>
                        <p className="text-[11px] text-slate-500">
                          使用独立设备凭据经浏览器直连中继建立端到端加密通道，不经过 Web 服务端代理。
                        </p>
                      </div>
                    )}

                    <div className="space-y-2 rounded-xl border border-slate-200/90 bg-slate-50/60 p-3.5">
                      <div className="flex items-center justify-between gap-2">
                        <label className="text-xs font-medium text-slate-700">
                          重新配对（可选）
                        </label>
                        {editing.connectUri && (
                          <button
                            type="button"
                            onClick={() => handleConnectUriChange("")}
                            className="text-xs text-slate-500 hover:text-slate-800"
                          >
                            清空
                          </button>
                        )}
                      </div>
                      <p className="text-[11px] text-slate-500">
                        当目标端撤销本设备授权或重置密钥后，粘贴新配对链接即可原地更新凭据。
                      </p>
                      <input
                        type="text"
                        value={editing.connectUri}
                        onChange={(e) => handleConnectUriChange(e.target.value)}
                        placeholder="粘贴新的 tuka://connect?v=2... 配对链接"
                        data-testid="tuka.editor.connectUri"
                        className="w-full rounded-xl border border-slate-200 bg-white px-3 py-2 font-mono text-xs text-slate-800 outline-none transition-all focus:border-[#5b49ce] focus:ring-3 focus:ring-[#5b49ce]/15"
                      />
                      {editing.pairError && (
                        <p className="text-xs text-rose-600">{editing.pairError}</p>
                      )}
                      {editing.parsedPair && (
                        <p className="flex items-center gap-1.5 text-xs text-emerald-700">
                          <CheckCircleIcon
                            className="h-4 w-4 shrink-0"
                            aria-hidden="true"
                          />
                          已识别同一设备的新配对码（{editing.parsedPair.relayHost}），点击下方按钮立即完成重新配对。
                        </p>
                      )}
                    </div>
                  </>
                ) : (
                  <>
                    <p className="text-xs leading-relaxed text-slate-500">
                      在目标桌面端「设置 → 远程访问 → 公网中继」或命令行运行{" "}
                      <code className="rounded bg-slate-100 px-1 py-0.5 font-mono text-[11px] text-slate-700">
                        tukad pair
                      </code>{" "}
                      生成一次性配对链接并粘贴到下方（若贴入局域网直连链接会自动切到手动直连）。
                    </p>

                    <div>
                      <div className="flex items-center justify-between gap-2">
                        <label className="block text-xs font-medium text-slate-700">
                          配对链接 <span className="text-rose-500">*</span>
                        </label>
                        {editing.connectUri && (
                          <button
                            type="button"
                            onClick={() => handleConnectUriChange("")}
                            className="text-xs text-slate-500 hover:text-slate-800"
                          >
                            清空
                          </button>
                        )}
                      </div>
                      <input
                        type="text"
                        value={editing.connectUri}
                        onChange={(e) => handleConnectUriChange(e.target.value)}
                        placeholder="tuka://connect?v=2&url=...&pair=..."
                        data-testid="tuka.editor.connectUri"
                        className="mt-1.5 w-full rounded-xl border border-slate-200 px-3 py-2 font-mono text-xs text-slate-800 outline-none transition-all focus:border-[#5b49ce] focus:ring-3 focus:ring-[#5b49ce]/15"
                      />
                      {editing.pairError && (
                        <p className="mt-1.5 text-xs text-rose-600">
                          {editing.pairError}
                        </p>
                      )}
                    </div>

                    {editing.parsedPair && (
                      <>
                        <div className="space-y-2 rounded-xl border border-[#5b49ce]/25 bg-[#f7f5ff] p-3.5">
                          <div className="flex items-center gap-1.5 text-xs font-semibold text-[#4c3bb8]">
                            <ShieldCheckIcon
                              className="h-4 w-4"
                              aria-hidden="true"
                            />
                            已识别端到端加密中继
                          </div>
                          <div className="flex items-center justify-between gap-2 text-xs">
                            <span className="text-slate-500">中继节点</span>
                            <span className="font-mono text-slate-800">
                              {editing.parsedPair.relayHost}
                            </span>
                          </div>
                          <div>
                            <span className="block text-xs text-slate-500">
                              目标设备指纹（供核对）
                            </span>
                            <pre className="mt-1 overflow-x-auto rounded-lg border border-[#5b49ce]/15 bg-white/90 px-2.5 py-1.5 font-mono text-[11px] leading-relaxed text-slate-700">
                              {formatFingerprintTwoLines(
                                editing.parsedPair.fingerprint,
                              )}
                            </pre>
                          </div>
                          <p className="text-[11px] leading-relaxed text-slate-600">
                            浏览器直接与目标设备端到端加密通信（不经 Web 服务端代理）。配对码为一次性，配对成功后可在目标端「已配对设备」中单独撤销。
                          </p>
                        </div>

                        <div>
                          <label className="block text-xs font-medium text-slate-700">
                            名称
                          </label>
                          <input
                            type="text"
                            value={editing.name}
                            onChange={(e) =>
                              setEditing({ ...editing, name: e.target.value })
                            }
                            placeholder="例如：我的台式机 Tuka"
                            data-testid="tuka.editor.name"
                            className="mt-1.5 w-full rounded-xl border border-slate-200 px-3 py-2 text-sm text-slate-900 outline-none transition-all focus:border-[#5b49ce] focus:ring-3 focus:ring-[#5b49ce]/15"
                          />
                        </div>
                      </>
                    )}
                  </>
                )
              ) : (
                <>
                  {formInfo && (
                    <p className="rounded-xl border border-[#5b49ce]/25 bg-[#f7f5ff] px-3 py-2 text-xs text-[#4c3bb8]">
                      {formInfo}
                    </p>
                  )}

                  <div>
                    <label className="block text-xs font-medium text-slate-700">
                      名称
                    </label>
                    <input
                      type="text"
                      value={editing.name}
                      onChange={(e) =>
                        setEditing({ ...editing, name: e.target.value })
                      }
                      placeholder="例如：我的台式机 Tuka"
                      data-testid="tuka.editor.name"
                      className="mt-1.5 w-full rounded-xl border border-slate-200 px-3 py-2 text-sm text-slate-900 outline-none transition-all focus:border-[#5b49ce] focus:ring-3 focus:ring-[#5b49ce]/15"
                    />
                  </div>

                  <div>
                    <label className="block text-xs font-medium text-slate-700">
                      Tuka 地址 <span className="text-rose-500">*</span>
                    </label>
                    <input
                      type="url"
                      value={editing.baseUrl}
                      onChange={(e) => {
                        setEditing({ ...editing, baseUrl: e.target.value });
                        setTestResult(null);
                      }}
                      placeholder="https://tuka.arloor.com 或 http://127.0.0.1:18789"
                      data-testid="tuka.editor.url"
                      className="mt-1.5 w-full rounded-xl border border-slate-200 px-3 py-2 font-mono text-sm text-slate-900 outline-none transition-all focus:border-[#5b49ce] focus:ring-3 focus:ring-[#5b49ce]/15"
                    />
                  </div>

                  <div>
                    <label className="block text-xs font-medium text-slate-700">
                      Bearer Token
                    </label>
                    <input
                      type="password"
                      value={editing.token}
                      onChange={(e) => {
                        setEditing({ ...editing, token: e.target.value });
                        setTestResult(null);
                      }}
                      placeholder="输入 Tuka 远程访问 Token"
                      data-testid="tuka.editor.token"
                      className="mt-1.5 w-full rounded-xl border border-slate-200 px-3 py-2 font-mono text-sm text-slate-900 outline-none transition-all focus:border-[#5b49ce] focus:ring-3 focus:ring-[#5b49ce]/15"
                    />
                  </div>

                  <div>
                    <label className="block text-xs font-medium text-slate-700">
                      连接方式
                    </label>
                    <div className="mt-1.5 grid grid-cols-3 gap-2">
                      {(
                        [
                          { value: "auto", label: "自动判断" },
                          { value: "proxy", label: "服务端代理" },
                          { value: "direct", label: "浏览器直连" },
                        ] as const
                      ).map((opt) => (
                        <button
                          key={opt.value}
                          type="button"
                          onClick={() => {
                            setEditing({ ...editing, connectionMode: opt.value });
                            setTestResult(null);
                          }}
                          className={`rounded-xl border px-3 py-2 text-xs font-medium transition-all ${
                            editing.connectionMode === opt.value
                              ? "border-[#5b49ce] bg-[#f3f1ff] text-[#5b49ce]"
                              : "border-slate-200 bg-white text-slate-600 hover:border-slate-300"
                          }`}
                        >
                          {opt.label}
                        </button>
                      ))}
                    </div>
                    <p className="mt-1 text-[11px] text-slate-500">
                      自动模式下本机地址直连，其他地址走服务端代理。代理仅支持公网地址，需经网站转发实例 Token。局域网请选择浏览器直连。
                    </p>
                  </div>
                </>
              )}

              {formError && (
                <p className="rounded-xl border border-rose-200 bg-rose-50 px-3 py-2 text-xs text-rose-600">
                  {formError}
                </p>
              )}

              {testResult && (
                <div
                  data-testid="tuka.editor.testResult"
                  className={`flex items-start gap-2 rounded-xl border px-3 py-2 text-xs ${
                    testResult.ok
                      ? "border-emerald-200 bg-emerald-50 text-emerald-700"
                      : "border-rose-200 bg-rose-50 text-rose-600"
                  }`}
                >
                  {testResult.ok && (
                    <CheckCircleIcon className="mt-0.5 h-4 w-4 shrink-0" />
                  )}
                  <span>
                    {testResult.ok
                      ? `连接成功！模式：${testResult.mode || "unknown"}，版本：${testResult.version || "dev"}${
                          testResult.modelCount !== undefined
                            ? `，可用模型：${testResult.modelCount} 个`
                            : ""
                        }`
                      : testResult.error || "连接失败"}
                  </span>
                </div>
              )}
            </div>
          )}
        </div>

        <div className="flex items-center justify-between border-t border-slate-100 bg-slate-50/70 px-5 py-3.5">
          {!editing ? (
            <>
              <div className="flex items-center gap-2">
                <button
                  type="button"
                  onClick={openAdd}
                  data-testid="tuka.addTarget"
                  className="inline-flex items-center gap-1.5 rounded-xl bg-[#5b49ce] px-4 py-2 text-sm font-medium text-white shadow-xs transition-colors hover:bg-[#4c3bb8]"
                >
                  <PlusIcon className="h-4 w-4" />
                  添加目标
                </button>
                <button
                  type="button"
                  onClick={refreshAll}
                  disabled={probingAll}
                  data-testid="tuka.refreshTargetsHealth"
                  className="inline-flex items-center gap-1.5 rounded-xl border border-slate-200 bg-white px-3 py-2 text-xs font-medium text-slate-700 transition-colors hover:bg-slate-50 disabled:opacity-60"
                >
                  <ArrowPathIcon
                    className={`h-3.5 w-3.5 ${probingAll ? "animate-spin" : ""}`}
                    aria-hidden="true"
                  />
                  {probingAll ? "检测中…" : "刷新状态"}
                </button>
              </div>
              <button
                type="button"
                onClick={onClose}
                className="rounded-xl border border-slate-200 bg-white px-4 py-2 text-sm font-medium text-slate-700 transition-colors hover:bg-slate-50"
              >
                关闭
              </button>
            </>
          ) : (
            <>
              <div>
                {editing.mode === "manual" && (
                  <button
                    type="button"
                    onClick={() => void runTest()}
                    disabled={testing}
                    data-testid="tuka.editor.test"
                    className="rounded-xl border border-slate-200 bg-white px-3.5 py-2 text-xs font-semibold text-slate-700 transition-colors hover:bg-slate-100 disabled:opacity-60"
                  >
                    {testing ? "测试中…" : "测试连接"}
                  </button>
                )}
              </div>
              <div className="flex items-center gap-2">
                <button
                  type="button"
                  disabled={pairing}
                  onClick={() => {
                    setEditing(null);
                    setFormError(null);
                    setFormInfo(null);
                    setTestResult(null);
                  }}
                  className="rounded-xl border border-slate-200 bg-white px-3.5 py-2 text-sm font-medium text-slate-700 transition-colors hover:bg-slate-50 disabled:opacity-50"
                >
                  返回
                </button>
                <button
                  type="button"
                  onClick={() => void handleSave()}
                  disabled={
                    pairing ||
                    (editing.mode === "pair" && !editing.id && !editing.parsedPair)
                  }
                  data-testid="tuka.editor.save"
                  className="rounded-xl bg-[#5b49ce] px-4 py-2 text-sm font-medium text-white shadow-xs transition-colors hover:bg-[#4c3bb8] disabled:opacity-50"
                >
                  {editing.mode === "pair"
                    ? pairing
                      ? "配对中…"
                      : editing.id
                        ? editing.parsedPair
                          ? "重新配对并切换"
                          : "保存名称"
                        : "配对并切换"
                    : "保存并切换"}
                </button>
              </div>
            </>
          )}
        </div>
      </div>
    </div>
  );
}
