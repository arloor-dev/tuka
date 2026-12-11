export type MemoryCategory = "preference" | "feedback" | "fact" | "project";

export interface MemoryNote {
  path: string;
  name: string;
  summary: string;
  category: MemoryCategory | string;
  scope: string;
  revision: string;
  updatedAt: string;
  sources?: { sessionId: string; eventId: string }[] | null;
}

export interface MemoryFile {
  path: string;
  content: string;
  revision: string;
}

export const MEMORY_CATEGORIES: {
  value: MemoryCategory;
  label: string;
  hint: string;
}[] = [
  { value: "preference", label: "偏好", hint: "回答风格、语言、习惯等" },
  { value: "feedback", label: "反馈", hint: "对助手表现的纠正或要求" },
  { value: "fact", label: "事实", hint: "关于你的稳定信息" },
  { value: "project", label: "项目", hint: "特定项目或场景，需要填写具体范围" },
];

export const MEMORY_LIMITS = {
  nameBytes: 200,
  summaryBytes: 1024,
  scopeBytes: 256,
  fileBytes: 32 * 1024,
};

const CATEGORY_LABEL_MAP = new Map<string, string>(
  MEMORY_CATEGORIES.map((item) => [item.value, item.label]),
);

const CATEGORY_HINT_MAP = new Map<string, string>(
  MEMORY_CATEGORIES.map((item) => [item.value, item.hint]),
);

const UTF8_ENCODER = new TextEncoder();

const UPDATED_AT_FORMATTER = new Intl.DateTimeFormat("zh-CN", {
  hour12: false,
  year: "numeric",
  month: "numeric",
  day: "numeric",
  hour: "2-digit",
  minute: "2-digit",
  second: "2-digit",
});

export function memoryCategoryLabel(category: string): string {
  return CATEGORY_LABEL_MAP.get(category) ?? category;
}

export function memoryCategoryHint(category: string): string {
  return CATEGORY_HINT_MAP.get(category) ?? "";
}

export function formatMemoryUpdatedAt(value?: string): string {
  if (!value) return "";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return value;
  return UPDATED_AT_FORMATTER.format(date);
}

export function utf8Bytes(value: string): number {
  return UTF8_ENCODER.encode(value).length;
}

export interface PreparedMemoryNote {
  note: MemoryNote;
  categoryLabel: string;
  updatedAtLabel: string;
  searchText: string;
}

export interface PreparedMemoryIndex {
  items: PreparedMemoryNote[];
  categoryCounts: Record<string, number>;
}

function compareUpdatedAtDesc(a: MemoryNote, b: MemoryNote): number {
  const aKey = a.updatedAt || "";
  const bKey = b.updatedAt || "";
  if (aKey === bKey) return a.path < b.path ? -1 : a.path > b.path ? 1 : 0;
  return bKey > aKey ? 1 : -1;
}

/**
 * Single-pass precomputation when the note list changes: sorts once by updatedAt desc,
 * formats timestamps via a shared Intl.DateTimeFormat instance, computes per-category counts,
 * and pre-lowercases searchable fields so search keystrokes avoid redundant allocations.
 */
export function prepareMemoryIndex(notes: readonly MemoryNote[]): PreparedMemoryIndex {
  const categoryCounts: Record<string, number> = {};
  const sorted = [...notes].sort(compareUpdatedAtDesc);
  const items: PreparedMemoryNote[] = new Array(sorted.length);
  for (let i = 0; i < sorted.length; i += 1) {
    const note = sorted[i];
    categoryCounts[note.category] = (categoryCounts[note.category] ?? 0) + 1;
    items[i] = {
      note,
      categoryLabel: memoryCategoryLabel(note.category),
      updatedAtLabel: formatMemoryUpdatedAt(note.updatedAt),
      searchText: `${note.name}\n${note.summary}\n${note.scope}`.toLowerCase(),
    };
  }
  return { items, categoryCounts };
}

export function filterPreparedMemories(
  items: readonly PreparedMemoryNote[],
  category: string,
  query: string,
): PreparedMemoryNote[] {
  const keyword = query.trim().toLowerCase();
  if (category === "all" && !keyword) {
    return items as PreparedMemoryNote[];
  }
  const filtered: PreparedMemoryNote[] = [];
  for (let i = 0; i < items.length; i += 1) {
    const item = items[i];
    if (category !== "all" && item.note.category !== category) continue;
    if (keyword && !item.searchText.includes(keyword)) continue;
    filtered.push(item);
  }
  return filtered;
}

export function isMemoryNotePayload(value: unknown): value is MemoryNote {
  if (!value || typeof value !== "object") return false;
  const candidate = value as Record<string, unknown>;
  return (
    typeof candidate.path === "string" &&
    candidate.path.length > 0 &&
    typeof candidate.name === "string" &&
    typeof candidate.summary === "string" &&
    typeof candidate.category === "string" &&
    typeof candidate.scope === "string" &&
    typeof candidate.revision === "string" &&
    typeof candidate.updatedAt === "string"
  );
}

export function upsertMemoryNote(notes: readonly MemoryNote[], next: MemoryNote): MemoryNote[] {
  const index = notes.findIndex((item) => item.path === next.path);
  if (index < 0) return [next, ...notes];
  const updated = notes.slice();
  updated[index] = next;
  return updated;
}

export function removeMemoryNote(notes: readonly MemoryNote[], path: string): MemoryNote[] {
  const index = notes.findIndex((item) => item.path === path);
  if (index < 0) return notes as MemoryNote[];
  return notes.filter((item) => item.path !== path);
}

export interface CachedMemoryFile {
  revision: string;
  content: string;
  body: string;
}

/**
 * Bounded LRU cache keyed by `${targetKey}\0${path}` for note file contents.
 * Cache hits require an exact revision match so stale edits/views never leak across updates.
 */
export class MemoryFileCache {
  private readonly maxEntries: number;
  private readonly entries = new Map<string, CachedMemoryFile>();

  constructor(maxEntries = 64) {
    this.maxEntries = Math.max(1, maxEntries);
  }

  private key(targetKey: string, path: string): string {
    return `${targetKey}\0${path}`;
  }

  get(targetKey: string, path: string, expectedRevision: string): CachedMemoryFile | null {
    if (!expectedRevision) return null;
    const k = this.key(targetKey, path);
    const entry = this.entries.get(k);
    if (!entry) return null;
    if (entry.revision !== expectedRevision) {
      this.entries.delete(k);
      return null;
    }
    this.entries.delete(k);
    this.entries.set(k, entry);
    return entry;
  }

  set(targetKey: string, path: string, revision: string, content: string): CachedMemoryFile {
    const k = this.key(targetKey, path);
    const entry: CachedMemoryFile = {
      revision,
      content,
      body: memoryBody(content),
    };
    this.entries.delete(k);
    if (this.entries.size >= this.maxEntries) {
      const oldest = this.entries.keys().next().value;
      if (oldest !== undefined) this.entries.delete(oldest);
    }
    this.entries.set(k, entry);
    return entry;
  }

  delete(targetKey: string, path: string): void {
    this.entries.delete(this.key(targetKey, path));
  }

  clear(): void {
    this.entries.clear();
  }
}

export function memoryFileUrl(path: string): string {
  const name = path.startsWith("notes/") ? path.slice("notes/".length) : path;
  return `/api/agent/memories/files/notes/${encodeURIComponent(name)}`;
}

// The server rewrites revision, updated_at and sources; clients only send the
// editable fields. JSON strings are valid YAML double-quoted scalars.
export function buildMemoryContent(fields: {
  name: string;
  summary: string;
  category: string;
  scope: string;
  body: string;
}): string {
  return [
    "---",
    `name: ${JSON.stringify(fields.name.trim())}`,
    `summary: ${JSON.stringify(fields.summary.trim())}`,
    `category: ${fields.category}`,
    `scope: ${JSON.stringify(fields.scope.trim())}`,
    "---",
    "",
    fields.body.trim(),
    "",
  ].join("\n");
}

export function memoryBody(content: string): string {
  const normalized = content.replace(/\r\n/g, "\n");
  if (!normalized.startsWith("---\n")) return normalized.trim();
  const end = normalized.indexOf("\n---\n", 4);
  return end < 0 ? "" : normalized.slice(end + 5).trim();
}

// New notes are named after their title. Characters tuke rejects in note
// paths become hyphens, and the name stays well under its 200-byte limit.
export function memoryPathForName(name: string, taken: Iterable<string>): string {
  const used = new Set(taken);
  let base = Array.from(
    name
      .trim()
      .replace(/[/\\:\s\u0000-\u001f]+/g, "-")
      .replace(/^[.-]+/, "")
      .replace(/-+$/, ""),
  )
    .slice(0, 48)
    .join("");
  if (!base) base = "note";
  let candidate = `notes/${base}.md`;
  for (let suffix = 2; used.has(candidate); suffix += 1) {
    candidate = `notes/${base}-${suffix}.md`;
  }
  return candidate;
}

export async function memoryErrorMessage(
  response: Response,
  fallback: string,
): Promise<string> {
  const payload = (await response.json().catch(() => null)) as
    | { message?: string; error?: string; code?: string }
    | null;
  switch (response.status) {
    case 400:
      return "内容不合法：名称、摘要、范围和正文都需要填写，项目类记忆不能使用 global 范围。";
    case 404:
      return "这条记忆不存在或已被删除。";
    case 409:
      return "这条记忆已被修改（可能是 AI 刚更新了它），列表已刷新，请基于最新内容重试。";
    case 413:
      return "已达上限：最多 200 条记忆，每条不超过 32 KiB。请合并或删除部分记忆。";
    case 503:
      return "长期记忆未启用。";
  }
  return payload?.message || payload?.error || fallback;
}
