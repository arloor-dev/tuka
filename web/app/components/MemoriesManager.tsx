import { useRevalidator } from "react-router";
import { useEffect, useMemo, useState } from "react";
import {
  MagnifyingGlassIcon,
  PlusIcon,
  XMarkIcon,
} from "@heroicons/react/24/outline";

import { MarkdownBlock } from "~/components/agent/agent-view";
import { useToast } from "~/components/ui/toaster";
import {
  MEMORY_CATEGORIES,
  MEMORY_LIMITS,
  buildMemoryContent,
  memoryBody,
  memoryCategoryLabel,
  memoryErrorMessage,
  memoryPathForName,
  utf8Bytes,
  type MemoryFile,
  type MemoryNote,
} from "~/lib/memory-notes";
import { tukaFetch } from "~/lib/tuka-client";
import type { TukaTarget } from "~/lib/tuka-targets";

function tukaMemoryFilePath(path: string): string {
  const name = path.startsWith("notes/") ? path.slice("notes/".length) : path;
  return `memories/files/notes/${encodeURIComponent(name)}`;
}

interface FormState {
  name: string;
  summary: string;
  category: string;
  scope: string;
  body: string;
}

const emptyForm = (): FormState => ({
  name: "",
  summary: "",
  category: "preference",
  scope: "global",
  body: "",
});

function formatUpdatedAt(value?: string): string {
  if (!value) return "";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return value;
  return date.toLocaleString("zh-CN", { hour12: false });
}

function validateForm(form: FormState): string | null {
  if (!form.name.trim() || !form.summary.trim() || !form.scope.trim() || !form.body.trim()) {
    return "请填写名称、摘要、范围和正文";
  }
  if (utf8Bytes(form.name.trim()) > MEMORY_LIMITS.nameBytes) return "名称过长";
  if (utf8Bytes(form.summary.trim()) > MEMORY_LIMITS.summaryBytes) return "摘要过长";
  if (utf8Bytes(form.scope.trim()) > MEMORY_LIMITS.scopeBytes) return "范围过长";
  if (form.category === "project" && form.scope.trim() === "global") {
    return "项目类记忆需要填写具体范围，不能使用 global";
  }
  if (utf8Bytes(buildMemoryContent(form)) > MEMORY_LIMITS.fileBytes - 512) {
    return "内容过长，单条记忆最多约 32 KiB";
  }
  return null;
}

interface MemoriesManagerProps {
  notes: MemoryNote[];
  enabled: boolean;
  loadError: string | null;
  activeTarget: TukaTarget;
  onReload?: () => void;
}

export function MemoriesManager({
  notes,
  enabled,
  loadError,
  activeTarget,
  onReload,
}: MemoriesManagerProps) {
  const revalidator = useRevalidator();
  const refresh = () => {
    if (onReload) onReload();
    else revalidator.revalidate();
  };
  const { addToast } = useToast();
  const [category, setCategory] = useState<string>("all");
  const [query, setQuery] = useState("");
  const [viewing, setViewing] = useState<{ note: MemoryNote; body: string | null } | null>(null);
  const [formOpen, setFormOpen] = useState(false);
  const [editing, setEditing] = useState<{ path: string; revision: string } | null>(null);
  const [form, setForm] = useState<FormState>(emptyForm);
  const [loadingPath, setLoadingPath] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [deleteTarget, setDeleteTarget] = useState<MemoryNote | null>(null);
  const [deleting, setDeleting] = useState(false);

  const visible = useMemo(() => {
    const keyword = query.trim().toLowerCase();
    return [...notes]
      .filter((note) => category === "all" || note.category === category)
      .filter(
        (note) =>
          !keyword ||
          [note.name, note.summary, note.scope].some((field) =>
            field.toLowerCase().includes(keyword),
          ),
      )
      .sort((a, b) => (b.updatedAt || "").localeCompare(a.updatedAt || ""));
  }, [notes, category, query]);

  useEffect(() => {
    if (!formOpen && !deleteTarget && !viewing) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || submitting || deleting) return;
      setFormOpen(false);
      setEditing(null);
      setDeleteTarget(null);
      setViewing(null);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [formOpen, deleteTarget, viewing, submitting, deleting]);

  // Edits and deletes must carry the revision of the content the user saw.
  // A stale list entry means the note changed elsewhere, so refresh first.
  const loadFile = async (note: MemoryNote): Promise<MemoryFile | null> => {
    setLoadingPath(note.path);
    try {
      const response = await tukaFetch(
        activeTarget,
        tukaMemoryFilePath(note.path),
        { method: "GET" },
      );
      if (!response.ok) {
        addToast({ title: await memoryErrorMessage(response, "读取记忆失败"), type: "error" });
        refresh();
        return null;
      }
      const file = (await response.json()) as MemoryFile;
      if (file.revision !== note.revision) {
        addToast({ title: "这条记忆刚被更新，已刷新列表，请重试。", type: "error" });
        refresh();
        return null;
      }
      return file;
    } catch (error) {
      console.error("读取记忆失败:", error);
      addToast({ title: "网络异常，读取失败。", type: "error" });
      return null;
    } finally {
      setLoadingPath(null);
    }
  };

  const openView = async (note: MemoryNote) => {
    if (loadingPath) return;
    setViewing({ note, body: null });
    const file = await loadFile(note);
    if (!file) {
      setViewing(null);
      return;
    }
    setViewing({ note, body: memoryBody(file.content) });
  };

  const openCreate = () => {
    setEditing(null);
    setForm(emptyForm());
    setFormOpen(true);
  };

  const openEdit = async (note: MemoryNote) => {
    if (loadingPath) return;
    const file = await loadFile(note);
    if (!file) return;
    setViewing(null);
    setEditing({ path: note.path, revision: file.revision });
    setForm({
      name: note.name,
      summary: note.summary,
      category: note.category,
      scope: note.scope,
      body: memoryBody(file.content),
    });
    setFormOpen(true);
  };

  const closeForm = () => {
    if (submitting) return;
    setFormOpen(false);
    setEditing(null);
  };

  const submit = async () => {
    if (submitting) return;
    const invalid = validateForm(form);
    if (invalid) {
      addToast({ title: invalid, type: "error" });
      return;
    }
    const path = editing?.path ?? memoryPathForName(form.name, notes.map((note) => note.path));
    setSubmitting(true);
    try {
      const response = await tukaFetch(activeTarget, tukaMemoryFilePath(path), {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          content: buildMemoryContent(form),
          expectedRevision: editing?.revision ?? "",
        }),
      });
      if (!response.ok) {
        addToast({ title: await memoryErrorMessage(response, "保存失败，请稍后重试。"), type: "error" });
        if (response.status === 409) refresh();
        return;
      }
      addToast({ title: editing ? "记忆已更新" : "记忆已添加", type: "success" });
      setFormOpen(false);
      setEditing(null);
      refresh();
    } catch (error) {
      console.error("保存记忆失败:", error);
      addToast({ title: "网络异常，保存失败。", type: "error" });
    } finally {
      setSubmitting(false);
    }
  };

  const confirmDelete = async () => {
    if (!deleteTarget || deleting) return;
    setDeleting(true);
    try {
      const response = await tukaFetch(
        activeTarget,
        tukaMemoryFilePath(deleteTarget.path),
        {
          method: "DELETE",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ expectedRevision: deleteTarget.revision }),
        },
      );
      if (!response.ok && response.status !== 404) {
        addToast({ title: await memoryErrorMessage(response, "删除失败，请稍后重试。"), type: "error" });
        if (response.status === 409) {
          setDeleteTarget(null);
          refresh();
        }
        return;
      }
      addToast({ title: "记忆已删除", type: "success" });
      setDeleteTarget(null);
      setViewing(null);
      refresh();
    } catch (error) {
      console.error("删除记忆失败:", error);
      addToast({ title: "网络异常，删除失败。", type: "error" });
    } finally {
      setDeleting(false);
    }
  };

  const chipClass = (selected: boolean) =>
    `rounded-full px-3 py-1.5 text-xs font-medium transition-all ${
      selected
        ? "bg-[#5b49ce] text-white shadow-2xs"
        : "border border-slate-200 bg-white text-slate-600 hover:border-slate-300 hover:bg-slate-50"
    }`;

  return (
    <section data-testid="memories.section">
      <div className="flex flex-wrap items-end justify-between gap-3">
        <div>
          <h2 className="text-lg font-semibold text-slate-900">长期记忆</h2>
          <p className="mt-1 text-sm text-slate-500">
            AI 助手在网页、App 和已绑定的飞书私聊之间共享的记忆。修改和删除从下一轮对话开始生效。
          </p>
        </div>
        {enabled && (
          <button
            type="button"
            data-testid="memories.create"
            onClick={openCreate}
            className="inline-flex h-9 items-center gap-1.5 rounded-xl bg-[#5b49ce] px-4 text-sm font-medium text-white shadow-xs transition-colors hover:bg-[#4c3bb8]"
          >
            <PlusIcon className="h-4 w-4" aria-hidden="true" />
            新建记忆
          </button>
        )}
      </div>

      {!enabled ? (
        <div className="mt-4 rounded-2xl border border-slate-200/85 bg-white px-5 py-4 text-sm text-slate-500 shadow-2xs">
          长期记忆未启用。
        </div>
      ) : loadError ? (
        <div className="mt-4 rounded-2xl border border-rose-200 bg-rose-50 px-5 py-4 text-sm text-rose-600">
          {loadError}
        </div>
      ) : notes.length === 0 ? (
        <div
          className="mt-4 rounded-2xl border border-dashed border-slate-300 bg-white px-6 py-12 text-center shadow-2xs"
          data-testid="memories.empty"
        >
          <p className="text-sm font-semibold text-slate-800">还没有长期记忆</p>
          <p className="mt-1 text-sm text-slate-500">
            在对话中说「记住……」，或手动添加你希望 AI 助手长期遵循的偏好。
          </p>
          <button
            type="button"
            onClick={openCreate}
            className="mt-5 inline-flex h-9 items-center gap-1.5 rounded-xl border border-[#d4ccfa] bg-[#f5f3ff] px-4 text-sm font-medium text-[#5b49ce] transition-colors hover:bg-[#ebe6ff]"
          >
            <PlusIcon className="h-4 w-4" aria-hidden="true" />
            添加第一条记忆
          </button>
        </div>
      ) : (
        <>
          <div className="mt-4 flex flex-wrap items-center gap-2">
            <button type="button" onClick={() => setCategory("all")} className={chipClass(category === "all")}>
              全部 {notes.length}
            </button>
            {MEMORY_CATEGORIES.map((item) => {
              const count = notes.filter((note) => note.category === item.value).length;
              if (count === 0) return null;
              return (
                <button
                  key={item.value}
                  type="button"
                  onClick={() => setCategory(item.value)}
                  className={chipClass(category === item.value)}
                >
                  {item.label} {count}
                </button>
              );
            })}
            <div className="relative ml-auto min-w-[12rem] flex-1 sm:w-56 sm:flex-none">
              <MagnifyingGlassIcon
                className="pointer-events-none absolute top-1/2 left-3 h-4 w-4 -translate-y-1/2 text-slate-400"
                aria-hidden="true"
              />
              <input
                value={query}
                onChange={(event) => setQuery(event.target.value)}
                placeholder="搜索名称、摘要或范围"
                data-testid="memories.search"
                className="h-9 w-full rounded-xl border border-slate-200 bg-white pr-8 pl-9 text-sm text-slate-900 placeholder:text-slate-400 shadow-2xs outline-none transition-all focus:border-[#5b49ce] focus:ring-3 focus:ring-[#5b49ce]/15"
              />
              {query && (
                <button
                  type="button"
                  onClick={() => setQuery("")}
                  aria-label="清空搜索"
                  className="absolute top-1/2 right-2 grid h-5 w-5 -translate-y-1/2 place-items-center rounded-md text-slate-400 hover:bg-slate-100 hover:text-slate-600"
                >
                  <XMarkIcon className="h-3.5 w-3.5" aria-hidden="true" />
                </button>
              )}
            </div>
          </div>
          {visible.length === 0 ? (
            <div className="mt-4 rounded-2xl border border-slate-200/80 bg-white px-5 py-8 text-center text-sm text-slate-500">
              没有匹配的记忆。
            </div>
          ) : (
            <ul className="mt-4 space-y-3">
              {visible.map((note) => (
                <li
                  key={note.path}
                  data-testid={`memories.item.${note.path}`}
                  className="rounded-2xl border border-slate-200/85 bg-white p-4 shadow-xs transition-colors hover:border-slate-300/90"
                >
                  <div className="flex flex-wrap items-center gap-2">
                    <h3 className="text-[15px] font-semibold text-slate-900">{note.name}</h3>
                    <span className="rounded-full bg-[#f3f1ff] px-2.5 py-0.5 text-xs font-medium text-[#5b49ce]">
                      {memoryCategoryLabel(note.category)}
                    </span>
                    {note.scope !== "global" && (
                      <span className="rounded-full bg-slate-100 px-2.5 py-0.5 text-xs text-slate-600">
                        {note.scope}
                      </span>
                    )}
                  </div>
                  <p className="mt-2 line-clamp-2 text-sm leading-6 text-slate-600">{note.summary}</p>
                  <div className="mt-3 flex flex-wrap items-center justify-between gap-2 border-t border-slate-100 pt-3">
                    <span className="text-xs tabular-nums text-slate-400">
                      更新于 {formatUpdatedAt(note.updatedAt)}
                    </span>
                    <div className="flex gap-1.5">
                      <button
                        type="button"
                        data-testid={`memories.view.${note.path}`}
                        onClick={() => void openView(note)}
                        disabled={loadingPath !== null}
                        className="rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-xs font-medium text-slate-700 transition-colors hover:border-slate-300 hover:bg-slate-50 disabled:opacity-50"
                      >
                        查看
                      </button>
                      <button
                        type="button"
                        data-testid={`memories.edit.${note.path}`}
                        onClick={() => void openEdit(note)}
                        disabled={loadingPath !== null}
                        className="rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-xs font-medium text-slate-700 transition-colors hover:border-slate-300 hover:bg-slate-50 disabled:opacity-50"
                      >
                        {loadingPath === note.path && !viewing ? "读取中…" : "编辑"}
                      </button>
                      <button
                        type="button"
                        data-testid={`memories.delete.${note.path}`}
                        onClick={() => setDeleteTarget(note)}
                        className="rounded-lg border border-rose-200 bg-rose-50/70 px-3 py-1.5 text-xs font-medium text-rose-600 transition-colors hover:bg-rose-100/80"
                      >
                        删除
                      </button>
                    </div>
                  </div>
                </li>
              ))}
            </ul>
          )}
        </>
      )}

      {viewing && (
        <div
          className="fixed inset-0 z-50 flex items-center justify-center bg-slate-900/40 p-4 backdrop-blur-[2px]"
          role="dialog"
          aria-modal="true"
          aria-label={viewing.note.name}
          data-testid="memories.viewDialog"
          onClick={() => setViewing(null)}
        >
          <div
            className="max-h-[90vh] w-full max-w-2xl overflow-auto rounded-2xl border border-slate-200/80 bg-white p-6 shadow-2xl"
            onClick={(event) => event.stopPropagation()}
          >
            <h2 className="text-lg font-semibold text-slate-900">{viewing.note.name}</h2>
            <p className="mt-1 text-xs tabular-nums text-slate-500">
              {memoryCategoryLabel(viewing.note.category)} · {viewing.note.scope} · 更新于{" "}
              {formatUpdatedAt(viewing.note.updatedAt)}
            </p>
            <p className="mt-3 text-sm text-slate-600">{viewing.note.summary}</p>
            <div className="mt-4 border-t border-slate-100 pt-4 text-sm">
              {viewing.body === null ? (
                <p className="text-slate-400">读取中…</p>
              ) : (
                <div className="agent-markdown" data-testid="memories.viewBody">
                  <MarkdownBlock content={viewing.body} streaming={false} />
                </div>
              )}
            </div>
            <div className="mt-6 flex justify-end gap-2">
              <button
                type="button"
                onClick={() => setViewing(null)}
                className="rounded-xl border border-slate-200 px-4 py-2 text-sm font-medium text-slate-700 transition-colors hover:bg-slate-50"
              >
                关闭
              </button>
              <button
                type="button"
                onClick={() => void openEdit(viewing.note)}
                disabled={viewing.body === null || loadingPath !== null}
                className="rounded-xl bg-[#5b49ce] px-4 py-2 text-sm font-medium text-white shadow-xs transition-colors hover:bg-[#4c3bb8] disabled:opacity-50"
              >
                编辑
              </button>
            </div>
          </div>
        </div>
      )}

      {formOpen && (
        <div
          className="fixed inset-0 z-50 flex items-center justify-center bg-slate-900/40 p-4 backdrop-blur-[2px]"
          role="dialog"
          aria-modal="true"
          aria-label={editing ? "编辑记忆" : "新建记忆"}
          data-testid="memories.form"
          onClick={closeForm}
        >
          <div
            className="max-h-[90vh] w-full max-w-lg overflow-auto rounded-2xl border border-slate-200/80 bg-white p-6 shadow-2xl"
            onClick={(event) => event.stopPropagation()}
          >
            <h2 className="text-lg font-semibold text-slate-900">{editing ? "编辑记忆" : "新建记忆"}</h2>
            {editing && (
              <p className="mt-1 text-sm text-slate-500">手动修改后，这条记忆的来源会话记录会被清空。</p>
            )}
            <label className="mt-5 block text-sm font-medium text-slate-800">
              名称
              <input
                value={form.name}
                onChange={(event) => setForm((current) => ({ ...current, name: event.target.value }))}
                placeholder="例如：回答语言"
                data-testid="memories.form.name"
                className="mt-1.5 w-full rounded-xl border border-slate-200 px-3.5 py-2 text-sm outline-none transition-all focus:border-[#5b49ce] focus:ring-3 focus:ring-[#5b49ce]/15"
              />
            </label>
            <label className="mt-4 block text-sm font-medium text-slate-800">
              摘要
              <input
                value={form.summary}
                onChange={(event) => setForm((current) => ({ ...current, summary: event.target.value }))}
                placeholder="一句话说明，AI 会先看到摘要"
                data-testid="memories.form.summary"
                className="mt-1.5 w-full rounded-xl border border-slate-200 px-3.5 py-2 text-sm outline-none transition-all focus:border-[#5b49ce] focus:ring-3 focus:ring-[#5b49ce]/15"
              />
            </label>
            <div className="mt-4">
              <p className="text-sm font-medium text-slate-800">类别</p>
              <div className="mt-2 flex flex-wrap gap-2">
                {MEMORY_CATEGORIES.map((item) => (
                  <button
                    key={item.value}
                    type="button"
                    title={item.hint}
                    onClick={() =>
                      setForm((current) => ({
                        ...current,
                        category: item.value,
                        scope:
                          item.value === "project" && current.scope === "global" ? "" : current.scope,
                      }))
                    }
                    className={chipClass(form.category === item.value)}
                  >
                    {item.label}
                  </button>
                ))}
              </div>
              <p className="mt-1.5 text-xs text-slate-400">
                {MEMORY_CATEGORIES.find((item) => item.value === form.category)?.hint}
              </p>
            </div>
            <label className="mt-4 block text-sm font-medium text-slate-800">
              范围
              <input
                value={form.scope}
                onChange={(event) => setForm((current) => ({ ...current, scope: event.target.value }))}
                placeholder={form.category === "project" ? "例如：港股打新" : "global"}
                data-testid="memories.form.scope"
                className="mt-1.5 w-full rounded-xl border border-slate-200 px-3.5 py-2 text-sm outline-none transition-all focus:border-[#5b49ce] focus:ring-3 focus:ring-[#5b49ce]/15"
              />
              <span className="mt-1 block text-xs font-normal text-slate-400">
                global 表示对所有对话生效；项目类需填写具体范围。
              </span>
            </label>
            <label className="mt-4 block text-sm font-medium text-slate-800">
              正文
              <textarea
                value={form.body}
                onChange={(event) => setForm((current) => ({ ...current, body: event.target.value }))}
                rows={8}
                placeholder="支持 Markdown，写下需要 AI 记住的具体内容。"
                data-testid="memories.form.body"
                className="mt-1.5 w-full resize-y rounded-xl border border-slate-200 px-3.5 py-2 font-mono text-sm leading-6 outline-none transition-all focus:border-[#5b49ce] focus:ring-3 focus:ring-[#5b49ce]/15"
              />
            </label>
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
                data-testid="memories.form.submit"
                onClick={() => void submit()}
                disabled={submitting}
                className="rounded-xl bg-[#5b49ce] px-4 py-2 text-sm font-medium text-white shadow-xs transition-colors hover:bg-[#4c3bb8] disabled:opacity-50"
              >
                {submitting ? "保存中…" : editing ? "保存修改" : "添加记忆"}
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
          data-testid="memories.deleteDialog"
          onClick={() => {
            if (!deleting) setDeleteTarget(null);
          }}
        >
          <div
            className="w-full max-w-sm rounded-2xl border border-slate-200/80 bg-white p-6 shadow-2xl"
            onClick={(event) => event.stopPropagation()}
          >
            <h2 className="text-base font-semibold text-slate-900">删除记忆</h2>
            <p className="mt-2 text-sm leading-6 text-slate-600">
              确定删除「{deleteTarget.name}」？已有聊天记录不受影响，从下一轮对话开始 AI 不再使用这条记忆。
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
                data-testid="memories.deleteConfirm"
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
