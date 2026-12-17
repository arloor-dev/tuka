import { useEffect, useState } from "react";
import {
  ArrowPathIcon,
  CheckCircleIcon,
  PencilSquareIcon,
  PlusIcon,
  ServerStackIcon,
  TrashIcon,
  XMarkIcon,
} from "@heroicons/react/24/outline";

import {
  deriveTargetName,
  displayTargetEndpoint,
  effectiveConnectionMode,
  normalizeTukaBaseUrl,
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
      label: entry.requiresLogin ? "需登录" : "鉴权失败",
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

interface EditorState {
  id: string | null;
  connectUri: string;
  name: string;
  baseUrl: string;
  token: string;
  connectionMode: TukaConnectionMode;
}

const emptyEditor = (): EditorState => ({
  id: null,
  connectUri: "",
  name: "",
  baseUrl: "",
  token: "",
  connectionMode: "auto",
});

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
  const [testing, setTesting] = useState(false);
  const [testResult, setTestResult] = useState<TukaTargetTestResult | null>(null);
  const { healthMap, probingAll, refreshAll } = useAllTargetsHealth(
    targets,
    open && !editing,
  );

  useEffect(() => {
    if (!open) {
      setEditing(null);
      setFormError(null);
      setTestResult(null);
      return;
    }
    if (initialImportUri) {
      const parsed = parseTukaConnectUri(initialImportUri);
      if (parsed) {
        setEditing({
          id: null,
          connectUri: initialImportUri,
          name: parsed.name,
          baseUrl: parsed.baseUrl,
          token: parsed.token,
          connectionMode: "auto",
        });
      }
    }
  }, [open, initialImportUri]);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        if (editing) {
          setEditing(null);
          setFormError(null);
          setTestResult(null);
        } else {
          onClose();
        }
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [open, editing, onClose]);

  if (!open) return null;

  const openAdd = () => {
    setEditing(emptyEditor());
    setFormError(null);
    setTestResult(null);
  };

  const openEdit = (target: TukaTarget) => {
    setEditing({
      id: target.id,
      connectUri: "",
      name: target.name,
      baseUrl: target.baseUrl,
      token: target.token,
      connectionMode: target.connectionMode,
    });
    setFormError(null);
    setTestResult(null);
  };

  const handleConnectUriChange = (value: string) => {
    if (!editing) return;
    const parsed = parseTukaConnectUri(value);
    if (parsed) {
      setEditing({
        ...editing,
        connectUri: value,
        baseUrl: parsed.baseUrl,
        token: parsed.token || editing.token,
        name: editing.name.trim() || parsed.name,
      });
      setFormError(null);
      setTestResult(null);
    } else {
      setEditing({ ...editing, connectUri: value });
    }
  };

  const runTest = async () => {
    if (!editing || testing) return;
    const normalizedUrl = normalizeTukaBaseUrl(editing.baseUrl);
    if (!normalizedUrl) {
      setFormError("请先输入有效的 http(s):// 地址");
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
        isDefault: false,
        connectionMode: editing.connectionMode,
        createdAt: Date.now(),
      };
      const result = await testTukaTarget(candidate);
      setTestResult(result);
    } finally {
      setTesting(false);
    }
  };

  const handleSave = () => {
    if (!editing) return;
    const normalizedUrl = normalizeTukaBaseUrl(editing.baseUrl);
    if (!normalizedUrl) {
      setFormError("请输入有效的 http(s):// 地址，例如 https://tuka.arloor.com");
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
      setTestResult(null);
      onClose();
    } catch (error) {
      setFormError(error instanceof Error ? error.message : "保存目标失败");
    }
  };

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-slate-900/45 p-4 backdrop-blur-[2px]"
      role="dialog"
      aria-modal="true"
      aria-label="Tuka 连接目标"
      data-testid="tuka.targetModal"
      onClick={onClose}
    >
      <div
        className="flex max-h-[88vh] w-full max-w-lg flex-col overflow-hidden rounded-2xl border border-slate-200/90 bg-white shadow-2xl"
        onClick={(event) => event.stopPropagation()}
      >
        <div className="flex items-center justify-between border-b border-slate-100 px-5 py-4">
          <div className="flex items-center gap-2.5">
            <span className="grid h-8 w-8 place-items-center rounded-xl bg-[#f3f1ff] text-[#5b49ce]">
              <ServerStackIcon className="h-4 w-4" aria-hidden="true" />
            </span>
            <div>
              <h2 className="text-base font-semibold text-slate-900">
                {editing
                  ? editing.id
                    ? "编辑 Tuka 目标"
                    : "添加 Tuka 目标"
                  : "Tuka 连接目标"}
              </h2>
              <p className="text-xs text-slate-500">
                {editing
                  ? "支持手动填写地址与 Token，或直接粘贴 tuka://connect 配对链接"
                  : "选择 AI 助手连接的 Tuka 实例，切换后会话与设置会同步切换"}
              </p>
            </div>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="关闭弹窗"
            className="rounded-lg p-1.5 text-slate-400 transition-colors hover:bg-slate-100 hover:text-slate-700"
          >
            <XMarkIcon className="h-5 w-5" />
          </button>
        </div>

        <div className="flex-1 overflow-y-auto px-5 py-4">
          {!editing ? (
            <div className="space-y-2.5">
              {targets.map((target) => {
                const selected = target.id === activeTargetId;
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
                          {target.isDefault && (
                            <span className="rounded-full bg-slate-100 px-2 py-0.5 text-[10px] font-medium text-slate-600">
                              默认
                            </span>
                          )}
                          <span className="rounded-full bg-[#f3f1ff] px-2 py-0.5 text-[10px] font-medium text-[#5b49ce]">
                            {target.token.startsWith("t2.") ? "端到端加密" : effectiveMode === "direct" ? "浏览器直连" : "服务端代理"}
                          </span>
                          <span
                            data-testid={`tuka.target.${target.id}.status`}
                            className={`rounded-full px-2 py-0.5 text-[10px] font-medium ${badge.pillClass}`}
                          >
                            {badge.label}
                          </span>
                        </span>
                        <span className="mt-0.5 block truncate font-mono text-xs text-slate-500">
                          {displayTargetEndpoint(target)}
                        </span>
                        {isUnhealthy && health?.error && (
                          <span className="mt-1 block truncate text-[11px] text-rose-600">
                            {health.error}
                          </span>
                        )}
                      </span>
                    </button>
                    {!target.isDefault && (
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
                          title="删除"
                          className="rounded-lg p-1.5 text-slate-400 transition-colors hover:bg-rose-50 hover:text-rose-600"
                        >
                          <TrashIcon className="h-4 w-4" />
                        </button>
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
          ) : (
            <div className="space-y-4">
              <div>
                <label className="block text-xs font-medium text-slate-700">
                  粘贴配对链接（可选，自动填充下方字段）
                </label>
                <input
                  type="text"
                  value={editing.connectUri}
                  onChange={(e) => handleConnectUriChange(e.target.value)}
                  placeholder="tuka://connect?v=2&url=...&pair=..."
                  data-testid="tuka.editor.connectUri"
                  className="mt-1.5 w-full rounded-xl border border-slate-200 px-3 py-2 font-mono text-xs text-slate-800 outline-none transition-all focus:border-[#5b49ce] focus:ring-3 focus:ring-[#5b49ce]/15"
                />
              </div>

              <div>
                <label className="block text-xs font-medium text-slate-700">
                  名称
                </label>
                <input
                  type="text"
                  value={editing.name}
                  onChange={(e) => setEditing({ ...editing, name: e.target.value })}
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
                  {editing.token.startsWith("t2.") ? "端到端加密 · 设备凭据" : "Bearer Token"}
                </label>
                <input
                  type="password"
                  readOnly={editing.token.startsWith("t2.")}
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
                  {editing.token.startsWith("t2.") ? "端到端加密 · 浏览器直连中继" : "连接方式"}
                </label>
                <div className={editing.token.startsWith("t2.") ? "hidden" : "mt-1.5 grid grid-cols-3 gap-2"}>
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
                  自动判断：公网/内网穿透地址走 Web 服务端代理（免 CORS 配置），本机 localhost/127.0.0.1 走浏览器直连。
                </p>
              </div>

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
              <button
                type="button"
                onClick={() => void runTest()}
                disabled={testing}
                data-testid="tuka.editor.test"
                className="rounded-xl border border-slate-200 bg-white px-3.5 py-2 text-xs font-semibold text-slate-700 transition-colors hover:bg-slate-100 disabled:opacity-60"
              >
                {testing ? "测试中…" : "测试连接"}
              </button>
              <div className="flex items-center gap-2">
                <button
                  type="button"
                  onClick={() => {
                    setEditing(null);
                    setFormError(null);
                    setTestResult(null);
                  }}
                  className="rounded-xl border border-slate-200 bg-white px-3.5 py-2 text-sm font-medium text-slate-700 transition-colors hover:bg-slate-50"
                >
                  返回
                </button>
                <button
                  type="button"
                  onClick={handleSave}
                  data-testid="tuka.editor.save"
                  className="rounded-xl bg-[#5b49ce] px-4 py-2 text-sm font-medium text-white shadow-xs transition-colors hover:bg-[#4c3bb8]"
                >
                  保存并切换
                </button>
              </div>
            </>
          )}
        </div>
      </div>
    </div>
  );
}
