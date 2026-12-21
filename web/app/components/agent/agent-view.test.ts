import assert from "node:assert/strict";
import { describe, it } from "node:test";

import {
  assertHostedToolStatusFixtures,
  completeResponseEvent,
  DEFAULT_PROJECT_LABEL,
  extractProjects,
  extractRunEventsDetail,
  extractSessionDetail,
  extractSessionPage,
  hasCompactableHistory,
  lightboxNeighborIndices,
  mergeIncomingEvent,
  mergeSessionRunStates,
  normalizeSession,
  projectDisplayName,
  projectRootHint,
  type AgentEvent,
  type AgentPart,
} from "~/components/agent/agent-view";

describe("session list run state", () => {
  it("shows unopened runs across pages and reconciles completion on reconnect", () => {
    const first = extractSessionPage({
      sessions: [{ id: "a", running: true }, { id: "b", running: false }],
      hasMore: true,
    });
    const initial = mergeSessionRunStates(new Set(), first.sessions);
    assert.deepEqual(initial, new Set(["a"]));
    const more = extractSessionPage({ sessions: [{ id: "c", running: true }] });
    const paged = mergeSessionRunStates(initial, more.sessions);
    assert.deepEqual(paged, new Set(["a", "c"]));
    const refreshed = extractSessionPage({
      sessions: [{ id: "a", running: false }, { id: "b", running: true }],
    });
    assert.deepEqual(mergeSessionRunStates(paged, refreshed.sessions), new Set(["b", "c"]));
    assert.deepEqual(paged, new Set(["a", "c"]));
  });

  it("preserves live events when the daemon omits running", () => {
    const started = mergeSessionRunStates(new Set(), [{ id: "remote", running: true }]);
    const legacy = extractSessionPage({ sessions: [{ id: "remote" }] });
    assert.equal(mergeSessionRunStates(started, legacy.sessions), started);
    const finished = mergeSessionRunStates(started, [{ id: "remote", running: false }]);
    assert.equal(finished.has("remote"), false);
    assert.equal(started.has("remote"), true);
  });
});

it("uses only the instance-provided share URL, never a token-only website link", () => {
  const url = "https://instance.example/public/demo";
  assert.equal(extractSessionDetail({ share: { url } }).shareUrl, url);
  assert.equal(extractSessionDetail({ share: { token: "demo" } }).shareUrl, null);
});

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

describe("project helpers", () => {
  it("extracts projects and formats names", () => {
    const projects = extractProjects({
      projects: [
        { id: "p1", name: "tuka", roots: ["/Users/arloor/tuka", "/tmp/extra"] },
        { id: "", name: "skip" },
        { name: "missing-id" },
      ],
    });
    assert.equal(projects.length, 1);
    assert.equal(projects[0].id, "p1");
    assert.equal(projectRootHint(projects[0]), "tuka · 2 个文件夹");
    assert.equal(projectDisplayName(projects, ""), DEFAULT_PROJECT_LABEL);
    assert.equal(projectDisplayName(projects, "p1"), "tuka");
    assert.equal(projectDisplayName(projects, "missing"), "未知项目");
    assert.equal(projectDisplayName([], "missing", "缓存项目"), "缓存项目");
    assert.equal(projectDisplayName(projects, "p1", "旧缓存"), "tuka");
  });

  it("preserves projectId on session summaries", () => {
    const session = normalizeSession({
      id: "s1",
      title: "实现项目选择",
      projectId: "p1",
      source: "desktop",
    });
    assert.equal(session?.projectId, "p1");
    assert.equal(normalizeSession({ id: "s2", title: "默认" })?.projectId, undefined);
    const detail = extractSessionDetail({
      session: { id: "s3", title: "存量", projectId: "p1" },
      events: [],
      running: false,
    });
    assert.equal(detail.session?.projectId, "p1");
  });
});

describe("manual compaction helpers", () => {
  it("distinguishes explicit server hints from legacy session details", () => {
    assert.equal(extractSessionDetail({ canCompact: false }).canCompact, false);
    assert.equal(extractSessionDetail({ data: { canCompact: true } }).canCompact, true);
    assert.equal(extractSessionDetail({ events: [] }).canCompact, undefined);
  });

  it("tracks whether turns exist after the latest completed compaction", () => {
    assert.equal(hasCompactableHistory([]), false);
    const userTurn: AgentEvent = {
      id: "u1",
      author: "user",
      partial: false,
      parts: [{ type: "text", text: "你好" }],
    };
    const completedCompaction: AgentEvent = {
      id: "c1",
      author: "system",
      partial: false,
      parts: [{ type: "compaction", status: "completed", text: "summary", result: { trigger: "manual" } }],
    };
    const failedCompaction: AgentEvent = {
      id: "c2",
      author: "system",
      partial: false,
      parts: [{ type: "compaction", status: "failed", result: { trigger: "manual" } }],
    };
    assert.equal(hasCompactableHistory([userTurn]), true);
    assert.equal(hasCompactableHistory([userTurn, completedCompaction]), false);
    assert.equal(hasCompactableHistory([userTurn, completedCompaction, { ...userTurn, id: "u2" }]), true);
    assert.equal(hasCompactableHistory([userTurn, failedCompaction]), true);
  });

  it("extracts terminal run error from run_events", () => {
    const detail = extractRunEventsDetail({
      running: false,
      nextCursor: 1,
      events: [],
      error: { code: "nothing_to_compact", message: "当前会话暂无可压缩的新对话内容" },
    });
    assert.equal(detail.error, "当前会话暂无可压缩的新对话内容");
  });
});
