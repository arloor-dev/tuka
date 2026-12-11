import assert from "node:assert/strict";
import { test } from "node:test";

import {
  etagMatches,
  formatWeakETag,
  isSingleSessionDetailPath,
  maybeSliceSessionPayload,
} from "./session-window.server";

test("isSingleSessionDetailPath matches single session detail only", () => {
  assert.equal(isSingleSessionDetailPath("sessions/abc-123"), true);
  assert.equal(isSingleSessionDetailPath("/sessions/abc-123/"), true);
  assert.equal(isSingleSessionDetailPath("sessions"), false);
  assert.equal(isSingleSessionDetailPath("sessions/abc-123/run_events"), false);
  assert.equal(isSingleSessionDetailPath("sessions/abc-123/cancel"), false);
});

test("maybeSliceSessionPayload slices tail and preserves tool pairs for legacy daemon", () => {
  const fullPayload = {
    session: { id: "s1", title: "Demo" },
    running: false,
    events: [
      { id: "e0", author: "user", parts: [{ type: "text", text: "q1" }] },
      {
        id: "e1",
        invocationId: "inv1",
        author: "assistant",
        parts: [{ type: "tool_call", callId: "c1", name: "Read" }],
      },
      {
        id: "e2",
        invocationId: "inv1",
        author: "assistant",
        parts: [{ type: "tool_result", callId: "c1", name: "Read" }],
      },
      { id: "e3", author: "assistant", parts: [{ type: "text", text: "a1" }] },
      { id: "e4", author: "user", parts: [{ type: "text", text: "q2" }] },
      {
        id: "e5",
        invocationId: "inv2",
        author: "assistant",
        parts: [{ type: "tool_call", callId: "c2", name: "shell" }],
      },
      {
        id: "e6",
        invocationId: "inv2",
        author: "assistant",
        parts: [{ type: "tool_result", callId: "c2", name: "shell" }],
      },
      { id: "e7", author: "assistant", parts: [{ type: "text", text: "a2" }] },
    ],
  };
  const raw = new TextEncoder().encode(JSON.stringify(fullPayload));

  // Without tail/before -> untouched
  const untouched = maybeSliceSessionPayload(raw, new URLSearchParams());
  assert.equal(untouched, raw);

  // tail=2 lands on e6 (tool_result), nudges back to e5 (tool_call)
  const tailBytes = maybeSliceSessionPayload(raw, new URLSearchParams("tail=2"));
  const tailParsed = JSON.parse(new TextDecoder().decode(tailBytes));
  assert.equal(tailParsed.totalEvents, 8);
  assert.equal(tailParsed.eventsOffset, 5);
  assert.equal(tailParsed.hasMoreEvents, true);
  assert.deepEqual(
    tailParsed.events.map((e: { id: string }) => e.id),
    ["e5", "e6", "e7"],
  );

  // tail=2&includeLastUser=1 includes e4
  const tailUserBytes = maybeSliceSessionPayload(
    raw,
    new URLSearchParams("tail=2&includeLastUser=1"),
  );
  const tailUserParsed = JSON.parse(new TextDecoder().decode(tailUserBytes));
  assert.equal(tailUserParsed.eventsOffset, 4);
  assert.deepEqual(
    tailUserParsed.events.map((e: { id: string }) => e.id),
    ["e4", "e5", "e6", "e7"],
  );

  // before=4&limit=2 lands on [e2, e3], nudges back to e1
  const beforeBytes = maybeSliceSessionPayload(
    raw,
    new URLSearchParams("before=4&limit=2"),
  );
  const beforeParsed = JSON.parse(new TextDecoder().decode(beforeBytes));
  assert.equal(beforeParsed.eventsOffset, 1);
  assert.equal(beforeParsed.hasMoreEvents, true);
  assert.deepEqual(
    beforeParsed.events.map((e: { id: string }) => e.id),
    ["e1", "e2", "e3"],
  );

  // Already sliced by new daemon -> untouched
  const preSlicedRaw = new TextEncoder().encode(
    JSON.stringify({ ...fullPayload, eventsOffset: 4, totalEvents: 8, hasMoreEvents: true }),
  );
  assert.equal(
    maybeSliceSessionPayload(preSlicedRaw, new URLSearchParams("tail=2")),
    preSlicedRaw,
  );
});

test("weak ETag formatting and matching", () => {
  const bytes = new TextEncoder().encode('{"ok":true}');
  const etag = formatWeakETag(bytes);
  assert.match(etag, /^W\/"[0-9a-f]{32}"$/);
  assert.equal(etagMatches(etag, etag), true);
  assert.equal(etagMatches(etag.slice(2), etag), true);
  assert.equal(etagMatches(`"other", ${etag}`, etag), true);
  assert.equal(etagMatches("*", etag), true);
  assert.equal(etagMatches('"mismatch"', etag), false);
});
