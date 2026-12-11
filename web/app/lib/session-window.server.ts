import { createHash } from "node:crypto";

const DEFAULT_BEFORE_LIMIT = 60;
const MAX_WINDOW_LIMIT = 500;
const MAX_TOOL_PAIR_NUDGE_BACK = 24;

interface RawEventPart {
  type?: unknown;
  callId?: unknown;
  call_id?: unknown;
  id?: unknown;
}

interface RawEvent {
  author?: unknown;
  role?: unknown;
  invocationId?: unknown;
  invocation_id?: unknown;
  parts?: unknown;
}

function asObject(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function readString(obj: Record<string, unknown> | null, keys: readonly string[]): string {
  if (!obj) return "";
  for (const key of keys) {
    const val = obj[key];
    if (typeof val === "string" && val.trim()) return val.trim();
  }
  return "";
}

function isUserAuthor(event: unknown): boolean {
  const rec = asObject(event);
  const author = readString(rec, ["author", "role"]).toLowerCase();
  return author === "user" || author === "human";
}

function eventInvocationId(event: unknown): string {
  return readString(asObject(event), ["invocationId", "invocation_id"]);
}

function eventParts(event: unknown): RawEventPart[] {
  const rec = asObject(event);
  return Array.isArray(rec?.parts) ? (rec.parts as RawEventPart[]) : [];
}

function partCallId(part: RawEventPart): string {
  return readString(asObject(part), ["callId", "call_id", "id"]);
}

function nudgeWindowStartForToolPairs(events: unknown[], start: number, end: number): number {
  if (start <= 0 || start >= end) return start;
  const minStart = Math.max(0, start - MAX_TOOL_PAIR_NUDGE_BACK);
  let cursor = start;
  while (cursor > minStart) {
    const calls = new Set<string>();
    const unmatched = new Set<string>();
    for (let i = cursor; i < end; i++) {
      const invId = eventInvocationId(events[i]);
      for (const part of eventParts(events[i])) {
        const callId = partCallId(part);
        if (!callId) continue;
        const key = `${invId}\u0000${callId}`;
        if (part.type === "tool_call") {
          calls.add(key);
        } else if (part.type === "tool_result" && !calls.has(key)) {
          unmatched.add(key);
        }
      }
    }
    if (unmatched.size === 0) break;
    let matchedIdx = -1;
    for (let i = cursor - 1; i >= minStart; i--) {
      const invId = eventInvocationId(events[i]);
      for (const part of eventParts(events[i])) {
        if (part.type === "tool_call") {
          const callId = partCallId(part);
          if (callId && unmatched.has(`${invId}\u0000${callId}`)) {
            matchedIdx = i;
            break;
          }
        }
      }
      if (matchedIdx >= 0) break;
    }
    if (matchedIdx < 0) break;
    cursor = matchedIdx;
  }
  return cursor;
}

function parsePositiveInt(raw: string | null): number | null {
  if (!raw || !raw.trim()) return null;
  if (!/^\d+$/.test(raw.trim())) return null;
  const n = Number.parseInt(raw.trim(), 10);
  return Number.isSafeInteger(n) && n > 0 ? n : null;
}

function parseNonNegativeInt(raw: string | null): number | null {
  if (!raw || !raw.trim()) return null;
  if (!/^\d+$/.test(raw.trim())) return null;
  const n = Number.parseInt(raw.trim(), 10);
  return Number.isSafeInteger(n) && n >= 0 ? n : null;
}

export function formatWeakETag(body: Uint8Array): string {
  const digest = createHash("sha256").update(body).digest("hex").slice(0, 32);
  return `W/"${digest}"`;
}

function normalizeETagToken(raw: string): string {
  let trimmed = raw.trim();
  if (trimmed.startsWith("W/") || trimmed.startsWith("w/")) {
    trimmed = trimmed.slice(2).trim();
  }
  return trimmed;
}

export function etagMatches(ifNoneMatch: string | null, etag: string | null): boolean {
  if (!ifNoneMatch?.trim() || !etag?.trim()) return false;
  const target = normalizeETagToken(etag);
  for (const candidate of ifNoneMatch.split(",")) {
    const trimmed = candidate.trim();
    if (trimmed === "*" || normalizeETagToken(trimmed) === target) {
      return true;
    }
  }
  return false;
}

export function isSingleSessionDetailPath(splat: string): boolean {
  const cleaned = splat.replace(/^\/+|\/+$/g, "");
  return /^sessions\/[^/]+$/.test(cleaned);
}

/**
 * Applies proxy-side tail/before windowing when the client requested a window
 * (`tail` or `before`) and an older upstream tukad returned the full unwindowed
 * `events` array (no `eventsOffset` field).
 */
export function maybeSliceSessionPayload(
  rawBytes: Uint8Array<ArrayBuffer>,
  searchParams: URLSearchParams,
): Uint8Array<ArrayBuffer> {
  const tail = parsePositiveInt(searchParams.get("tail"));
  const before = parseNonNegativeInt(searchParams.get("before"));
  if (tail === null && before === null) {
    return rawBytes;
  }
  if (tail !== null && before !== null) {
    return rawBytes;
  }

  let parsed: unknown;
  try {
    parsed = JSON.parse(new TextDecoder().decode(rawBytes));
  } catch {
    return rawBytes;
  }
  const root = asObject(parsed);
  if (!root || !Array.isArray(root.events)) {
    return rawBytes;
  }
  // New daemon already sliced the session natively.
  if (typeof root.eventsOffset === "number") {
    return rawBytes;
  }

  const events = root.events as RawEvent[];
  const total = events.length;
  let start = 0;
  let end = total;

  if (before !== null) {
    const parsedLimit = parsePositiveInt(searchParams.get("limit")) ?? DEFAULT_BEFORE_LIMIT;
    const limit = Math.min(parsedLimit, MAX_WINDOW_LIMIT);
    end = Math.min(before, total);
    start = Math.max(0, end - limit);
    start = nudgeWindowStartForToolPairs(events, start, end);
  } else if (tail !== null) {
    const cappedTail = Math.min(tail, MAX_WINDOW_LIMIT);
    start = Math.max(0, total - cappedTail);
    const includeLastUserRaw = (searchParams.get("includeLastUser") ?? "").trim().toLowerCase();
    const includeLastUser = includeLastUserRaw === "1" || includeLastUserRaw === "true";
    if (includeLastUser && total > 0) {
      const maxWithUser = Math.min(Math.max(cappedTail * 3, 120), MAX_WINDOW_LIMIT);
      for (let i = total - 1; i >= 0; i--) {
        if (isUserAuthor(events[i])) {
          if (total - i <= maxWithUser && i < start) {
            start = i;
          }
          break;
        }
      }
    }
    start = nudgeWindowStartForToolPairs(events, start, total);
  }

  const slicedPayload = {
    ...root,
    events: events.slice(start, end),
    totalEvents: total,
    eventsOffset: start,
    hasMoreEvents: start > 0,
  };
  return new TextEncoder().encode(JSON.stringify(slicedPayload));
}
