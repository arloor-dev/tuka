export const MAX_ATTACHMENT_BYTES = 10 * 1024 * 1024;
export const MAX_ATTACHMENTS_PER_TURN = 4;

export const IMAGE_MIME_TYPES = new Set([
  "image/jpeg",
  "image/png",
  "image/webp",
  "image/gif",
]);

const IMAGE_EXTENSIONS = new Map<string, string>([
  ["jpg", "image/jpeg"],
  ["jpeg", "image/jpeg"],
  ["png", "image/png"],
  ["webp", "image/webp"],
  ["gif", "image/gif"],
]);

const TEXT_EXTENSIONS = new Set([
  "txt", "text", "log", "conf", "ini", "toml", "c", "cc", "cpp", "cxx", "h", "hpp",
  "java", "kt", "kts", "go", "rs", "py", "rb", "php", "swift", "dart", "lua", "r",
  "js", "mjs", "jsx", "ts", "tsx", "css", "sql", "sh", "bash", "zsh", "ps1", "tex",
]);

const DOCUMENT_MIME_TYPES = new Map<string, string>([
  ["pdf", "application/pdf"],
  ["md", "text/markdown"],
  ["markdown", "text/markdown"],
  ["csv", "text/csv"],
  ["tsv", "text/tsv"],
  ["json", "application/json"],
  ["xml", "text/xml"],
  ["html", "text/html"],
  ["htm", "text/html"],
  ["yaml", "application/yaml"],
  ["yml", "application/yaml"],
  ...Array.from(TEXT_EXTENSIONS, (extension) => [extension, "text/plain"] as const),
]);

export const DOCUMENT_ACCEPT = Array.from(DOCUMENT_MIME_TYPES.keys())
  .map((extension) => `.${extension}`)
  .join(",");

export function documentMimeType(name: string): string | null {
  const dot = name.lastIndexOf(".");
  if (dot < 0 || dot === name.length - 1) return null;
  return DOCUMENT_MIME_TYPES.get(name.slice(dot + 1).toLowerCase()) || null;
}

export function imageMimeType(name: string, declaredMimeType: string): string | null {
  const declared = declaredMimeType.trim().toLowerCase();
  if (IMAGE_MIME_TYPES.has(declared)) return declared;
  const dot = name.lastIndexOf(".");
  if (dot < 0 || dot === name.length - 1) return null;
  return IMAGE_EXTENSIONS.get(name.slice(dot + 1).toLowerCase()) || null;
}

export function normalizedAttachmentMimeType(
  name: string,
  declaredMimeType: string
): string | null {
  const imageType = imageMimeType(name, declaredMimeType);
  if (imageType) return imageType;
  return documentMimeType(name);
}

export function isSupportedDocument(name: string, mimeType: string): boolean {
  return documentMimeType(name) === mimeType.trim().toLowerCase();
}

export const DOCUMENT_FORMAT_LABEL =
  "PDF、TXT/Markdown、JSON、CSV/TSV、HTML/XML/YAML 或常见代码文件";

export function modelSupportsImages(model: string): boolean {
  return model === "openai" || model === "grok" || model === "deepseek" || model === "opencode-go";
}

export function modelSupportsFiles(model: string): boolean {
  return model === "openai";
}
