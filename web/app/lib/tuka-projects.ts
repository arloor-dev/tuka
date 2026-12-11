const STORAGE_KEY = "tuka_web_selected_project_v1";
const NAME_STORAGE_KEY = "tuka_web_selected_project_names_v1";

function readStore(key: string): Record<string, string> {
  if (typeof window === "undefined") return {};
  try {
    const raw = window.localStorage.getItem(key);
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

function writeStore(key: string, value: Record<string, string>): void {
  if (typeof window === "undefined") return;
  try {
    window.localStorage.setItem(key, JSON.stringify(value));
  } catch {
    // Ignore quota / private-mode failures; in-memory selection still works.
  }
}

export function readStoredProjectId(targetId: string): string {
  const id = targetId.trim();
  if (!id) return "";
  return readStore(STORAGE_KEY)[id] || "";
}

export function readStoredProjectName(targetId: string): string {
  const id = targetId.trim();
  if (!id) return "";
  return readStore(NAME_STORAGE_KEY)[id] || "";
}

export function writeStoredProjectId(
  targetId: string,
  projectId: string,
  projectName?: string,
): void {
  if (typeof window === "undefined") return;
  const id = targetId.trim();
  if (!id) return;
  const nextIds = { ...readStore(STORAGE_KEY) };
  const nextNames = { ...readStore(NAME_STORAGE_KEY) };
  const value = projectId.trim();
  if (value) {
    nextIds[id] = value;
    if (projectName !== undefined) {
      const cleanedName = projectName.trim();
      if (cleanedName) nextNames[id] = cleanedName;
      else delete nextNames[id];
    }
  } else {
    delete nextIds[id];
    delete nextNames[id];
  }
  writeStore(STORAGE_KEY, nextIds);
  writeStore(NAME_STORAGE_KEY, nextNames);
}
