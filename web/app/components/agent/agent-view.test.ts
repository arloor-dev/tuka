import assert from "node:assert/strict";
import { describe, it } from "node:test";

import {
  assertHostedToolStatusFixtures,
  completeResponseEvent,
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
