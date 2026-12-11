const STORAGE_KEY = "tuka_web_selected_project_v1";

function readStore(): Record<string, string> {
  if (typeof window === "undefined") return {};
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) return {};
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    return Object.fromEntries(
      Object.entries(parsed).filter(
        (entry): entry is [string, string] =>
          typeof entry[0] === "string" && typeof entry[1] === "string",
      ),
    );
  } catch {
    return {};
  }
}

export function readStoredProjectId(targetId: string): string {
  const id = targetId.trim();
  if (!id) return "";
  return readStore()[id] || "";
}

export function writeStoredProjectId(targetId: string, projectId: string): void {
  if (typeof window === "undefined") return;
  const id = targetId.trim();
  if (!id) return;
  const next = { ...readStore() };
  const value = projectId.trim();
  if (value) next[id] = value;
  else delete next[id];
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(next));
  } catch {
    // Ignore quota / private-mode failures; in-memory selection still works.
  }
}
