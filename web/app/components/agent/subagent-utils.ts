// Shared pure logic for browser_agent / computer_agent subagent cards,
// step timelines, screenshot deduplication, and final-reply screenshot detection.

export interface SubagentStep {
  step: number;
  action: string;
  screenshotPath?: string;
}

export interface SubagentPartLike {
  name?: string;
  callId?: string;
  args?: unknown;
  result?: unknown;
}

export interface SubagentLocationLike {
  eventIndex: number;
  partIndex: number;
}

export interface SubagentExecutionLike {
  call: SubagentPartLike | null;
  result: SubagentPartLike | null;
  callLocation: SubagentLocationLike | null;
  resultLocation: SubagentLocationLike | null;
  invocationId?: string;
}

export interface SelectedSubagentRef {
  invocationId?: string;
  callId?: string;
  callLocation: SubagentLocationLike | null;
  resultLocation: SubagentLocationLike | null;
  fallbackExecution: SubagentExecutionLike;
}

export type SubagentStatus =
  | "submitted"
  | "running"
  | "completed"
  | "partial"
  | "interrupted"
  | "error";

export interface SubagentGalleryImage {
  src: string;
  alt: string;
}

export interface SubagentExecutionView {
  toolName: string;
  isComputer: boolean;
  title: string;
  status: SubagentStatus;
  statusLabel: string;
  task: string;
  taskPreview: string;
  latestStepLabel: string | null;
  stepsCount: number | null;
  browser: string;
  profile: string;
  mode: string;
  tabGroup: string;
  pageTitle: string;
  currentUrl: string;
  shortUrl: string;
  platform: string;
  targetApp: string;
  targetTitle: string;
  windowId: number | null;
  summary: string | null;
  errorText: string | null;
  resolvedSteps: SubagentStep[];
  remainingScreenshots: string[];
  totalScreenshotCount: number;
  galleryImages: SubagentGalleryImage[];
}

export function isSubagentToolName(name?: string | null): boolean {
  return name === "browser_agent" || name === "computer_agent";
}

export function subagentProgressKey(
  sessionId: string,
  invocationId: string,
  callId: string
): string {
  return `${sessionId}::${invocationId}::${callId}`;
}

export function isSubagentScreenshotStep(action: string): boolean {
  const trimmed = action.trim().toLowerCase();
  return trimmed === "screenshot" || trimmed === "capture";
}

export function recordSubagentProgressStep(
  existing: Map<number, SubagentStep> | undefined,
  step: number,
  action: string,
  screenshotPath?: string | null
): Map<number, SubagentStep> {
  const next = new Map(existing ?? []);
  if (!Number.isFinite(step) || step <= 0 || !action.trim()) return next;
  const prev = next.get(step);
  const cleanedShot = screenshotPath?.trim() || undefined;
  if (prev) {
    // crop_screenshot reuses the current step number; never overwrite screenshot/snapshot metadata.
    if (
      action.trim().toLowerCase() === "crop_screenshot" &&
      prev.action.trim().toLowerCase() !== "crop_screenshot"
    ) {
      return next;
    }
    next.set(step, {
      step,
      action: action.trim(),
      screenshotPath: cleanedShot ?? prev.screenshotPath,
    });
  } else {
    next.set(step, {
      step,
      action: action.trim(),
      screenshotPath: cleanedShot,
    });
  }
  return next;
}

function asObj(value: unknown): Record<string, unknown> | null {
  return value && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function readStr(obj: Record<string, unknown> | null, key: string): string {
  if (!obj) return "";
  const val = obj[key];
  return typeof val === "string" ? val.trim() : "";
}

export function backgroundTaskId(result: unknown): string {
  const obj = asObj(result);
  return obj?.notification === "automatic" || (obj?.background === true && obj.completed === false)
    ? readStr(obj, "task_id")
    : "";
}

function readNum(obj: Record<string, unknown> | null, key: string): number | null {
  if (!obj) return null;
  const val = obj[key];
  if (typeof val === "number" && Number.isFinite(val)) return val;
  if (typeof val === "string" && val.trim()) {
    const parsed = Number(val);
    if (Number.isFinite(parsed)) return parsed;
  }
  return null;
}

export function resolveSubagentSteps(
  live: Map<number, SubagentStep> | undefined,
  result: unknown
): SubagentStep[] {
  const merged = new Map<number, SubagentStep>();
  const resObj = asObj(result);

  const stepRecords = resObj?.step_records;
  if (Array.isArray(stepRecords)) {
    for (const item of stepRecords) {
      const rec = asObj(item);
      if (!rec) continue;
      const stepNum = readNum(rec, "step");
      const action = readStr(rec, "action");
      if (stepNum && stepNum > 0 && action) {
        const shot =
          readStr(rec, "screenshot_path") || readStr(rec, "screenshotPath");
        const cleanedShot = shot || undefined;
        const prev = merged.get(stepNum);
        if (prev) {
          if (
            action.toLowerCase() === "crop_screenshot" &&
            prev.action.toLowerCase() !== "crop_screenshot"
          ) {
            continue;
          }
          merged.set(stepNum, {
            step: stepNum,
            action,
            screenshotPath: cleanedShot ?? prev.screenshotPath,
          });
        } else {
          merged.set(stepNum, {
            step: stepNum,
            action,
            screenshotPath: cleanedShot,
          });
        }
      }
    }
  }

  const details = resObj?.screenshot_details;
  if (Array.isArray(details)) {
    for (const item of details) {
      const rec = asObj(item);
      if (!rec) continue;
      if (readStr(rec, "kind").toLowerCase() === "crop") continue;
      const stepNum = readNum(rec, "step");
      const shotPath = readStr(rec, "path");
      if (stepNum && stepNum > 0 && shotPath) {
        const existing = merged.get(stepNum);
        if (existing) {
          if (!existing.screenshotPath) {
            merged.set(stepNum, { ...existing, screenshotPath: shotPath });
          }
        } else {
          merged.set(stepNum, {
            step: stepNum,
            action: "screenshot",
            screenshotPath: shotPath,
          });
        }
      }
    }
  }

  if (live) {
    for (const [stepNum, entry] of live.entries()) {
      const existing = merged.get(stepNum);
      if (existing) {
        if (!existing.screenshotPath && entry.screenshotPath) {
          merged.set(stepNum, {
            ...existing,
            screenshotPath: entry.screenshotPath,
          });
        }
      } else {
        merged.set(stepNum, entry);
      }
    }
  }

  return Array.from(merged.values()).sort((a, b) => a.step - b.step);
}

export function extractSubagentScreenshots(result: unknown): string[] {
  const resObj = asObj(result);
  const shots = resObj?.screenshots;
  if (!Array.isArray(shots)) return [];
  const out: string[] = [];
  for (const item of shots) {
    if (typeof item === "string" && item.trim()) {
      out.push(item.trim());
    }
  }
  return out;
}

function tryDecodeLocalPath(raw: string): string {
  if (!raw.includes("%")) return raw;
  try {
    return decodeURIComponent(raw);
  } catch {
    return raw;
  }
}

function stripFileScheme(raw: string): string {
  const trimmed = raw.trim();
  if (/^file:\/\//i.test(trimmed)) {
    const rest = trimmed.slice(7);
    if (/^\/[A-Za-z]:/.test(rest)) return rest.slice(1);
    return rest;
  }
  return trimmed;
}

export function normalizeScreenshotPathKey(raw: string): string {
  const withoutFile = tryDecodeLocalPath(stripFileScheme(raw));
  return withoutFile.replace(/\\/g, "/").toLowerCase();
}

export function isSubagentScreenshotPath(raw: string): boolean {
  const trimmed = raw.trim();
  if (!trimmed) return false;
  const normalized = tryDecodeLocalPath(stripFileScheme(trimmed)).replace(/\\/g, "/");
  const parts = normalized.split("/").filter(Boolean);
  if (parts.length < 5) return false;
  const file = parts[parts.length - 1].toLowerCase();
  const screenshotsDir = parts[parts.length - 2].toLowerCase();
  const runDir = parts[parts.length - 5].toLowerCase();
  const validExt = /\.(?:png|jpe?g|webp|gif)$/i.test(file);
  const validPrefix = file.startsWith("shot-") || file.startsWith("crop-");
  const validRunDir = runDir === "browser-runs" || runDir === "computer-runs";
  return validExt && validPrefix && screenshotsDir === "screenshots" && validRunDir;
}

function looksLikeSpacedImageDestination(dest: string): boolean {
  const lower = dest.toLowerCase();
  if (
    dest.startsWith("/") ||
    dest.startsWith("./") ||
    dest.startsWith("../") ||
    dest.startsWith("~/") ||
    /^[A-Za-z]:[\\/]/.test(dest) ||
    lower.startsWith("file://") ||
    lower.startsWith("tuka-media://") ||
    lower.startsWith("http://") ||
    lower.startsWith("https://")
  ) {
    return true;
  }
  return /\.(?:png|jpe?g|webp|gif|svg|bmp|avif)$/i.test(lower);
}

function splitOptionalMarkdownTitle(trimmed: string): [string, string] {
  for (const quote of ['"', "'"]) {
    if (trimmed.endsWith(quote)) {
      const openIdx = trimmed.lastIndexOf(quote, trimmed.length - 2);
      if (openIdx > 0) {
        const before = trimmed.slice(0, openIdx);
        if (/\s$/.test(before) && before.trim().length > 0) {
          const dest = before.trimEnd();
          return [dest, trimmed.slice(dest.length)];
        }
      }
    }
  }
  return [trimmed, ""];
}

function normalizeLineImageDestinations(line: string): string {
  if (!line.includes("![")) return line;
  const len = line.length;
  let i = 0;
  let lastCopied = 0;
  let out = "";

  while (i < len) {
    if (line[i] === "`") {
      let ticks = 0;
      while (i + ticks < len && line[i + ticks] === "`") ticks++;
      let j = i + ticks;
      let closed = -1;
      while (j < len) {
        if (line[j] === "`") {
          let run = 0;
          while (j + run < len && line[j + run] === "`") run++;
          if (run === ticks) {
            closed = j + run;
            break;
          }
          j += run;
        } else {
          j++;
        }
      }
      i = closed >= 0 ? closed : i + ticks;
      continue;
    }

    if (line[i] === "\\" && i + 1 < len) {
      i += 2;
      continue;
    }

    if (line[i] === "!" && i + 1 < len && line[i + 1] === "[") {
      let j = i + 2;
      let bracketDepth = 1;
      while (j < len && bracketDepth > 0) {
        const ch = line[j];
        if (ch === "\\" && j + 1 < len) {
          j += 2;
        } else if (ch === "[") {
          bracketDepth++;
          j++;
        } else if (ch === "]") {
          bracketDepth--;
          j++;
        } else if (ch === "\n" || ch === "\r") {
          break;
        } else {
          j++;
        }
      }
      if (bracketDepth === 0 && j < len && line[j] === "(") {
        const openParen = j;
        let k = openParen + 1;
        let parenDepth = 1;
        while (k < len && parenDepth > 0) {
          const ch = line[k];
          if (ch === "\\" && k + 1 < len) {
            k += 2;
          } else if (ch === "(") {
            parenDepth++;
            k++;
          } else if (ch === ")") {
            parenDepth--;
            if (parenDepth === 0) break;
            k++;
          } else if (ch === "\n" || ch === "\r") {
            break;
          } else {
            k++;
          }
        }
        if (parenDepth === 0) {
          const rawInner = line.slice(openParen + 1, k).trim();
          if (rawInner && !rawInner.startsWith("<") && rawInner.includes(" ")) {
            const [dest, titleSuffix] = splitOptionalMarkdownTitle(rawInner);
            if (
              dest.includes(" ") &&
              !dest.includes("<") &&
              !dest.includes(">") &&
              looksLikeSpacedImageDestination(dest)
            ) {
              out += line.slice(lastCopied, openParen + 1) + `<${dest}>${titleSuffix}`;
              lastCopied = k;
            }
          }
          i = k + 1;
          continue;
        }
      }
    }
    i++;
  }

  return lastCopied === 0 ? line : out + line.slice(lastCopied);
}

/**
 * Wraps bare Markdown image destinations that contain spaces (such as macOS
 * `/Users/.../Application Support/tuka/.../shot-3.png`) in `<...>` outside
 * code fences and inline code spans so CommonMark parsers render them as images.
 */
export function normalizeMarkdownImageDestinations(markdown: string): string {
  if (!markdown || !markdown.includes("![")) return markdown;
  const lines = markdown.match(/[^\n]*\n|[^\n]+$/g);
  if (!lines) return markdown;
  let fenceChar = "";
  let fenceLen = 0;
  let changed = false;
  const out = lines.map((line) => {
    const trimmed = line.trim();
    if (fenceLen > 0) {
      const closeMatch = trimmed.match(/^(`{3,}|~{3,})\s*$/);
      if (closeMatch && closeMatch[1][0] === fenceChar && closeMatch[1].length >= fenceLen) {
        fenceChar = "";
        fenceLen = 0;
      }
      return line;
    }
    const openMatch = trimmed.match(/^(`{3,}|~{3,})/);
    if (openMatch) {
      fenceChar = openMatch[1][0];
      fenceLen = openMatch[1].length;
      return line;
    }
    const next = normalizeLineImageDestinations(line);
    if (next !== line) changed = true;
    return next;
  });
  return changed ? out.join("") : markdown;
}

const SUBAGENT_SCREENSHOT_PATH_RE =
  /(?:file:\/\/\/|[A-Za-z]:[\\/]|(?<![A-Za-z0-9_:/\\])\/)[^\r\n`"'()<>:：，。；！？（）【】]+?[\\/](?:browser-runs|computer-runs)[\\/][^\\/\s`"'()<>:：，。；！？（）【】]+[\\/][^\\/\s`"'()<>:：，。；！？（）【】]+[\\/]screenshots[\\/](?:shot|crop)-[^\\/\s`"'()<>:：，。；！？（）【】]+\.(?:png|jpe?g|webp|gif)/gi;

const MARKDOWN_IMAGE_SRC_RE =
  /!\[[^\]]*\]\((?:<([^>\r\n]+)>|([^)\r\n]+?))(?:\s+"[^"]*")?\)/g;

export function extractUnembeddedSubagentScreenshots(markdown: string): string[] {
  if (!markdown) return [];
  const lower = markdown.toLowerCase();
  if (!lower.includes("browser-runs") && !lower.includes("computer-runs")) {
    return [];
  }
  const normalizedMarkdown = normalizeMarkdownImageDestinations(markdown);
  const embeddedKeys = new Set<string>();
  for (const match of normalizedMarkdown.matchAll(MARKDOWN_IMAGE_SRC_RE)) {
    const src = (match[1] ?? match[2])?.trim();
    if (src) embeddedKeys.add(normalizeScreenshotPathKey(src));
  }
  const seen = new Set<string>(embeddedKeys);
  const results: string[] = [];
  for (const match of normalizedMarkdown.matchAll(SUBAGENT_SCREENSHOT_PATH_RE)) {
    const candidate = match[0].replace(/[.,;)\]。，；]+$/, "");
    if (!isSubagentScreenshotPath(candidate)) continue;
    const key = normalizeScreenshotPathKey(candidate);
    if (!seen.has(key)) {
      seen.add(key);
      results.push(candidate);
    }
  }
  return results;
}

export function formatShortUrl(rawUrl: string): string {
  const trimmed = rawUrl.trim();
  if (!trimmed) return "";
  try {
    const parsed = new URL(trimmed);
    const path = parsed.pathname.replace(/\/+$/, "");
    const combined = `${parsed.host}${path}`;
    return combined.length > 56 ? `${combined.slice(0, 55)}…` : combined;
  } catch {
    return trimmed.length > 56 ? `${trimmed.slice(0, 55)}…` : trimmed;
  }
}

export function browserDisplayName(raw: string): string {
  switch (raw.toLowerCase()) {
    case "edge":
      return "Microsoft Edge";
    case "chrome":
      return "Google Chrome";
    default:
      return raw;
  }
}

export function browserModeDisplayName(raw: string): string {
  switch (raw) {
    case "extension_bridge":
    case "extension":
    case "attached":
      return "扩展接管";
    case "direct_cdp":
      return "直连 CDP";
    case "launched":
    case "staged":
      return "独立会话";
    default:
      return raw;
  }
}

export function platformDisplayName(raw: string): string {
  switch (raw.toLowerCase()) {
    case "windows":
      return "Windows";
    case "darwin":
    case "macos":
      return "macOS";
    default:
      return raw;
  }
}

export function buildSubagentExecutionView(
  execution: SubagentExecutionLike,
  liveSteps: Map<number, SubagentStep> | undefined,
  sessionRunning: boolean,
  taskLabels?: Record<string, string>
): SubagentExecutionView {
  const toolName = execution.call?.name || execution.result?.name || "browser_agent";
  const isComputer = toolName === "computer_agent";
  const title = isComputer ? "桌面操控子代理" : "浏览器子代理";
  const argsObj = asObj(execution.call?.args);
  const resObj = asObj(execution.result?.result);

  const completed = execution.result !== null;
  const done = completed || !sessionRunning;
  const rawError = resObj?.error;
  const errorText =
    typeof rawError === "string"
      ? rawError.trim() || null
      : rawError != null
        ? JSON.stringify(rawError)
        : null;
  const stopReason = readStr(resObj, "stop_reason").toLowerCase();
  const interrupted =
    (done && !completed) ||
    stopReason === "cancelled" ||
    stopReason === "user_steer" ||
    stopReason === "human_takeover" ||
    Boolean(
      errorText &&
        (errorText.toLowerCase().includes("cancelled") ||
          errorText.toLowerCase().includes("canceled"))
    );
  const isError = !interrupted && Boolean(errorText);
  const isPartial = resObj?.partial === true;

  const taskId = backgroundTaskId(resObj);
  const status: SubagentStatus = taskId ? "submitted" : !done
    ? "running"
    : interrupted
      ? "interrupted"
      : isError
        ? "error"
        : isPartial
          ? "partial"
          : "completed";
  const statusLabel = status === "submitted" ? `${taskLabels?.[taskId] ?? "已提交后台"} ${taskId.slice(0,6)}` :
    status === "running"
      ? "运行中"
      : status === "interrupted"
        ? "已停止"
        : status === "error"
          ? "执行失败"
          : status === "partial"
            ? "部分完成"
            : "已完成";

  const task = readStr(argsObj, "task");
  const taskPreview = (task.split(/\r?\n/)[0] || "").trim().slice(0, 120);

  const resolvedSteps = resolveSubagentSteps(liveSteps, execution.result?.result);
  let latestStepLabel: string | null = null;
  if (liveSteps && liveSteps.size > 0) {
    let maxStep = -1;
    let latest: SubagentStep | null = null;
    for (const [n, entry] of liveSteps.entries()) {
      if (n > maxStep) {
        maxStep = n;
        latest = entry;
      }
    }
    if (latest) {
      latestStepLabel = `第 ${String(latest.step).padStart(2, "0")} 步 · ${latest.action}`;
    }
  }
  const stepsFromRes = readNum(resObj, "steps");
  const stepsCount =
    stepsFromRes && stepsFromRes > 0
      ? stepsFromRes
      : resolvedSteps.length > 0
        ? resolvedSteps.length
        : null;

  const browser = readStr(resObj, "browser");
  const profile = readStr(resObj, "profile");
  const mode = readStr(resObj, "mode");
  const tabGroup = readStr(resObj, "tab_group") || readStr(argsObj, "tab_group");
  const pageTitle = readStr(resObj, "page_title");
  const currentUrl = readStr(resObj, "current_url");
  const shortUrl = formatShortUrl(currentUrl);

  const platform = readStr(resObj, "platform");
  const targetApp = readStr(resObj, "target_app") || readStr(argsObj, "app");
  const targetTitle = readStr(argsObj, "title");
  const windowId = readNum(argsObj, "window_id");

  const summary =
    resObj && !errorText
      ? readStr(resObj, "summary") || JSON.stringify(resObj, null, 2)
      : null;

  const allScreenshots = extractSubagentScreenshots(execution.result?.result);
  const inlineKeys = new Set<string>();
  const galleryImages: SubagentGalleryImage[] = [];

  for (const step of resolvedSteps) {
    if (isSubagentScreenshotStep(step.action) && step.screenshotPath) {
      inlineKeys.add(normalizeScreenshotPathKey(step.screenshotPath));
      galleryImages.push({
        src: step.screenshotPath,
        alt: `第 ${String(step.step).padStart(2, "0")} 步 · ${step.action}`,
      });
    }
  }
  const remainingScreenshots = allScreenshots.filter(
    (shot) => !inlineKeys.has(normalizeScreenshotPathKey(shot))
  );
  remainingScreenshots.forEach((shot, idx) => {
    const fileName =
      shot.replace(/\\/g, "/").split("/").pop() || `页面截图 ${idx + 1}`;
    galleryImages.push({ src: shot, alt: fileName });
  });

  return {
    toolName,
    isComputer,
    title,
    status,
    statusLabel,
    task,
    taskPreview,
    latestStepLabel,
    stepsCount,
    browser,
    profile,
    mode,
    tabGroup,
    pageTitle,
    currentUrl,
    shortUrl,
    platform,
    targetApp,
    targetTitle,
    windowId,
    summary,
    errorText,
    resolvedSteps,
    remainingScreenshots,
    totalScreenshotCount: galleryImages.length,
    galleryImages,
  };
}
