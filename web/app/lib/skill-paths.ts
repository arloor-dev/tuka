/** 文件夹上传时自动丢掉的系统/缓存路径，避免 media-gateway 因文件类型拒绝整次提交。 */
const IGNORED_SEGMENTS = new Set([
  "__pycache__",
  "__macosx",
  "node_modules",
  "thumbs.db",
  "desktop.ini",
]);

const IGNORED_EXTENSIONS = new Set([
  ".pyc",
  ".pyo",
  ".pyd",
  ".class",
  ".so",
  ".dylib",
  ".o",
]);

export function shouldIgnoreSkillPath(resourcePath: string): boolean {
  const normalized = resourcePath.replace(/\\/g, "/");
  for (const segment of normalized.split("/")) {
    if (!segment) continue;
    const lower = segment.toLowerCase();
    if ((segment.startsWith(".") && segment !== "." && segment !== "..") || IGNORED_SEGMENTS.has(lower)) {
      return true;
    }
    const dot = lower.lastIndexOf(".");
    if (dot >= 0 && IGNORED_EXTENSIONS.has(lower.slice(dot))) {
      return true;
    }
  }
  return false;
}
