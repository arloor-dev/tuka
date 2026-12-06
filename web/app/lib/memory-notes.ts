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

export function memoryCategoryLabel(category: string): string {
  return MEMORY_CATEGORIES.find((item) => item.value === category)?.label ?? category;
}

export function utf8Bytes(value: string): number {
  return new TextEncoder().encode(value).length;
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
