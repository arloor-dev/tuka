import { useRevalidator } from "react-router";
import { useEffect, useState } from "react";
import { PlayIcon, PlusIcon } from "@heroicons/react/24/outline";

import { useToast } from "~/components/ui/toaster";
import { tukaFetch } from "~/lib/tuka-client";
import type { TukaTarget } from "~/lib/tuka-targets";

export interface ScheduleItem {
  id: number;
  name: string;
  prompt: string;
  scheduleKind: "daily" | "weekdays" | "weekly" | string;
  timeOfDay: string;
  weekday?: number | null;
  timezone: string;
  enabled: boolean;
  scheduleLabel: string;
  lastRunAt?: string;
  nextRunAt?: string;
  lastStatus?: string;
  lastError?: string;
  createdAt: string;
  updatedAt: string;
}

const WEEKDAYS = [
  { value: 1, label: "周一" },
  { value: 2, label: "周二" },
  { value: 3, label: "周三" },
  { value: 4, label: "周四" },
  { value: 5, label: "周五" },
  { value: 6, label: "周六" },
  { value: 0, label: "周日" },
];

const KINDS = [
  { value: "daily", label: "每天" },
  { value: "weekdays", label: "工作日" },
  { value: "weekly", label: "每周" },
] as const;

const HOURS = Array.from({ length: 24 }, (_, hour) => hour);
const MINUTES = Array.from({ length: 60 }, (_, minute) => minute);

function padClockPart(value: number): string {
  return String(value).padStart(2, "0");
}

function splitTimeOfDay(value: string): { hour: number; minute: number } {
  const [hourText = "8", minuteText = "30"] = value.split(":");
  const hour = Number.parseInt(hourText, 10);
  const minute = Number.parseInt(minuteText, 10);
  return {
    hour: Number.isInteger(hour) && hour >= 0 && hour <= 23 ? hour : 8,
    minute: Number.isInteger(minute) && minute >= 0 && minute <= 59 ? minute : 30,
  };
}

function TimeOfDaySelect({
  value,
  onChange,
}: {
  value: string;
  onChange: (next: string) => void;
}) {
  const clock = splitTimeOfDay(value);
  const selectClass =
    "rounded-xl border border-slate-200 bg-white px-3 py-2 text-sm tabular-nums outline-none transition-all focus:border-[#5b49ce] focus:ring-3 focus:ring-[#5b49ce]/15";
  return (
    <div className="mt-1.5 flex items-center gap-2" data-testid="schedules.form.time">
      <select
        aria-label="小时"
        value={clock.hour}
        onChange={(event) => {
          onChange(`${padClockPart(Number(event.target.value))}:${padClockPart(clock.minute)}`);
        }}
        className={selectClass}
      >
        {HOURS.map((hour) => (
          <option key={hour} value={hour}>
            {padClockPart(hour)}
          </option>
        ))}
      </select>
      <span className="text-sm font-medium text-slate-400">:</span>
      <select
        aria-label="分钟"
        value={clock.minute}
        onChange={(event) => {
          onChange(`${padClockPart(clock.hour)}:${padClockPart(Number(event.target.value))}`);
        }}
        className={selectClass}
      >
        {MINUTES.map((minute) => (
          <option key={minute} value={minute}>
            {padClockPart(minute)}
          </option>
        ))}
      </select>
    </div>
  );
}

interface FormState {
  name: string;
  prompt: string;
  scheduleKind: string;
  timeOfDay: string;
  weekday: number;
  enabled: boolean;
}

const SCHEDULE_TIMEZONE = "Asia/Shanghai";

export function nextMinuteTimeOfDay(now: Date = new Date()): string {
  const next = new Date(now.getTime() + 60_000);
  const parts = new Intl.DateTimeFormat("en-GB", {
    timeZone: SCHEDULE_TIMEZONE,
    hour: "2-digit",
    minute: "2-digit",
    hourCycle: "h23",
  }).formatToParts(next);
  const hour = parts.find((part) => part.type === "hour")?.value ?? "08";
  const minute = parts.find((part) => part.type === "minute")?.value ?? "30";
  return `${hour.padStart(2, "0")}:${minute.padStart(2, "0")}`;
}

const SCHEDULE_NAME_MAX = 40;
const COPY_NAME_SUFFIX = " 副本";

const emptyForm = (): FormState => ({
  name: "",
  prompt: "",
  scheduleKind: "weekdays",
  timeOfDay: nextMinuteTimeOfDay(),
  weekday: 1,
  enabled: true,
});

function copiedScheduleName(name: string, maxLength = SCHEDULE_NAME_MAX): string {
  const keep = Math.max(0, maxLength - COPY_NAME_SUFFIX.length);
  return `${name.slice(0, keep)}${COPY_NAME_SUFFIX}`;
}

function formatClock(value?: string): string {
  if (!value) return "尚未安排";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return value;
  return date.toLocaleString("zh-CN", { hour12: false });
}

function statusMeta(status?: string): { label: string; className: string } {
  switch (status) {
    case "success":
      return {
        label: "上次成功",
        className: "bg-emerald-50 text-emerald-700 ring-1 ring-inset ring-emerald-200/70",
      };
    case "error":
      return {
        label: "上次失败",
        className: "bg-rose-50 text-rose-700 ring-1 ring-inset ring-rose-200/70",
      };
    case "running":
      return {
        label: "执行中",
        className: "bg-[#f3f1ff] text-[#5b49ce] ring-1 ring-inset ring-[#ded8fb]",
      };
    case "skipped":
      return {
        label: "已跳过",
        className: "bg-amber-50 text-amber-700 ring-1 ring-inset ring-amber-200/70",
      };
    default:
      return {
        label: "未执行",
        className: "bg-slate-100 text-slate-600",
      };
  }
}

function ToggleSwitch({
  checked,
  disabled,
  onChange,
  label,
}: {
  checked: boolean;
  disabled?: boolean;
  onChange: (next: boolean) => void;
  label: string;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      disabled={disabled}
      onClick={() => onChange(!checked)}
      className={`relative inline-flex h-6 w-11 shrink-0 items-center rounded-full transition-colors ${
        checked ? "bg-[#5b49ce]" : "bg-slate-300"
      } disabled:cursor-not-allowed disabled:opacity-50`}
    >
      <span
        className={`inline-block h-5 w-5 rounded-full bg-white shadow-xs transition-transform ${
          checked ? "translate-x-5" : "translate-x-0.5"
        }`}
      />
    </button>
  );
}

interface SchedulesManagerProps {
  schedules: ScheduleItem[];
  loadError: string | null;
  feishuBound: boolean;
  activeTarget: TukaTarget;
  onReload?: () => void;
}

export function SchedulesManager({
  schedules,
  loadError,
  feishuBound,
  activeTarget,
  onReload,
}: SchedulesManagerProps) {
  const revalidator = useRevalidator();
  const refresh = () => {
    if (onReload) onReload();
    else revalidator.revalidate();
  };
  const { addToast } = useToast();
  const [formOpen, setFormOpen] = useState(false);
  const [editingId, setEditingId] = useState<number | null>(null);
  const [form, setForm] = useState<FormState>(emptyForm);
  const [submitting, setSubmitting] = useState(false);
  const [deleteTarget, setDeleteTarget] = useState<ScheduleItem | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [togglingId, setTogglingId] = useState<number | null>(null);
  const [timeEdited, setTimeEdited] = useState(false);
  const [runningIds, setRunningIds] = useState<number[]>([]);

  const editing = editingId !== null;

  useEffect(() => {
    if (!formOpen && !deleteTarget) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      if (submitting || deleting) return;
      setFormOpen(false);
      setEditingId(null);
      setDeleteTarget(null);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [formOpen, deleteTarget, submitting, deleting]);

  const openCreate = () => {
    setEditingId(null);
    setTimeEdited(false);
    setForm({ ...emptyForm(), enabled: feishuBound });
    setFormOpen(true);
  };

  const openEdit = (item: ScheduleItem) => {
    setEditingId(item.id);
    setTimeEdited(true);
    setForm({
      name: item.name,
      prompt: item.prompt,
      scheduleKind: item.scheduleKind,
      timeOfDay: item.timeOfDay,
      weekday: item.weekday ?? 1,
      enabled: item.enabled,
    });
    setFormOpen(true);
  };

  const openCopy = (item: ScheduleItem) => {
    setEditingId(null);
    setTimeEdited(true);
    setForm({
      name: copiedScheduleName(item.name),
      prompt: item.prompt,
      scheduleKind: item.scheduleKind,
      timeOfDay: item.timeOfDay,
      weekday: item.weekday ?? 1,
      enabled: feishuBound && item.enabled,
    });
    setFormOpen(true);
  };

  const closeForm = () => {
    if (submitting) return;
    setFormOpen(false);
    setEditingId(null);
  };

  const payload = () => ({
    name: form.name.trim(),
    prompt: form.prompt.trim(),
    scheduleKind: form.scheduleKind,
    timeOfDay: !editing && !timeEdited ? nextMinuteTimeOfDay() : form.timeOfDay,
    weekday: form.scheduleKind === "weekly" ? form.weekday : undefined,
    enabled: form.enabled,
  });

  const submit = async () => {
    if (submitting) return;
    if (!form.name.trim() || !form.prompt.trim()) {
      addToast({ title: "请填写任务名称和指令", type: "error" });
      return;
    }
    if (form.enabled && !feishuBound) {
      addToast({ title: "启用定时任务前请先绑定飞书", type: "error" });
      return;
    }
    setSubmitting(true);
    try {
      const path = editing ? `schedules/${editingId}` : "schedules";
      const response = await tukaFetch(activeTarget, path, {
        method: editing ? "PUT" : "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(payload()),
      });
      const body = (await response.json().catch(() => null)) as
        | { message?: string; error?: string }
        | null;
      if (!response.ok) {
        addToast({
          title: body?.message || body?.error || "保存失败，请稍后重试。",
          type: "error",
        });
        return;
      }
      addToast({ title: editing ? "定时任务已更新" : "定时任务已创建", type: "success" });
      setFormOpen(false);
      setEditingId(null);
      refresh();
    } catch (error) {
      console.error("保存定时任务失败:", error);
      addToast({ title: "网络异常，保存失败。", type: "error" });
    } finally {
      setSubmitting(false);
    }
  };

  const toggleEnabled = async (item: ScheduleItem, enabled: boolean) => {
    if (togglingId || (enabled && !feishuBound)) {
      if (enabled && !feishuBound) {
        addToast({ title: "请先绑定飞书，结果会发送到飞书私聊。", type: "error" });
      }
      return;
    }
    setTogglingId(item.id);
    try {
      const response = await tukaFetch(activeTarget, `schedules/${item.id}`, {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          name: item.name,
          prompt: item.prompt,
          scheduleKind: item.scheduleKind,
          timeOfDay: item.timeOfDay,
          weekday: item.scheduleKind === "weekly" ? item.weekday : undefined,
          enabled,
        }),
      });
      const body = (await response.json().catch(() => null)) as
        | { message?: string; error?: string }
        | null;
      if (!response.ok) {
        addToast({
          title: body?.message || body?.error || "更新失败，请稍后重试。",
          type: "error",
        });
        return;
      }
      refresh();
    } catch (error) {
      console.error("切换定时任务失败:", error);
      addToast({ title: "网络异常，更新失败。", type: "error" });
    } finally {
      setTogglingId(null);
    }
  };

  const runNow = async (item: ScheduleItem) => {
    if (runningIds.includes(item.id) || item.lastStatus === "running") return;
    if (!feishuBound) {
      addToast({ title: "请先绑定飞书，结果会发送到飞书私聊。", type: "error" });
      return;
    }
    setRunningIds((current) => current.includes(item.id) ? current : [...current, item.id]);
    try {
      const response = await tukaFetch(activeTarget, `schedules/${item.id}/run`, {
        method: "POST",
      });
      const body = (await response.json().catch(() => null)) as
        | { message?: string; error?: string }
        | null;
      if (!response.ok) {
        addToast({
          title: body?.message || body?.error || "执行失败，请稍后重试。",
          type: "error",
        });
        return;
      }
      addToast({ title: "已开始执行，完成后会发到飞书。", type: "success" });
      refresh();
      for (let attempt = 0; attempt < 120; attempt += 1) {
        await new Promise((resolve) => setTimeout(resolve, 5000));
        const poll = await tukaFetch(activeTarget, `schedules/${item.id}`, {
          method: "GET",
        });
        if (!poll.ok) break;
        const payload = (await poll.json().catch(() => null)) as
          | { schedule?: ScheduleItem }
          | null;
        const status = payload?.schedule?.lastStatus;
        if (status && status !== "running") {
          refresh();
          if (status === "success") {
            addToast({ title: `「${item.name}」执行完成`, type: "success" });
          } else {
            addToast({
              title: payload?.schedule?.lastError || `「${item.name}」执行失败`,
              type: "error",
            });
          }
          break;
        }
      }
    } catch (error) {
      console.error("执行定时任务失败:", error);
      addToast({ title: "网络异常，执行失败。", type: "error" });
    } finally {
      setRunningIds((current) => current.filter((id) => id !== item.id));
      refresh();
    }
  };

  const confirmDelete = async () => {
    if (!deleteTarget || deleting) return;
    setDeleting(true);
    try {
      const response = await tukaFetch(activeTarget, `schedules/${deleteTarget.id}`, {
        method: "DELETE",
      });
      if (!response.ok && response.status !== 404) {
        const body = (await response.json().catch(() => null)) as
          | { message?: string; error?: string }
          | null;
        addToast({
          title: body?.message || body?.error || "删除失败，请稍后重试。",
          type: "error",
        });
        return;
      }
      addToast({ title: "定时任务已删除", type: "success" });
      setDeleteTarget(null);
      refresh();
    } catch (error) {
      console.error("删除定时任务失败:", error);
      addToast({ title: "网络异常，删除失败。", type: "error" });
    } finally {
      setDeleting(false);
    }
  };

  return (
    <section data-testid="schedules.section">
      <div className="flex flex-wrap items-end justify-between gap-3">
        <div>
          <h2 className="text-lg font-semibold text-slate-900">定时任务</h2>
          <p className="mt-1 text-sm text-slate-500">
            到点后自动运行 AI 助手，结果发送到已绑定的飞书私聊。
          </p>
        </div>
        <button
          type="button"
          data-testid="schedules.create"
          onClick={openCreate}
          className="inline-flex h-9 items-center gap-1.5 rounded-xl bg-[#5b49ce] px-4 text-sm font-medium text-white shadow-xs transition-colors hover:bg-[#4c3bb8]"
        >
          <PlusIcon className="h-4 w-4" aria-hidden="true" />
          新建任务
        </button>
      </div>

      {!feishuBound && (
        <div
          className="mt-4 rounded-2xl border border-amber-200 bg-amber-50/80 px-4 py-3 text-sm text-amber-800"
          data-testid="schedules.unbound"
        >
          尚未绑定飞书。可先保存为关闭状态的草稿；启用前请在飞书私聊发送{" "}
          <code className="rounded bg-amber-100 px-1 font-mono text-xs">/bind</code>。
        </div>
      )}

      {loadError && (
        <div className="mt-4 rounded-2xl border border-rose-200 bg-rose-50 px-4 py-3 text-sm text-rose-600">
          {loadError}
        </div>
      )}

      {schedules.length === 0 && !loadError ? (
        <div
          className="mt-4 rounded-2xl border border-dashed border-slate-300 bg-white px-6 py-12 text-center shadow-2xs"
          data-testid="schedules.empty"
        >
          <p className="text-sm font-semibold text-slate-800">还没有定时任务</p>
          <p className="mt-1 text-sm text-slate-500">
            例如每个工作日 8:30 推送早盘简报，或收盘后自动复盘。
          </p>
          <button
            type="button"
            onClick={openCreate}
            className="mt-5 inline-flex h-9 items-center gap-1.5 rounded-xl border border-[#d4ccfa] bg-[#f5f3ff] px-4 text-sm font-medium text-[#5b49ce] transition-colors hover:bg-[#ebe6ff]"
          >
            <PlusIcon className="h-4 w-4" aria-hidden="true" />
            创建第一个任务
          </button>
        </div>
      ) : (
        <ul className="mt-4 space-y-3">
          {schedules.map((item) => {
            const status = statusMeta(item.lastStatus);
            const isRunning =
              runningIds.includes(item.id) || item.lastStatus === "running";
            return (
              <li
                key={item.id}
                data-testid={`schedules.item.${item.id}`}
                className="rounded-2xl border border-slate-200/85 bg-white p-4 shadow-xs transition-colors hover:border-slate-300/90"
              >
                <div className="flex items-start justify-between gap-3">
                  <div className="min-w-0">
                    <div className="flex flex-wrap items-center gap-2">
                      <h3 className="text-[15px] font-semibold text-slate-900">
                        {item.name}
                      </h3>
                      <span
                        className={`rounded-full px-2 py-0.5 text-[11px] font-semibold ${status.className}`}
                      >
                        {status.label}
                      </span>
                    </div>
                    <p className="mt-1 text-xs font-semibold text-[#5b49ce]">
                      {item.scheduleLabel}
                    </p>
                    <p className="mt-2 line-clamp-2 text-sm leading-6 text-slate-600">
                      {item.prompt}
                    </p>
                    {item.lastStatus === "error" && item.lastError ? (
                      <p className="mt-1.5 rounded-lg bg-rose-50 px-2.5 py-1.5 text-xs text-rose-600">
                        {item.lastError}
                      </p>
                    ) : null}
                  </div>
                  <div className="flex shrink-0 flex-col items-end gap-1">
                    <span className="text-[11px] font-medium text-slate-400">
                      {item.enabled ? "已启用" : "已关闭"}
                    </span>
                    <ToggleSwitch
                      checked={item.enabled}
                      disabled={togglingId === item.id}
                      label={item.enabled ? `关闭 ${item.name}` : `启用 ${item.name}`}
                      onChange={(next) => void toggleEnabled(item, next)}
                    />
                  </div>
                </div>
                <div className="mt-3.5 flex flex-wrap items-center justify-between gap-2 border-t border-slate-100 pt-3">
                  <p className="text-xs tabular-nums text-slate-400">
                    下次运行 {formatClock(item.nextRunAt)}
                    {item.lastRunAt ? ` · 上次 ${formatClock(item.lastRunAt)}` : ""}
                  </p>
                  <div className="flex flex-wrap gap-1.5">
                    <button
                      type="button"
                      data-testid={`schedules.run.${item.id}`}
                      onClick={() => void runNow(item)}
                      disabled={isRunning}
                      className="inline-flex items-center gap-1 rounded-lg bg-[#5b49ce] px-3 py-1.5 text-xs font-medium text-white shadow-2xs transition-colors hover:bg-[#4c3bb8] disabled:cursor-not-allowed disabled:opacity-50"
                    >
                      <PlayIcon className="h-3.5 w-3.5" aria-hidden="true" />
                      {isRunning ? "执行中…" : "立即执行"}
                    </button>
                    <button
                      type="button"
                      onClick={() => openEdit(item)}
                      className="rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-xs font-medium text-slate-700 transition-colors hover:border-slate-300 hover:bg-slate-50"
                    >
                      编辑
                    </button>
                    <button
                      type="button"
                      data-testid={`schedules.copy.${item.id}`}
                      onClick={() => openCopy(item)}
                      className="rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-xs font-medium text-slate-700 transition-colors hover:border-slate-300 hover:bg-slate-50"
                    >
                      复制
                    </button>
                    <button
                      type="button"
                      onClick={() => setDeleteTarget(item)}
                      className="rounded-lg border border-rose-200 bg-rose-50/70 px-3 py-1.5 text-xs font-medium text-rose-600 transition-colors hover:bg-rose-100/80"
                    >
                      删除
                    </button>
                  </div>
                </div>
              </li>
            );
          })}
        </ul>
      )}

      {formOpen && (
        <div
          className="fixed inset-0 z-50 flex items-center justify-center bg-slate-900/40 p-4 backdrop-blur-[2px]"
          role="dialog"
          aria-modal="true"
          aria-label={editing ? "编辑定时任务" : "新建定时任务"}
          data-testid="schedules.form"
          onClick={closeForm}
        >
          <div
            className="max-h-[90vh] w-full max-w-lg overflow-auto rounded-2xl border border-slate-200/80 bg-white p-6 shadow-2xl"
            onClick={(event) => event.stopPropagation()}
          >
            <h2 className="text-lg font-semibold text-slate-900">
              {editing ? "编辑定时任务" : "新建定时任务"}
            </h2>
            <p className="mt-1 text-sm text-slate-500">
              运行结果会以飞书卡片发送到绑定账号的私聊。
            </p>
            <label className="mt-5 block text-sm font-medium text-slate-800">
              名称
              <input
                value={form.name}
                onChange={(event) => setForm((current) => ({ ...current, name: event.target.value }))}
                maxLength={SCHEDULE_NAME_MAX}
                placeholder="例如：工作日早报"
                data-testid="schedules.form.name"
                className="mt-1.5 w-full rounded-xl border border-slate-200 px-3.5 py-2 text-sm outline-none transition-all focus:border-[#5b49ce] focus:ring-3 focus:ring-[#5b49ce]/15"
              />
              <span className="mt-1 block text-xs font-normal tabular-nums text-slate-400">
                {form.name.length}/{SCHEDULE_NAME_MAX}
              </span>
            </label>
            <label className="mt-4 block text-sm font-medium text-slate-800">
              指令
              <textarea
                value={form.prompt}
                onChange={(event) => setForm((current) => ({ ...current, prompt: event.target.value }))}
                rows={5}
                placeholder="告诉 AI 助手到点后要做什么，例如总结隔夜资讯和今日关注点。"
                data-testid="schedules.form.prompt"
                className="mt-1.5 w-full resize-y rounded-xl border border-slate-200 px-3.5 py-2 text-sm leading-6 outline-none transition-all focus:border-[#5b49ce] focus:ring-3 focus:ring-[#5b49ce]/15"
              />
            </label>
            <div className="mt-4">
              <p className="text-sm font-medium text-slate-800">重复</p>
              <div className="mt-2 flex flex-wrap gap-2">
                {KINDS.map((kind) => {
                  const selected = form.scheduleKind === kind.value;
                  return (
                    <button
                      key={kind.value}
                      type="button"
                      onClick={() => setForm((current) => ({ ...current, scheduleKind: kind.value }))}
                      className={`rounded-full px-3.5 py-1.5 text-xs font-medium transition-all ${
                        selected
                          ? "bg-[#5b49ce] text-white shadow-2xs"
                          : "border border-slate-200 bg-white text-slate-600 hover:bg-slate-50"
                      }`}
                    >
                      {kind.label}
                    </button>
                  );
                })}
              </div>
            </div>
            {form.scheduleKind === "weekly" && (
              <div className="mt-4">
                <p className="text-sm font-medium text-slate-800">星期</p>
                <div className="mt-2 flex flex-wrap gap-2">
                  {WEEKDAYS.map((day) => {
                    const selected = form.weekday === day.value;
                    return (
                      <button
                        key={day.value}
                        type="button"
                        onClick={() => setForm((current) => ({ ...current, weekday: day.value }))}
                        className={`rounded-full px-3 py-1.5 text-xs font-medium transition-all ${
                          selected
                            ? "bg-[#5b49ce] text-white shadow-2xs"
                            : "border border-slate-200 bg-white text-slate-600 hover:bg-slate-50"
                        }`}
                      >
                        {day.label}
                      </button>
                    );
                  })}
                </div>
              </div>
            )}
            <div className="mt-4">
              <p className="text-sm font-medium text-slate-800">时间</p>
              <TimeOfDaySelect
                value={form.timeOfDay}
                onChange={(timeOfDay) => {
                  setTimeEdited(true);
                  setForm((current) => ({ ...current, timeOfDay }));
                }}
              />
            </div>
            <div className="mt-4 flex items-center justify-between rounded-xl border border-slate-200/70 bg-slate-50/80 px-3.5 py-3">
              <div>
                <p className="text-sm font-medium text-slate-800">
                  {editing ? "启用任务" : "创建后立即启用"}
                </p>
                <p className="mt-0.5 text-xs text-slate-500">
                  {feishuBound ? "启用后会按时间自动推送到飞书。" : "未绑定飞书时只能先保存为草稿。"}
                </p>
              </div>
              <ToggleSwitch
                checked={form.enabled}
                onChange={(enabled) => setForm((current) => ({ ...current, enabled }))}
                label={editing ? "启用任务" : "创建后立即启用"}
              />
            </div>
            <div className="mt-6 flex justify-end gap-2">
              <button
                type="button"
                onClick={closeForm}
                disabled={submitting}
                className="rounded-xl border border-slate-200 px-4 py-2 text-sm font-medium text-slate-700 transition-colors hover:bg-slate-50 disabled:opacity-50"
              >
                取消
              </button>
              <button
                type="button"
                data-testid="schedules.form.submit"
                onClick={() => void submit()}
                disabled={submitting}
                className="rounded-xl bg-[#5b49ce] px-4 py-2 text-sm font-medium text-white shadow-xs transition-colors hover:bg-[#4c3bb8] disabled:opacity-50"
              >
                {submitting ? "保存中…" : editing ? "保存修改" : "创建任务"}
              </button>
            </div>
          </div>
        </div>
      )}

      {deleteTarget && (
        <div
          className="fixed inset-0 z-50 flex items-center justify-center bg-slate-900/40 p-4 backdrop-blur-[2px]"
          role="alertdialog"
          aria-modal="true"
          data-testid="schedules.deleteDialog"
          onClick={() => {
            if (!deleting) setDeleteTarget(null);
          }}
        >
          <div
            className="w-full max-w-sm rounded-2xl border border-slate-200/80 bg-white p-6 shadow-2xl"
            onClick={(event) => event.stopPropagation()}
          >
            <h2 className="text-base font-semibold text-slate-900">删除定时任务</h2>
            <p className="mt-2 text-sm leading-6 text-slate-600">
              确定删除「{deleteTarget.name}」？此操作不会删除已经发送到飞书的消息。
            </p>
            <div className="mt-5 flex justify-end gap-2">
              <button
                type="button"
                onClick={() => setDeleteTarget(null)}
                disabled={deleting}
                className="rounded-xl border border-slate-200 px-4 py-2 text-sm font-medium text-slate-700 transition-colors hover:bg-slate-50"
              >
                取消
              </button>
              <button
                type="button"
                data-testid="schedules.deleteConfirm"
                onClick={() => void confirmDelete()}
                disabled={deleting}
                className="rounded-xl bg-rose-600 px-4 py-2 text-sm font-medium text-white shadow-xs transition-colors hover:bg-rose-700 disabled:opacity-50"
              >
                {deleting ? "删除中…" : "确认删除"}
              </button>
            </div>
          </div>
        </div>
      )}
    </section>
  );
}
