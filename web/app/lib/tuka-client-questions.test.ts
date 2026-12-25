import assert from "node:assert/strict";
import { describe, it } from "node:test";

import { normalizePendingQuestion } from "./tuka-client";

const pendingQuestion = {
  requestId: "call-ask-1",
  sessionId: "sess-1",
  invocationId: "inv-1",
  callId: "call-ask-1",
  createdAt: "2026-12-10T12:00:00.000Z",
  questions: [
    {
      id: "q1",
      header: "Scope",
      question: "Which storage backend should we use?",
      options: [
        { label: "SQLite (Recommended)", description: "Zero config" },
        { label: "Postgres", description: "External server" },
      ],
      multiSelect: false,
    },
  ],
};

describe("normalizePendingQuestion", () => {
  it("parses a pending question object from session detail / GET /questions", () => {
    const parsed = normalizePendingQuestion(pendingQuestion);
    assert.equal(parsed?.requestId, "call-ask-1");
    assert.equal(parsed?.sessionId, "sess-1");
    assert.equal(parsed?.questions.length, 1);
    assert.equal(parsed?.questions[0]?.id, "q1");
    assert.equal(
      parsed?.questions[0]?.question,
      "Which storage backend should we use?"
    );
  });

  it("unwraps the nested global SSE payload used by desktop and Android", () => {
    const parsed = normalizePendingQuestion({
      sessionId: "sess-1",
      requestId: "call-ask-1",
      question: pendingQuestion,
    });
    assert.equal(parsed?.requestId, "call-ask-1");
    assert.equal(parsed?.sessionId, "sess-1");
    assert.equal(parsed?.questions[0]?.id, "q1");
    assert.equal(parsed?.questions.length, 1);
  });

  it("unwraps a pendingQuestion wrapper field", () => {
    const parsed = normalizePendingQuestion({
      pendingQuestion,
    });
    assert.equal(parsed?.requestId, "call-ask-1");
    assert.equal(parsed?.questions[0]?.id, "q1");
  });

  it("returns null for the outer SSE envelope if the nested question is missing", () => {
    assert.equal(
      normalizePendingQuestion({
        sessionId: "sess-1",
        requestId: "call-ask-1",
      }),
      null
    );
  });
});

describe("durable question snapshots", () => {
  it("retains a paused card without a running session", async () => {
    const { extractSessionDetail } = await import("../components/agent/agent-view");
    const detail = extractSessionDetail({running: false, pendingQuestion});
    assert.equal(detail.running, false);
    assert.equal(detail.pendingQuestion?.requestId, pendingQuestion.requestId);
    const stopped = extractSessionDetail({running:false, lastRunError:{code:"question_needs_review",message:"Check the operation"}});
    assert.equal(stopped.lastRunError, "Check the operation");
  });
});

it("reads the native clients' resumed session", {skip: !process.env.TUKA_HITL_FIXTURE_PORT}, async () => {
  const { tukaFetch } = await import("./tuka-client");
  const { extractSessionDetail } = await import("../components/agent/agent-view");
  const port = Number(process.env.TUKA_HITL_FIXTURE_PORT);
  assert.ok(Number.isInteger(port) && port > 0 && port < 65536);
  const target = {id:"fixture",name:"fixture",baseUrl:`http://127.0.0.1:${port}`,token:"q".repeat(32),connectionMode:"direct" as const,createdAt:0};
  const sid = process.env.TUKA_HITL_FIXTURE_SESSION;
  assert.ok(sid);
  const response = await tukaFetch(target, `sessions/${encodeURIComponent(sid)}`);
  assert.equal(response.status, 200);
  const detail = extractSessionDetail(await response.json());
  assert.equal(detail.running,false);
  assert.equal(detail.pendingQuestion,null);
  assert.equal(detail.events.filter(e => e.parts.some(p => p.type === "text" && p.text?.includes("android-fixture-choice"))).length,1);
});

it("shows the waiting badge ahead of running, and removes it once resolved", async () => {
  const { createElement } = await import("react");
  const { renderToStaticMarkup } = await import("react-dom/server");
  const { SessionActivityLabel } = await import("../components/agent/agent-view");
  const badge = (waiting: boolean, running: boolean) =>
    renderToStaticMarkup(createElement(SessionActivityLabel, { waiting, running }));
  assert.equal(badge(true, false), "<small>待回复</small>");
  assert.equal(badge(true, true), badge(true, false));
  assert.equal(badge(false, true), "<small>正在生成…</small>");
  assert.equal(badge(false, false), "");
});
