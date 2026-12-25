import assert from "node:assert/strict";
import { it } from "node:test";
import { mergeTask, taskScreenshots, type AsyncTask } from "./async-tasks";

it("late output counters cannot revert task status, and offsets are scoped to the session", () => {
  const task: AsyncTask = {
    taskId: "1",
    sessionId: "x",
    tool: "shell",
    status: "cancelled",
    revision: 5,
    startedAt: 1,
    finishedAt: 5,
    stdoutBytes: 12,
    stderrBytes: 3,
  };
  const late = {
    ...task,
    status: "running",
    revision: 4,
    finishedAt: undefined,
    stdoutBytes: 15,
    stderrBytes: 0,
  };
  assert.deepEqual(mergeTask(task, late), { ...task, stdoutBytes: 15 });
  assert.deepEqual(mergeTask(late, task), { ...task, stdoutBytes: 15 });
  assert.deepEqual(mergeTask(task, { ...late, sessionId: "y" }), {
    ...late,
    sessionId: "y",
  });
});

it("accepts only screenshot references bound to this task", () => {
  const ref = "/__tuka_async__/chat/id/4b2c2d5a-64a7-449d-8948-90988d553ff1.png";
  assert.deepEqual(taskScreenshots([ref, ref.replace("chat", "other"), ref.replace("id", "other"), ref+"/..", "https://example.com/", null], "chat", "id"), [ref]);
});
