import { useRevalidator } from "react-router";
import { useEffect, useRef, useState } from "react";
import type { ChangeEvent, DragEvent } from "react";
import { flushSync } from "react-dom";
import {
  BookOpenIcon,
  CloudArrowUpIcon,
  DocumentTextIcon,
  FolderOpenIcon,
  PlusIcon,
  XMarkIcon,
} from "@heroicons/react/24/outline";

import { useToast } from "~/components/ui/toaster";
import { shouldIgnoreSkillPath } from "~/lib/skill-paths";

export interface SkillMetadata {
  name: string;
  description: string;
  license?: string;
  compatibility?: string;
  resourceCount: number;
  createdAt: string;
  updatedAt: string;
}

interface SkillResource {
  path: string;
  url: string;
  size: number;
  contentType: string;
  sha256: string;
}

interface SkillDetail extends SkillMetadata {
  metadata?: Record<string, string>;
  allowedTools?: string[];
  instructions: string;
  resources: SkillResource[];
}

/** 上传前的客户端预检：从 SKILL.md 提取 frontmatter 的 name/description。 */
function parseFrontmatterPreview(content: string): {
  name: string | null;
  description: string | null;
  error: string | null;
} {
  const normalized = content.replace(/\r\n/g, "\n");
  if (!normalized.startsWith("---\n")) {
    return { name: null, description: null, error: "SKILL.md 必须以 --- 开头的 YAML frontmatter 开始" };
  }
  const end = normalized.indexOf("\n---\n", 4);
  if (end < 0) {
    return { name: null, description: null, error: "frontmatter 缺少结束的 --- 分隔行" };
  }
  const yaml = normalized.slice(4, end + 1);
  const nameMatch = yaml.match(/^name:\s*(.+)$/m);
  const descriptionMatch = yaml.match(/^description:\s*(.+)$/m);
  const name = nameMatch ? nameMatch[1].trim().replace(/^['"]|['"]$/g, "") : null;
  const description = descriptionMatch
    ? descriptionMatch[1].trim().replace(/^['"]|['"]$/g, "")
    : null;
  if (!name) {
    return { name, description, error: "frontmatter 缺少 name 字段" };
  }
  if (!/^[a-z0-9]+(?:-[a-z0-9]+)*$/.test(name) || name.length > 64) {
    return { name, description, error: "name 只能包含小写字母、数字和连字符（1-64 字符）" };
  }
  if (!description) {
    return { name, description, error: "frontmatter 缺少 description 字段" };
  }
  return { name, description, error: null };
}

interface PendingUpload {
  skillMD: File;
  skillMDText: string;
  resources: { path: string; file: File }[];
  skippedPaths: string[];
  ignoredPaths: string[];
  parsedName: string | null;
  parsedDescription: string | null;
  parseError: string | null;
}

const RESOURCE_DIR_PATTERN = /^(scripts|references|assets)\//;

/** 把文件夹选择（webkitdirectory）或散选的文件整理成一次技能提交。 */
async function collectUpload(files: File[]): Promise<PendingUpload | string> {
  const entries = files.map((file) => {
    const relative = (file as File & { webkitRelativePath?: string })
      .webkitRelativePath;
    let path = relative && relative.includes("/")
      ? relative.split("/").slice(1).join("/")
      : file.name;
    path = path.replace(/\\/g, "/");
    return { path, file };
  });
  const skillEntry = entries.find((entry) => entry.path === "SKILL.md");
  if (!skillEntry) {
    return "所选内容中没有位于技能根目录的 SKILL.md";
  }
  const resources: { path: string; file: File }[] = [];
  const skippedPaths: string[] = [];
  const ignoredPaths: string[] = [];
  for (const entry of entries) {
    if (entry.path === "SKILL.md") continue;
    if (shouldIgnoreSkillPath(entry.path)) {
      ignoredPaths.push(entry.path);
      continue;
    }
    if (RESOURCE_DIR_PATTERN.test(entry.path)) {
      resources.push(entry);
    } else {
      skippedPaths.push(entry.path);
    }
  }
  resources.sort((a, b) => a.path.localeCompare(b.path));
  ignoredPaths.sort();
  skippedPaths.sort();
  const skillMDText = await skillEntry.file.text();
  const preview = parseFrontmatterPreview(skillMDText);
  return {
    skillMD: skillEntry.file,
    skillMDText,
    resources,
    skippedPaths,
    ignoredPaths,
    parsedName: preview.name,
    parsedDescription: preview.description,
    parseError: preview.error,
  };
}

function formatBytes(size: number): string {
  if (size < 1024) return `${size} B`;
  if (size < 1024 * 1024) return `${(size / 1024).toFixed(1)} KiB`;
  return `${(size / (1024 * 1024)).toFixed(1)} MiB`;
}

function formatTime(value: string): string {
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return value;
  return date.toLocaleString("zh-CN", { hour12: false });
}

function formatElapsed(seconds: number): string {
  if (seconds < 1) return "";
  if (seconds < 60) return `已用时 ${seconds} 秒`;
  const minutes = Math.floor(seconds / 60);
  const rest = seconds % 60;
  return `已用时 ${minutes} 分 ${rest} 秒`;
}

type SkillUploadProgress = {
  phase: "reading" | "uploading" | "saving";
  loaded: number;
  total: number;
};

function xhrToResponse(xhr: XMLHttpRequest): Response {
  const headers = new Headers();
  const raw = xhr.getAllResponseHeaders();
  if (raw) {
    for (const line of raw.trim().split(/[\r\n]+/)) {
      const separator = line.indexOf(":");
      if (separator > 0) {
        headers.append(
          line.slice(0, separator).trim(),
          line.slice(separator + 1).trim(),
        );
      }
    }
  }
  return new Response(xhr.responseText, {
    status: xhr.status,
    statusText: xhr.statusText,
    headers,
  });
}

function sendSkillForm(
  url: string,
  method: "POST" | "PUT",
  form: FormData,
  onProgress: (loaded: number, total: number) => void,
  onBodySent: () => void,
): Promise<Response> {
  return new Promise((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    xhr.open(method, url);
    xhr.withCredentials = true;
    xhr.responseType = "text";
    xhr.upload.onprogress = (event) => {
      onProgress(event.loaded, event.lengthComputable ? event.total : 0);
    };
    xhr.upload.onload = () => {
      onBodySent();
    };
    xhr.onload = () => resolve(xhrToResponse(xhr));
    xhr.onerror = () => reject(new TypeError("Network request failed"));
    xhr.onabort = () => reject(new DOMException("Aborted", "AbortError"));
    xhr.send(form);
  });
}

function uploadPercent(progress: SkillUploadProgress): number | null {
  if (progress.phase !== "uploading" || progress.total <= 0) return null;
  return Math.min(100, Math.round((progress.loaded / progress.total) * 100));
}

function uploadStatusLabel(progress: SkillUploadProgress, fileCount: number): string {
  if (progress.phase === "reading") return "正在读取所选文件…";
  if (progress.phase === "saving") return "文件已送达，正在保存技能…";
  if (fileCount > 1) return `正在上传 ${fileCount} 个文件…`;
  return "正在上传技能文件…";
}

async function assertFilesReadable(files: File[]): Promise<string | null> {
  for (const file of files) {
    try {
      await file.slice(0, 1).arrayBuffer();
    } catch {
      return "所选文件已被修改或删除，请重新选择技能文件夹后再上传。";
    }
  }
  return null;
}

function isAbortError(error: unknown): boolean {
  return error instanceof DOMException && error.name === "AbortError";
}

function fileWithRelativePath(file: File, relativePath: string): File {
  const normalized = relativePath.replace(/\\/g, "/");
  try {
    Object.defineProperty(file, "webkitRelativePath", {
      value: normalized,
      configurable: true,
    });
    return file;
  } catch {
    const copy = new File([file], file.name, {
      type: file.type,
      lastModified: file.lastModified,
    });
    Object.defineProperty(copy, "webkitRelativePath", { value: normalized });
    return copy;
  }
}

type PickedDirectory = {
  name: string;
  entries(): AsyncIterableIterator<[string, PickedHandle]>;
};

type PickedHandle = {
  kind: "file" | "directory";
  getFile(): Promise<File>;
  entries(): AsyncIterableIterator<[string, PickedHandle]>;
};

async function filesFromDirectoryHandle(root: PickedDirectory): Promise<File[]> {
  const files: File[] = [];
  const walk = async (
    dir: { entries(): AsyncIterableIterator<[string, PickedHandle]> },
    parts: string[],
  ): Promise<void> => {
    for await (const [name, handle] of dir.entries()) {
      if (handle.kind === "file") {
        const file = await handle.getFile();
        files.push(
          fileWithRelativePath(file, [root.name, ...parts, name].join("/")),
        );
      } else {
        await walk(handle, [...parts, name]);
      }
    }
  };
  await walk(root, []);
  return files;
}

async function filesFromEntry(
  entry: FileSystemEntry,
  relativePath: string,
): Promise<File[]> {
  if (entry.isFile) {
    const file = await new Promise<File>((resolve, reject) => {
      (entry as FileSystemFileEntry).file(resolve, reject);
    });
    return [fileWithRelativePath(file, relativePath)];
  }
  if (!entry.isDirectory) return [];
  const reader = (entry as FileSystemDirectoryEntry).createReader();
  const children: FileSystemEntry[] = [];
  for (;;) {
    const batch = await new Promise<FileSystemEntry[]>((resolve, reject) => {
      reader.readEntries(resolve, reject);
    });
    if (batch.length === 0) break;
    children.push(...batch);
  }
  const nested: File[] = [];
  for (const child of children) {
    nested.push(
      ...(await filesFromEntry(child, `${relativePath}/${child.name}`)),
    );
  }
  return nested;
}

async function filesFromDroppedItems(data: DataTransfer): Promise<File[]> {
  const entries = Array.from(data.items)
    .map((item) =>
      (
        item as DataTransferItem & {
          webkitGetAsEntry?: () => FileSystemEntry | null;
        }
      ).webkitGetAsEntry?.(),
    )
    .filter((entry): entry is FileSystemEntry => Boolean(entry));
  if (entries.length === 0) return Array.from(data.files);
  const files: File[] = [];
  for (const entry of entries) {
    files.push(...(await filesFromEntry(entry, entry.name)));
  }
  return files;
}

export interface SkillsManagerProps {
  skills: SkillMetadata[];
  loadError: string | null;
}

export function SkillsManager({ skills, loadError }: SkillsManagerProps) {
  const revalidator = useRevalidator();
  const { addToast } = useToast();

  const [formOpen, setFormOpen] = useState(false);
  const [editingName, setEditingName] = useState<string | null>(null);
  const [pending, setPending] = useState<PendingUpload | null>(null);
  const [progress, setProgress] = useState<SkillUploadProgress | null>(null);
  const [elapsedSec, setElapsedSec] = useState(0);
  const [formatOpen, setFormatOpen] = useState(false);
  const [deleteTarget, setDeleteTarget] = useState<string | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [expandedName, setExpandedName] = useState<string | null>(null);
  const [details, setDetails] = useState<Record<string, SkillDetail>>({});
  const [dragOver, setDragOver] = useState(false);
  const folderInputRef = useRef<HTMLInputElement>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const busyRef = useRef(false);

  const editing = editingName !== null;
  const busy = progress !== null;
  const pendingFileCount = pending ? pending.resources.length + 1 : 0;
  const percent = progress ? uploadPercent(progress) : null;
  const elapsedLabel = formatElapsed(elapsedSec);

  useEffect(() => {
    if (!busy) {
      setElapsedSec(0);
      return;
    }
    const startedAt = Date.now();
    setElapsedSec(0);
    const timer = window.setInterval(() => {
      setElapsedSec(Math.max(0, Math.floor((Date.now() - startedAt) / 1000)));
    }, 250);
    return () => window.clearInterval(timer);
  }, [busy]);

  useEffect(() => {
    if (!formOpen && !deleteTarget && !formatOpen) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      if (formatOpen) {
        setFormatOpen(false);
        return;
      }
      if (busyRef.current || deleting) return;
      setFormOpen(false);
      setPending(null);
      setEditingName(null);
      setDeleteTarget(null);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [formOpen, deleteTarget, formatOpen, deleting]);

  const pendingRenameTo =
    editing && pending?.parsedName && pending.parsedName !== editingName
      ? pending.parsedName
      : null;

  const openCreateForm = () => {
    setEditingName(null);
    setPending(null);
    setDragOver(false);
    setFormOpen(true);
  };

  const openEditForm = (name: string) => {
    setEditingName(name);
    setPending(null);
    setDragOver(false);
    setFormOpen(true);
  };

  const closeForm = () => {
    if (busyRef.current) return;
    setFormOpen(false);
    setPending(null);
    setEditingName(null);
    setDragOver(false);
  };

  const applyChosenFiles = async (files: File[]) => {
    if (files.length === 0) return;
    busyRef.current = true;
    flushSync(() => {
      setProgress({ phase: "reading", loaded: 0, total: 0 });
    });
    try {
      const collected = await collectUpload(files);
      if (typeof collected === "string") {
        addToast({ title: collected, type: "error" });
        return;
      }
      setPending(collected);
    } catch (error) {
      console.error("读取技能文件失败:", error);
      addToast({ title: "读取所选文件失败，请重试。", type: "error" });
    } finally {
      busyRef.current = false;
      setProgress(null);
    }
  };

  const handleFilesChosen = (event: ChangeEvent<HTMLInputElement>) => {
    if (busyRef.current) {
      event.target.value = "";
      return;
    }
    const files = Array.from(event.target.files ?? []);
    event.target.value = "";
    void applyChosenFiles(files);
  };

  const pickSkillFolder = async () => {
    if (busyRef.current) return;
    const picker = window as Window & {
      showDirectoryPicker?: (options?: {
        mode?: "read" | "readwrite";
      }) => Promise<PickedDirectory>;
    };
    if (typeof picker.showDirectoryPicker !== "function") {
      folderInputRef.current?.click();
      return;
    }
    try {
      const dir = await picker.showDirectoryPicker({ mode: "read" });
      await applyChosenFiles(await filesFromDirectoryHandle(dir));
    } catch (error) {
      if (isAbortError(error)) return;
      console.error("读取技能文件夹失败:", error);
      addToast({ title: "无法读取所选文件夹，请重试。", type: "error" });
    }
  };

  const handleDrop = async (event: DragEvent<HTMLDivElement>) => {
    event.preventDefault();
    setDragOver(false);
    if (busyRef.current || !event.dataTransfer) return;
    await applyChosenFiles(await filesFromDroppedItems(event.dataTransfer));
  };

  const submitSkill = async () => {
    if (!pending || busyRef.current) return;
    if (pending.parseError) {
      addToast({ title: pending.parseError, type: "error" });
      return;
    }
    busyRef.current = true;
    flushSync(() => {
      setProgress({ phase: "uploading", loaded: 0, total: 0 });
    });
    try {
      const unreadable = await assertFilesReadable([
        pending.skillMD,
        ...pending.resources.map((resource) => resource.file),
      ]);
      if (unreadable) {
        addToast({ title: unreadable, type: "error" });
        setPending(null);
        return;
      }
      const form = new FormData();
      form.append("SKILL.md", pending.skillMD, "SKILL.md");
      for (const resource of pending.resources) {
        form.append(resource.path, resource.file, resource.path.split("/").pop() || "file");
      }
      const target = editing
        ? `/api/agent/skills/${encodeURIComponent(editingName)}`
        : "/api/agent/skills";
      const response = await sendSkillForm(
        target,
        editing ? "PUT" : "POST",
        form,
        (loaded, total) => {
          setProgress({ phase: "uploading", loaded, total });
        },
        () => {
          setProgress((current) =>
            current && current.phase === "uploading"
              ? {
                  phase: "saving",
                  loaded: current.total || current.loaded,
                  total: current.total || current.loaded,
                }
              : current,
          );
        },
      );
      if (!response.ok) {
        const payload = (await response.json().catch(() => null)) as
          | { message?: string; error?: string }
          | null;
        addToast({
          title: payload?.message || payload?.error || "技能保存失败，请稍后重试。",
          type: "error",
        });
        return;
      }
      addToast({
        title: editing ? "技能已更新" : "技能已创建",
        type: "success",
      });
      setDetails({});
      setFormOpen(false);
      setPending(null);
      setEditingName(null);
      revalidator.revalidate();
    } catch (error) {
      console.error("保存技能失败:", error);
      addToast({
        title: "网络异常，技能保存失败。若刚删除过本地文件，请重新选择文件夹后再上传。",
        type: "error",
      });
    } finally {
      busyRef.current = false;
      setProgress(null);
    }
  };

  const confirmDelete = async () => {
    if (!deleteTarget || deleting) return;
    setDeleting(true);
    try {
      const response = await fetch(
        `/api/agent/skills/${encodeURIComponent(deleteTarget)}`,
        { method: "DELETE" },
      );
      if (!response.ok && response.status !== 404) {
        const payload = (await response.json().catch(() => null)) as
          | { message?: string; error?: string }
          | null;
        addToast({
          title: payload?.message || payload?.error || "删除失败，请稍后重试。",
          type: "error",
        });
        return;
      }
      addToast({ title: "技能已删除", type: "success" });
      setDetails({});
      setDeleteTarget(null);
      revalidator.revalidate();
    } catch (error) {
      console.error("删除技能失败:", error);
      addToast({ title: "网络异常，删除失败。", type: "error" });
    } finally {
      setDeleting(false);
    }
  };

  const toggleDetail = async (name: string) => {
    if (expandedName === name) {
      setExpandedName(null);
      return;
    }
    setExpandedName(name);
    if (details[name]) return;
    try {
      const response = await fetch(`/api/agent/skills/${encodeURIComponent(name)}`);
      if (!response.ok) {
        addToast({ title: "技能详情加载失败。", type: "error" });
        return;
      }
      const payload = (await response.json()) as { skill?: SkillDetail };
      if (payload.skill) {
        setDetails((current) => ({ ...current, [name]: payload.skill! }));
      }
    } catch (error) {
      console.error("加载技能详情失败:", error);
      addToast({ title: "网络异常，技能详情加载失败。", type: "error" });
    }
  };

  return (
    <section>
      <div className="flex flex-wrap items-end justify-between gap-3">
        <div>
          <h2 className="text-lg font-semibold text-slate-900">自定义技能</h2>
          <p className="mt-1 text-sm text-slate-500">
            技能仅对当前账号生效，AI 助手会在对话中按需加载。
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            onClick={() => setFormatOpen(true)}
            className="inline-flex h-9 items-center gap-1.5 rounded-xl border border-slate-200 bg-white px-3.5 text-sm font-medium text-slate-600 shadow-2xs transition-colors hover:border-slate-300 hover:bg-slate-50 hover:text-slate-900"
            aria-haspopup="dialog"
          >
            <BookOpenIcon className="h-4 w-4 text-slate-400" aria-hidden="true" />
            格式说明
          </button>
          <button
            type="button"
            onClick={openCreateForm}
            className="inline-flex h-9 items-center gap-1.5 rounded-xl bg-[#5b49ce] px-4 text-sm font-medium text-white shadow-xs transition-colors hover:bg-[#4c3bb8]"
          >
            <PlusIcon className="h-4 w-4" aria-hidden="true" />
            新建技能
          </button>
        </div>
      </div>

      {loadError && (
        <div className="mt-4 rounded-2xl border border-rose-200 bg-rose-50 px-5 py-4 text-sm text-rose-600">
          {loadError}
        </div>
      )}

      {skills.length === 0 && !loadError ? (
        <div className="mt-4 rounded-2xl border border-dashed border-slate-300 bg-white px-6 py-12 text-center shadow-2xs">
          <p className="text-sm font-semibold text-slate-800">还没有自定义技能</p>
          <p className="mt-1 text-sm text-slate-500">
            上传一个 ADK 格式的技能文件夹，为 AI 助手扩展专属指令、脚本与参考文档。
          </p>
          <button
            type="button"
            onClick={openCreateForm}
            className="mt-5 inline-flex h-9 items-center gap-1.5 rounded-xl border border-[#d4ccfa] bg-[#f5f3ff] px-4 text-sm font-medium text-[#5b49ce] transition-colors hover:bg-[#ebe6ff]"
          >
            <PlusIcon className="h-4 w-4" aria-hidden="true" />
            上传第一个技能
          </button>
        </div>
      ) : (
        <ul className="mt-4 space-y-3">
          {skills.map((skill) => {
            const detail = details[skill.name];
            const expanded = expandedName === skill.name;
            return (
              <li
                key={skill.name}
                className="rounded-2xl border border-slate-200/85 bg-white p-4 shadow-xs transition-colors hover:border-slate-300/90"
              >
                <div className="flex flex-col gap-3 sm:flex-row sm:items-start sm:justify-between">
                  <div className="min-w-0">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="font-mono text-[15px] font-semibold text-slate-900">
                        {skill.name}
                      </span>
                      <span className="rounded-full bg-[#f3f1ff] px-2.5 py-0.5 text-xs font-medium tabular-nums text-[#5b49ce]">
                        {skill.resourceCount} 个资源
                      </span>
                    </div>
                    <p className="mt-1.5 line-clamp-3 text-sm leading-6 text-slate-600">
                      {skill.description}
                    </p>
                    <p className="mt-2 text-xs tabular-nums text-slate-400">
                      更新于 {formatTime(skill.updatedAt)}
                    </p>
                  </div>
                  <div className="flex shrink-0 items-center gap-1.5">
                    <button
                      type="button"
                      onClick={() => void toggleDetail(skill.name)}
                      className="rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-xs font-medium text-slate-700 transition-colors hover:border-slate-300 hover:bg-slate-50"
                    >
                      {expanded ? "收起" : "详情"}
                    </button>
                    <button
                      type="button"
                      onClick={() => openEditForm(skill.name)}
                      className="rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-xs font-medium text-slate-700 transition-colors hover:border-slate-300 hover:bg-slate-50"
                    >
                      更新
                    </button>
                    <button
                      type="button"
                      onClick={() => setDeleteTarget(skill.name)}
                      className="rounded-lg border border-rose-200 bg-rose-50/70 px-3 py-1.5 text-xs font-medium text-rose-600 transition-colors hover:bg-rose-100/80"
                    >
                      删除
                    </button>
                  </div>
                </div>
                {expanded && (
                  <div className="mt-4 border-t border-slate-100 pt-4">
                    {!detail ? (
                      <p className="text-sm text-slate-400">详情加载中…</p>
                    ) : (
                      <div className="space-y-4">
                        {detail.resources.length > 0 && (
                          <div>
                            <h3 className="mb-1.5 text-xs font-semibold uppercase tracking-wider text-slate-500">
                              资源文件
                            </h3>
                            <ul className="space-y-1">
                              {detail.resources.map((resource) => (
                                <li
                                  key={resource.path}
                                  className="flex items-center justify-between rounded-xl bg-slate-50 px-3 py-1.5 font-mono text-xs text-slate-600"
                                >
                                  <span className="truncate">{resource.path}</span>
                                  <span className="ml-2 shrink-0 tabular-nums text-slate-400">
                                    {formatBytes(resource.size)}
                                  </span>
                                </li>
                              ))}
                            </ul>
                          </div>
                        )}
                        <div>
                          <h3 className="mb-1.5 text-xs font-semibold uppercase tracking-wider text-slate-500">
                            SKILL.md 指令
                          </h3>
                          <pre className="max-h-72 overflow-auto whitespace-pre-wrap rounded-xl border border-slate-200/70 bg-slate-50 p-3.5 font-mono text-xs leading-relaxed text-slate-700">
                            {detail.instructions}
                          </pre>
                        </div>
                      </div>
                    )}
                  </div>
                )}
              </li>
            );
          })}
        </ul>
      )}

      {/* 新建 / 更新技能弹窗 */}
      {formOpen && (
        <div
          className="fixed inset-0 z-50 flex items-center justify-center bg-slate-900/40 p-4 backdrop-blur-[2px]"
          role="dialog"
          aria-modal="true"
          aria-label={editing ? "更新技能" : "新建技能"}
          onClick={closeForm}
        >
          <div
            className="flex max-h-[85vh] w-full max-w-lg flex-col overflow-hidden rounded-2xl border border-slate-200/80 bg-white shadow-2xl"
            onClick={(event) => event.stopPropagation()}
          >
            <div className="flex items-start justify-between gap-3 px-6 pt-6">
              <h2 className="min-w-0 text-lg font-semibold text-slate-900 break-all">
                {editing ? `更新技能 ${editingName}` : "新建技能"}
              </h2>
              <button
                type="button"
                onClick={() => setFormatOpen(true)}
                disabled={busy}
                className="shrink-0 text-sm font-medium text-[#5b49ce] hover:underline disabled:cursor-not-allowed disabled:opacity-50"
              >
                格式说明
              </button>
            </div>
            <div
              className={`min-h-0 flex-1 overflow-auto px-6 py-4 ${
                busy ? "pointer-events-none opacity-60" : ""
              }`}
              onDragEnter={(event) => {
                event.preventDefault();
                if (!busy) setDragOver(true);
              }}
              onDragOver={(event) => {
                event.preventDefault();
                if (!busy) setDragOver(true);
              }}
              onDragLeave={(event) => {
                if (event.currentTarget.contains(event.relatedTarget as Node)) return;
                setDragOver(false);
              }}
              onDrop={(event) => void handleDrop(event)}
            >
              <p className="mb-4 text-sm leading-6 text-slate-600">
                选择包含 <code className="rounded bg-slate-100 px-1.5 py-0.5 font-mono text-xs text-slate-700">SKILL.md</code>{" "}
                的技能文件夹，或把文件夹拖到下方虚线框。脚本、文档、资产会一并上传；.DS_Store、__pycache__ 等系统/缓存文件会自动忽略。也可以只选单个 SKILL.md。
                {editing && " 更新会整体替换该技能的全部内容，也可以通过修改 SKILL.md 的 name 来改名。"}
              </p>
              <div
                className={`mb-4 rounded-2xl border-2 border-dashed p-5 text-center transition-colors ${
                  dragOver
                    ? "border-[#5b49ce] bg-[#f5f3ff]"
                    : "border-slate-200 bg-slate-50/70"
                }`}
              >
                <div className="mx-auto mb-3 grid h-10 w-10 place-items-center rounded-xl bg-white text-[#5b49ce] shadow-2xs ring-1 ring-slate-200/80">
                  <CloudArrowUpIcon className="h-5 w-5" aria-hidden="true" />
                </div>
                <div className="flex flex-wrap justify-center gap-2">
                  <button
                    type="button"
                    onClick={() => void pickSkillFolder()}
                    disabled={busy}
                    className="inline-flex items-center gap-1.5 rounded-xl border border-slate-200 bg-white px-3.5 py-2 text-sm font-medium text-slate-700 shadow-2xs transition-colors hover:border-[#cfc8f4] hover:bg-[#f7f5ff] hover:text-[#5b49ce] disabled:cursor-not-allowed disabled:opacity-50"
                  >
                    <FolderOpenIcon className="h-4 w-4" aria-hidden="true" />
                    选择技能文件夹
                  </button>
                  <button
                    type="button"
                    onClick={() => fileInputRef.current?.click()}
                    disabled={busy}
                    className="inline-flex items-center gap-1.5 rounded-xl border border-slate-200 bg-white px-3.5 py-2 text-sm font-medium text-slate-700 shadow-2xs transition-colors hover:border-slate-300 hover:bg-slate-50 disabled:cursor-not-allowed disabled:opacity-50"
                  >
                    <DocumentTextIcon className="h-4 w-4" aria-hidden="true" />
                    只选 SKILL.md
                  </button>
                  <input
                    ref={folderInputRef}
                    type="file"
                    className="hidden"
                    // @ts-expect-error 非标准属性，Chromium/Firefox/Safari 均支持
                    webkitdirectory=""
                    multiple
                    disabled={busy}
                    data-testid="skill-folder-input"
                    onChange={(event) => void handleFilesChosen(event)}
                  />
                  <input
                    ref={fileInputRef}
                    type="file"
                    className="hidden"
                    accept=".md"
                    disabled={busy}
                    data-testid="skill-md-input"
                    onChange={(event) => void handleFilesChosen(event)}
                  />
                </div>
                <p className="mt-2.5 text-xs text-slate-500">
                  {dragOver ? "松开鼠标即可读取文件夹" : "也可以直接把技能文件夹拖到这里"}
                </p>
              </div>

              {pending && (
                <div className="space-y-2 rounded-xl border border-slate-200 bg-slate-50/90 p-3.5 text-sm">
                  {pending.parseError ? (
                    <p className="text-rose-600">SKILL.md 校验失败：{pending.parseError}</p>
                  ) : (
                    <>
                      <p>
                        <span className="text-slate-500">name：</span>
                        <span className="font-mono font-semibold text-slate-900">
                          {pending.parsedName}
                        </span>
                        {pendingRenameTo && (
                          <span className="ml-2 text-xs text-amber-700">
                            将从 {editingName} 改名为 {pendingRenameTo}，对象存储路径不变
                          </span>
                        )}
                      </p>
                      <p className="line-clamp-3 text-slate-700">
                        <span className="text-slate-500">description：</span>
                        {pending.parsedDescription}
                      </p>
                    </>
                  )}
                  <p className="text-xs text-slate-500">
                    资源文件 {pending.resources.length} 个
                    {pending.resources.length > 0 &&
                      `：${pending.resources.map((resource) => resource.path).join("、")}`}
                  </p>
                  <p className="text-xs tabular-nums text-slate-500">
                    合计{" "}
                    {formatBytes(
                      pending.skillMD.size +
                        pending.resources.reduce((sum, resource) => sum + resource.file.size, 0),
                    )}
                  </p>
                  {pending.skippedPaths.length > 0 && (
                    <p className="text-xs text-amber-600">
                      以下文件不在 scripts/、references/、assets/ 下，将被忽略：
                      {pending.skippedPaths.join("、")}
                    </p>
                  )}
                  {pending.ignoredPaths.length > 0 && (
                    <p className="text-xs text-slate-500">
                      已自动忽略 {pending.ignoredPaths.length} 个系统/缓存文件
                      {pending.ignoredPaths.length <= 3
                        ? `：${pending.ignoredPaths.join("、")}`
                        : `（如 ${pending.ignoredPaths.slice(0, 3).join("、")}）`}
                    </p>
                  )}
                </div>
              )}
            </div>

            <div className="border-t border-slate-100 bg-white px-6 py-4">
              {progress && (
                <div
                  className="mb-4 rounded-xl border border-[#ded8fb] bg-[#f5f3ff] p-3.5"
                  data-testid="skill-upload-progress"
                  aria-live="polite"
                  aria-busy="true"
                >
                  <div className="mb-2 flex items-center justify-between gap-3 text-sm text-slate-800">
                    <span className="flex min-w-0 items-center gap-2">
                      <span
                        className="inline-block h-3.5 w-3.5 shrink-0 animate-spin rounded-full border-2 border-[#5b49ce] border-t-transparent"
                        aria-hidden="true"
                      />
                      <span data-testid="skill-upload-status">
                        {uploadStatusLabel(progress, pendingFileCount)}
                      </span>
                    </span>
                    {percent !== null && (
                      <span
                        className="shrink-0 font-semibold tabular-nums text-[#5b49ce]"
                        data-testid="skill-upload-percent"
                      >
                        {percent}%
                      </span>
                    )}
                  </div>
                  <div className="h-2 overflow-hidden rounded-full bg-[#e4dffc]">
                    {percent !== null ? (
                      <div
                        role="progressbar"
                        aria-label="技能上传进度"
                        aria-valuemin={0}
                        aria-valuemax={100}
                        aria-valuenow={percent}
                        className="h-full rounded-full bg-[#5b49ce] transition-[width] duration-150"
                        style={{ width: `${percent}%` }}
                      />
                    ) : (
                      <div
                        role="progressbar"
                        aria-label="技能上传进行中"
                        className="skill-upload-indeterminate h-full rounded-full"
                      />
                    )}
                  </div>
                  <p className="mt-1.5 text-xs tabular-nums text-slate-500">
                    {progress.phase === "uploading" && progress.total > 0
                      ? `${formatBytes(progress.loaded)} / ${formatBytes(progress.total)}${
                          elapsedLabel ? ` · ${elapsedLabel}` : ""
                        }`
                      : elapsedLabel
                        ? `${elapsedLabel}，请勿关闭窗口`
                        : "请勿关闭窗口"}
                  </p>
                </div>
              )}

              <div className="flex justify-end gap-2">
                <button
                  type="button"
                  onClick={closeForm}
                  disabled={busy}
                  className="rounded-xl border border-slate-200 px-4 py-2 text-sm font-medium text-slate-700 transition-colors hover:bg-slate-50 disabled:opacity-50"
                >
                  取消
                </button>
                <button
                  type="button"
                  data-testid="skill-submit"
                  onClick={() => void submitSkill()}
                  disabled={!pending || !!pending.parseError || busy}
                  className="inline-flex items-center gap-2 rounded-xl bg-[#5b49ce] px-4 py-2 text-sm font-medium text-white shadow-xs transition-colors hover:bg-[#4c3bb8] disabled:opacity-50"
                >
                  {busy && (
                    <span
                      className="inline-block h-3.5 w-3.5 animate-spin rounded-full border-2 border-white border-t-transparent"
                      aria-hidden="true"
                    />
                  )}
                  {progress?.phase === "reading"
                    ? "读取中…"
                    : progress?.phase === "uploading"
                      ? percent !== null
                        ? `上传中 ${percent}%`
                        : "上传中…"
                      : progress?.phase === "saving"
                        ? "保存中…"
                        : editing
                          ? "更新"
                          : "创建"}
                </button>
              </div>
            </div>
          </div>
        </div>
      )}

      {/* 删除确认 */}
      {deleteTarget && (
        <div
          className="fixed inset-0 z-50 flex items-center justify-center bg-slate-900/40 p-4 backdrop-blur-[2px]"
          role="alertdialog"
          aria-modal="true"
          aria-label="删除技能"
          onClick={() => {
            if (!deleting) setDeleteTarget(null);
          }}
        >
          <div
            className="w-full max-w-sm rounded-2xl border border-slate-200/80 bg-white p-6 shadow-2xl"
            onClick={(event) => event.stopPropagation()}
          >
            <h2 className="text-base font-semibold text-slate-900">删除技能</h2>
            <p className="mt-2 text-sm leading-6 text-slate-600">
              确定删除技能{" "}
              <span className="font-mono font-semibold text-slate-900">
                {deleteTarget}
              </span>
              ？删除后 AI 助手将无法再使用它。
            </p>
            <div className="mt-5 flex justify-end gap-2">
              <button
                type="button"
                onClick={() => setDeleteTarget(null)}
                disabled={deleting}
                className="rounded-xl border border-slate-200 px-4 py-2 text-sm font-medium text-slate-700 transition-colors hover:bg-slate-50 disabled:opacity-50"
              >
                取消
              </button>
              <button
                type="button"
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

      {/* ADK 技能格式说明 */}
      {formatOpen && (
        <div
          className="fixed inset-0 z-50 flex items-center justify-center bg-slate-900/40 p-4 backdrop-blur-[2px]"
          role="dialog"
          aria-modal="true"
          aria-label="ADK 技能格式说明"
          onClick={() => setFormatOpen(false)}
        >
          <div
            className="max-h-[85vh] w-full max-w-2xl overflow-auto rounded-2xl border border-slate-200/80 bg-white p-6 shadow-2xl"
            onClick={(event) => event.stopPropagation()}
          >
            <div className="mb-4 flex items-center justify-between">
              <h2 className="text-lg font-semibold text-slate-900">
                ADK 技能格式要求
              </h2>
              <button
                type="button"
                onClick={() => setFormatOpen(false)}
                className="grid h-8 w-8 place-items-center rounded-lg text-slate-400 transition-colors hover:bg-slate-100 hover:text-slate-600"
                aria-label="关闭"
              >
                <XMarkIcon className="h-5 w-5" aria-hidden="true" />
              </button>
            </div>
            <div className="space-y-4 text-sm text-slate-700">
              <section>
                <h3 className="mb-1.5 font-semibold text-slate-900">目录布局</h3>
                <pre className="rounded-xl border border-slate-200/70 bg-slate-50 p-3.5 font-mono text-xs leading-relaxed">
{`my-skill/
├── SKILL.md        # 必需：frontmatter + Markdown 指令
├── scripts/        # 可选：可执行脚本
├── references/     # 可选：参考文档
└── assets/         # 可选：模板等资源`}
                </pre>
                <p className="mt-1.5 text-xs text-slate-500">
                  资源文件必须放在 scripts/、references/、assets/ 三个目录下，其余文件会被忽略。选择文件夹时会自动跳过 .DS_Store、__pycache__、隐藏文件和编译产物。
                </p>
              </section>
              <section>
                <h3 className="mb-1.5 font-semibold text-slate-900">
                  SKILL.md frontmatter 字段
                </h3>
                <div className="overflow-hidden rounded-xl border border-slate-200/80">
                  <table className="w-full border-collapse text-xs">
                    <thead>
                      <tr className="border-b border-slate-200 bg-[#f6f5fc] text-left text-slate-500">
                        <th className="px-3 py-2 font-semibold">字段</th>
                        <th className="px-3 py-2 font-semibold">必需</th>
                        <th className="px-3 py-2 font-semibold">要求</th>
                      </tr>
                    </thead>
                    <tbody className="divide-y divide-slate-100">
                      <tr>
                        <td className="px-3 py-2 font-mono font-medium text-slate-900">name</td>
                        <td className="px-3 py-2">是</td>
                        <td className="px-3 py-2">
                          1-64 字符；仅小写字母、数字和连字符；不能以连字符开头/结尾，不能出现连续连字符；必须与技能文件夹名一致
                        </td>
                      </tr>
                      <tr>
                        <td className="px-3 py-2 font-mono font-medium text-slate-900">description</td>
                        <td className="px-3 py-2">是</td>
                        <td className="px-3 py-2">
                          1-1024 字符；说明技能的用途和触发时机，AI 助手依据它决定是否加载该技能
                        </td>
                      </tr>
                      <tr>
                        <td className="px-3 py-2 font-mono font-medium text-slate-900">license</td>
                        <td className="px-3 py-2">否</td>
                        <td className="px-3 py-2">许可证标识</td>
                      </tr>
                      <tr>
                        <td className="px-3 py-2 font-mono font-medium text-slate-900">compatibility</td>
                        <td className="px-3 py-2">否</td>
                        <td className="px-3 py-2">最多 500 字符，说明运行环境要求</td>
                      </tr>
                      <tr>
                        <td className="px-3 py-2 font-mono font-medium text-slate-900">metadata</td>
                        <td className="px-3 py-2">否</td>
                        <td className="px-3 py-2">字符串键值对</td>
                      </tr>
                      <tr>
                        <td className="px-3 py-2 font-mono font-medium text-slate-900">allowed-tools</td>
                        <td className="px-3 py-2">否</td>
                        <td className="px-3 py-2">实验性：YAML 字符串列表，声明技能可用的工具</td>
                      </tr>
                    </tbody>
                  </table>
                </div>
              </section>
              <section>
                <h3 className="mb-1.5 font-semibold text-slate-900">示例 SKILL.md</h3>
                <pre className="rounded-xl border border-slate-200/70 bg-slate-50 p-3.5 font-mono text-xs leading-relaxed">
{`---
name: daily-report
description: 生成每日 A 股收盘总结。当用户要求"日报"、
  "收盘总结"或"盘后复盘"时使用本技能。
---

# 每日收盘总结

1. 使用 web_fetch 获取当日指数收盘数据。
2. 运行 scripts/summarize.py 汇总涨跌统计。
3. 按 references/template.md 的结构输出 Markdown 日报。`}
                </pre>
              </section>
              <section>
                <h3 className="mb-1.5 font-semibold text-slate-900">其他限制</h3>
                <ul className="list-inside list-disc space-y-1 text-xs leading-5 text-slate-600">
                  <li>SKILL.md 正文（frontmatter 之后）必须是非空 Markdown 指令。</li>
                  <li>单个文件不超过 50 MiB；SKILL.md 不超过 1 MiB；整次上传不超过约 52 MiB；每个技能最多 50 个资源文件。</li>
                  <li>scripts/、references/、assets/ 下的文件按原样保存（含空文件、无后缀文件和二进制）。</li>
                  <li>.DS_Store、__pycache__、隐藏文件和 .pyc 等编译产物会自动忽略。</li>
                  <li>技能名不能与内置技能（如 agent-browser）重名；每个账号最多 20 个技能。</li>
                </ul>
              </section>
            </div>
          </div>
        </div>
      )}
    </section>
  );
}
