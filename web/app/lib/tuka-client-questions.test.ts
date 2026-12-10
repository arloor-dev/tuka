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
