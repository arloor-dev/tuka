import assert from "node:assert/strict";
import { test } from "node:test";
import { buildToolExecutionIndex, type AgentEvent } from "./agent-view";
import { workCards } from "./work-panel";

test("work history keeps plan revisions and only the last successful list per task", () => {
  const events: AgentEvent[] = [];
  function add(
    name: string,
    work_id: string,
    revision: number,
    failed = false,
  ) {
    const callId = String(events.length);
    events.push({
      id: callId,
      invocationId: "inv",
      author: "assistant",
      partial: false,
      parts: [
        {
          type: "tool_call",
          name,
          callId,
          args:
            name === "write_artifact"
              ? {
                  type: "implementation_plan",
                  title: "测试",
                  content: "# 正文",
                }
              : { todos: [{ id: "1", content: "验证", status: "completed" }] },
        },
        {
          type: "tool_result",
          name,
          callId,
          result: failed
            ? { error: "failed" }
            : {
                work_id,
                revision,
                approval: name === "write_artifact" ? "/approve ticket" : "",
              },
        },
      ],
    });
  }
  add("update_todos", "a", 1);
  add("write_artifact", "b", 1);
  add("write_artifact", "b", 2);
  add("update_todos", "b", 1);
  add("update_todos", "b", 2);
  add("update_todos", "b", 3, true);
  const cards = workCards(buildToolExecutionIndex(events), events);
  assert.deepEqual(
    cards.map((c) => c.key),
    [
      "b:todos:2",
      "b:implementation_plan:2",
      "b:implementation_plan:1",
      "a:todos:1",
    ],
  );
  assert.equal(cards[1].approval, "/approve ticket");
  assert.equal(cards[2].latest, false);
  events.push({
    id: "7",
    author: "user",
    partial: false,
    parts: [{ type: "text", text: "/keep" }],
  });
  assert.equal(
    workCards(buildToolExecutionIndex(events), events)[1].approval,
    "",
  );
});
