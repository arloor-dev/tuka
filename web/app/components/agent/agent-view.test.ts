import assert from "node:assert/strict";
import { describe, it } from "node:test";

import {
  assertHostedToolStatusFixtures,
  completeResponseEvent,
  extractRunEventsDetail,
  extractSessionDetail,
  lightboxNeighborIndices,
  mergeIncomingEvent,
  type AgentEvent,
  type AgentPart,
} from "~/components/agent/agent-view";

describe("completeResponseEvent", () => {
  it("keeps canonical failures and only completes missing search calls", () => {
    const failed: AgentPart = {
      type: "hosted_tool_status", name: "web_search", callId: "ws-1", status: "failed",
    };
    const cancelled: AgentPart = { ...failed, callId: "ws-2", status: "cancelled" };
    const missing: AgentPart = { ...failed, callId: "ws-3", status: "in_progress" };
    const preview: AgentEvent = {
      id: "preview",
      author: "assistant",
      partial: true,
      parts: [{ ...failed, status: "searching" }, { ...cancelled, status: "searching" }, missing],
    };
    const completed = completeResponseEvent(preview, {
      id: "canonical",
      author: "assistant",
      partial: false,
      parts: [failed, cancelled],
    });

    assert.equal(completed.parts.length, 3);
    assert.equal(completed.parts[0], failed);
    assert.equal(completed.parts[1], cancelled);
    assert.deepEqual(completed.parts[2], { ...missing, status: "completed" });
  });

  it("matches legacy statuses without call IDs by name", () => {
    const canonical: AgentPart = { type: "hosted_tool_status", name: "web_search", status: "failed" };
    const completed = completeResponseEvent(
      { id: "preview", author: "assistant", partial: true, parts: [{ ...canonical, status: "searching" }] },
      { id: "canonical", author: "assistant", partial: false, parts: [canonical] }
    );

    assert.deepEqual(completed.parts, [canonical]);
  });
});

it("keeps hosted tool calls distinct across streaming updates", assertHostedToolStatusFixtures);

describe("mergeIncomingEvent compaction recovery", () => {
  it("reconciles a replayed lifecycle with the completed event already in history", () => {
    const persistedId = "stored-compaction";
    const attemptId = "compaction:run-1:1";
    const span = { startTimestamp: "2026-12-08T14:00:00Z", endTimestamp: "2026-12-08T15:20:00Z" };
    const budget = { budgetBefore: 217100, budgetAfter: 43000, eventCount: 36 };
    const history = extractSessionDetail({
      running: true,
      events: [
        { id: "before", author: "assistant", parts: [{ type: "text", text: "Before compaction" }] },
        {
          id: persistedId,
          invocationId: "stored-invocation",
          author: "system",
          timestamp: "2026-12-08T15:21:55.694212Z",
          parts: [{ type: "compaction", callId: persistedId, status: "completed", text: "Stored summary", result: span }],
        },
        { id: "after", author: "assistant", parts: [{ type: "text", text: "After compaction" }] },
      ],
    });
    const { events: [started, completed] } = extractRunEventsDetail({
      running: true,
      nextCursor: 2,
      events: [
        {
          id: attemptId,
          responseId: attemptId,
          invocationId: "run-1",
          author: "system",
          partial: true,
          timestamp: "2026-12-08T15:21:03.8474444Z",
          parts: [{ type: "compaction", callId: attemptId, status: "compacting", result: { budgetBefore: 217100 } }],
        },
        {
          id: persistedId,
          responseId: attemptId,
          invocationId: "run-1",
          author: "system",
          timestamp: "2026-12-08T15:21:55.7304969Z",
          parts: [{ type: "compaction", callId: attemptId, status: "completed", result: budget }],
        },
      ],
    });

    const replay = [started, completed].reduce(mergeIncomingEvent, history.events);

    assert.deepEqual(replay.map((event) => event.id), ["before", persistedId, "after"]);
    assert.equal(replay[1].timestamp, history.events[1].timestamp);
    assert.equal(replay[1].partial, false);
    assert.equal(replay[1].parts[0].status, "completed");
    assert.equal(replay[1].parts[0].text, "Stored summary");
    assert.deepEqual(replay[1].parts[0].result, { ...span, ...budget });
    assert.equal(mergeIncomingEvent(replay, started), replay, "late start must not revive a completed attempt");

    const nextAttemptId = "compaction:run-1:2";
    const withNextAttempt = mergeIncomingEvent(replay, {
      ...started,
      id: nextAttemptId,
      responseId: nextAttemptId,
      occurrenceIds: [nextAttemptId],
      parts: [{ ...started.parts[0], callId: nextAttemptId }],
    });
    assert.deepEqual(withNextAttempt.map((event) => event.id), ["before", persistedId, "after", nextAttemptId]);
    assert.equal(withNextAttempt[3].parts[0].status, "compacting");
  });
});

describe("lightboxNeighborIndices", () => {
  it("returns [next, prev] for middle items and handles boundaries", () => {
    assert.deepEqual(lightboxNeighborIndices(0, 0), []);
    assert.deepEqual(lightboxNeighborIndices(0, 1), []);
    assert.deepEqual(lightboxNeighborIndices(0, 3), [1]);
    assert.deepEqual(lightboxNeighborIndices(1, 3), [2, 0]);
    assert.deepEqual(lightboxNeighborIndices(2, 3), [1]);
    assert.deepEqual(lightboxNeighborIndices(-1, 3), []);
    assert.deepEqual(lightboxNeighborIndices(3, 3), []);
  });
});
