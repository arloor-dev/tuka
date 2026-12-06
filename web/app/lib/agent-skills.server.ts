// Server-side helpers for the user skill BFF routes. The BFF re-parses the
// browser's multipart submission and rebuilds it for tuke so oversized or
// malformed bodies are rejected here instead of occupying the upstream.

import { shouldIgnoreSkillPath } from "~/lib/skill-paths";

const SKILL_NAME_PATTERN = /^[a-z0-9]+(?:-[a-z0-9]+)*$/;
const MAX_SKILL_NAME_LENGTH = 64;
// Matches tuke's whole-submission bound (one 50 MiB resource + SKILL.md).
const MAX_SKILL_UPLOAD_BYTES = 52 * 1024 * 1024;

export function validateSkillName(name: string | undefined): string | null {
  if (!name) return null;
  const normalized = name.trim();
  if (
    !normalized ||
    normalized.length > MAX_SKILL_NAME_LENGTH ||
    !SKILL_NAME_PATTERN.test(normalized)
  ) {
    return null;
  }
  return normalized;
}

export type SkillUploadFormResult =
  | { ok: true; form: FormData }
  | { ok: false; response: Response };

export async function readSkillUploadForm(
  request: Request,
): Promise<SkillUploadFormResult> {
  const declaredLength = Number(request.headers.get("content-length") || "0");
  if (Number.isFinite(declaredLength) && declaredLength > MAX_SKILL_UPLOAD_BYTES) {
    return {
      ok: false,
      response: Response.json(
        { ok: false, error: "技能文件总大小超过上限。" },
        { status: 413 },
      ),
    };
  }

  let inbound: FormData;
  try {
    inbound = await request.formData();
  } catch {
    return {
      ok: false,
      response: Response.json(
        { ok: false, error: "请求必须是 multipart/form-data。" },
        { status: 400 },
      ),
    };
  }

  const outbound = new FormData();
  let hasSkillMD = false;
  for (const [fieldName, value] of inbound.entries()) {
    if (!(value instanceof File)) continue;
    if (fieldName !== "SKILL.md" && shouldIgnoreSkillPath(fieldName)) continue;
    if (fieldName === "SKILL.md") hasSkillMD = true;
    outbound.append(fieldName, value, value.name || fieldName);
  }
  if (!hasSkillMD) {
    return {
      ok: false,
      response: Response.json(
        { ok: false, error: "缺少 SKILL.md 文件。" },
        { status: 400 },
      ),
    };
  }
  return { ok: true, form: outbound };
}
