import assert from "node:assert/strict";
import { describe, it } from "node:test";

import {
  activityToolLabel,
  buildAgentTimeline,
  toolCallPreview,
  parseUsage,
  resolveActivitySegmentRunningState,
  summarizeActivity,
  toolExecutionHasError,
  toolExecutionHasWarnings,
  toolExecutionIsInterrupted,
  toolExecutionOutcomeUnknown,
} from "~/components/agent/agent-timeline";
import {
  buildToolExecutionIndex,
  extractRunEventsDetail,
  extractSessionDetail,
  formatUsageTokens,
  type AgentEvent,
} from "~/components/agent/agent-view";
import {
  applySubagentTaskUpdateToEvents,
  backgroundTaskId,
  buildSubagentExecutionView,
  activeBackgroundSubagentIds,
  recordSubagentTaskUpdate,
} from "~/components/agent/subagent-utils";
import { workCards } from "~/components/agent/work-panel";

it("keeps background subagent receipts in running subagent view and updates them in place", () => {
  for (const result of [
    { task_id: "abc1234", background: true, completed: false, status: "running", step: 5, action: "wait" },
    { task_id: "abc1234", notification: "automatic" },
  ]) {
    const view = buildSubagentExecutionView({
      call: { name: "browser_agent" }, result: { result }, callLocation: null, resultLocation: null,
    }, undefined, false, { abc1234: "后台运行" });
    assert.equal(view.status, "running");
    assert.equal(view.statusLabel, "运行中");
    assert.equal(view.summary, null);
    assert.equal(view.activeBackgroundTaskId, "abc1234");
  }
  assert.equal(backgroundTaskId({ task_id: "t", background: true, completed: true }), "");
  assert.equal(backgroundTaskId({ task_id: "t", background: true }), "");

  const events: AgentEvent[] = [
    {
      id: "e1",
      invocationId: "inv1",
      author: "assistant",
      partial: false,
      parts: [{ type: "tool_call", name: "browser_agent", callId: "c1", args: { task: "speedtest" } }],
    },
    {
      id: "e2",
      invocationId: "inv1",
      author: "assistant",
      partial: false,
      parts: [
        {
          type: "tool_result",
          name: "browser_agent",
          callId: "c1",
          result: { task_id: "abc1234", background: true, completed: false, status: "running", step: 5 },
        },
      ],
    },
  ];
  assert.deepEqual(activeBackgroundSubagentIds(events), ["abc1234"]);

  const queued = recordSubagentTaskUpdate(undefined, {
    invocationId: "inv1", callId: "c1", taskId: "abc1234", revision: 1, status: "queued", completed: false,
  });
  const snapshot = {
    background: true, task_id: "abc1234", completed: false, revision: 3, status: "running",
    steps: 5, step_records: [{step: 5, action: "click"}],
  };
  const repaired = applySubagentTaskUpdateToEvents(events, {
    invocationId: "inv1", callId: "c1", taskId: "abc1234", revision: 3, status: "running", completed: false, result: snapshot,
  });
  const latest = buildSubagentExecutionView(buildToolExecutionIndex(repaired, undefined, queued).byCallLocation.get("0:0")!,
    new Map([[2, {step: 2, action: "open"}]]), false);
  assert.equal(latest.statusLabel, "运行中");
  assert.equal(latest.latestStepLabel, "第 05 步 · click");
  assert.equal(applySubagentTaskUpdateToEvents(repaired, {
    callId: "c1", taskId: "abc1234", revision: 3, status: "running", completed: false,
    result: { ...snapshot, steps: 2 },
  }), repaired);
  const expired = applySubagentTaskUpdateToEvents(repaired, {
    callId: "", taskId: "abc1234", status: "expired", completed: true,
    result: { ...snapshot, status: "expired", completed: true },
  });
  assert.equal(buildSubagentExecutionView(buildToolExecutionIndex(expired).byCallLocation.get("0:0")!, undefined, false).statusLabel, "记录已过期");

  const cancelling = applySubagentTaskUpdateToEvents(events, {
    invocationId: "inv1",
    callId: "c1",
    taskId: "abc1234",
    status: "cancelling",
    completed: false,
  });
  const cancellingView = buildSubagentExecutionView(
    { call: cancelling[0].parts[0], result: cancelling[1].parts[0], callLocation: null, resultLocation: null },
    undefined,
    false,
  );
  assert.equal(cancellingView.status, "running");
  assert.equal(cancellingView.statusLabel, "正在停止");
  assert.equal(cancellingView.summary, null);

  const finished = applySubagentTaskUpdateToEvents(cancelling, {
    invocationId: "inv1",
    callId: "c1",
    taskId: "abc1234",
    status: "succeeded",
    completed: true,
    result: {
      task_id: "abc1234",
      background: true,
      completed: true,
      status: "succeeded",
      summary: "测速完成：500 Mbps",
      steps: 12,
    },
  });
  assert.deepEqual(activeBackgroundSubagentIds(finished), []);
  const finishedView = buildSubagentExecutionView(
    { call: finished[0].parts[0], result: finished[1].parts[0], callLocation: null, resultLocation: null },
    undefined,
    false,
  );
  assert.equal(finishedView.status, "completed");
  assert.equal(finishedView.statusLabel, "已完成");
  assert.equal(finishedView.summary, "测速完成：500 Mbps");
  assert.equal(finishedView.stepsCount, 12);
  assert.equal(finishedView.activeBackgroundTaskId, null);

  // Out-of-order: terminal update arrives BEFORE the tool_result receipt.
  let cache = recordSubagentTaskUpdate(undefined, {
    invocationId: "inv1",
    callId: "c1",
    taskId: "abc1234",
    status: "succeeded",
    completed: true,
    result: {
      task_id: "abc1234",
      background: true,
      completed: true,
      status: "succeeded",
      summary: "乱序到达的最终摘要",
      steps: 9,
    },
  });
  // Late non-terminal update must not overwrite terminal state.
  cache = recordSubagentTaskUpdate(cache, {
    invocationId: "inv1",
    callId: "c1",
    taskId: "abc1234",
    status: "running",
    completed: false,
  });
  // Before tool_result arrives:
  const earlyIndex = buildToolExecutionIndex([events[0]], undefined, cache);
  const earlyView = buildSubagentExecutionView(earlyIndex.byCallLocation.get("0:0")!, undefined, true);
  assert.equal(earlyView.status, "completed");
  assert.equal(earlyView.summary, "乱序到达的最终摘要");
  // After stale receipt arrives: terminal result still wins.
  const lateReceiptIndex = buildToolExecutionIndex(events, undefined, cache);
  const lateReceiptView = buildSubagentExecutionView(lateReceiptIndex.byCallLocation.get("0:0")!, undefined, false);
  assert.equal(lateReceiptView.status, "completed");
  assert.equal(lateReceiptView.summary, "乱序到达的最终摘要");
  assert.deepEqual(activeBackgroundSubagentIds(events, cache), []);

  // Cancelled tasks with explicit stop_reason (run_stopped / permission_revoked) must show 已停止.
  for (const stopReason of ["run_stopped", "permission_revoked", "daemon_restarted"]) {
    const view = buildSubagentExecutionView(
      {
        call: { name: "browser_agent" },
        result: {
          result: {
            task_id: "t-stop",
            background: true,
            completed: true,
            status: "cancelled",
            stop_reason: stopReason,
          },
        },
        callLocation: null,
        resultLocation: null,
      },
      undefined,
      false,
    );
    assert.equal(view.status, "interrupted", `expected interrupted for ${stopReason}`);
    assert.equal(view.statusLabel, "已停止");
  }
});

it("labels artifact reads and previews the requested document type", () => {
  assert.equal(activityToolLabel("read_artifact"), "读取工作产物");
  for (const [args, label] of [[{}, "实施方案"], [{ type: "walkthrough" }, "完工说明"]] as const) {
    assert.equal(toolCallPreview({
      call: { type: "tool_call", name: "read_artifact", args },
      result: null,
      callLocation: null,
      resultLocation: null,
    }), label);
  }
});

describe("cache hit rate", () => {
  const hostedCall: AgentEvent = {
    id: "search",
    author: "assistant",
    partial: false,
    parts: [{ type: "hosted_tool_status", name: "web_search", status: "completed" }],
    usage: { inputTokens: 50_000, cachedTokens: 8_000, estimatedInputTokens: 5_000 },
  };
  const plainCall: AgentEvent = {
    id: "answer",
    author: "assistant",
    partial: false,
    parts: [{ type: "text", text: "Done" }],
    usage: { inputTokens: 15_000, cachedTokens: 4_000, estimatedInputTokens: 10_000 },
  };

  it("uses only the last LLM call's usage and cache hit rate for the reply", () => {
    const plainLastEvents = [hostedCall, plainCall];
    const [plainBlock] = buildAgentTimeline(
      plainLastEvents,
      buildToolExecutionIndex(plainLastEvents),
      false
    );
    assert.equal(plainBlock?.kind, "assistant");
    assert.equal(plainBlock.aggregatedUsage?.inputTokens, 15_000);
    assert.equal(plainBlock.aggregatedUsage?.cachedTokens, 4_000);
    assert.equal(plainBlock.aggregatedUsage?.estimatedInputTokens, 10_000);
    assert.equal(
      formatUsageTokens(plainBlock.aggregatedUsage),
      "15k tok · ↑ 15k · ↓ 0 · 缓存 4k (27%)"
    );

    const hostedLastEvents = [plainCall, hostedCall];
    const [hostedBlock] = buildAgentTimeline(
      hostedLastEvents,
      buildToolExecutionIndex(hostedLastEvents),
      false
    );
    assert.equal(hostedBlock?.kind, "assistant");
    assert.equal(hostedBlock.aggregatedUsage?.inputTokens, 50_000);
    assert.equal(hostedBlock.aggregatedUsage?.cachedTokens, 8_000);
    assert.equal(hostedBlock.aggregatedUsage?.estimatedInputTokens, 5_000);
    assert.equal(
      formatUsageTokens(hostedBlock.aggregatedUsage),
      "50k tok · ↑ 50k · ↓ 0 · 缓存 8k (100% 预估)"
    );
  });

  it("labels estimates only when a hosted call has a positive estimate", () => {
    assert.match(formatUsageTokens(parseUsage(hostedCall)) ?? "", /缓存 8k \(100% 预估\)$/);
    assert.match(formatUsageTokens(parseUsage(plainCall)) ?? "", /缓存 4k \(27%\)$/);
    const olderCall = { ...hostedCall, usage: { inputTokens: 50_000, cachedTokens: 8_000 } };
    assert.match(formatUsageTokens(parseUsage(olderCall)) ?? "", /缓存 8k \(16%\)$/);
    const cacheMiss = { ...hostedCall, usage: { inputTokens: 50_000, estimatedInputTokens: 5_000 } };
    assert.match(formatUsageTokens(parseUsage(cacheMiss)) ?? "", /缓存 0 \(0% 预估\)$/);
  });

  it("parses and aggregates cache anomalies across multi-call assistant blocks", () => {
    const pollutedStep: AgentEvent = {
      id: "call-1",
      author: "assistant",
      partial: false,
      parts: [{ type: "tool_call", callId: "c1", name: "Read", args: { path: "a.go" } }],
      usage: {
        inputTokens: 6_000,
        outputTokens: 80,
        cachedTokens: 0,
        totalTokens: 6_080,
        cacheAnomalies: [
          { code: "system_mutated", summary: "系统提示词发生变化（100B → 120B）" },
        ],
      },
    };
    const cleanFinal: AgentEvent = {
      id: "call-2",
      author: "assistant",
      partial: false,
      parts: [{ type: "text", text: "完成" }],
      usage: {
        inputTokens: 6_500,
        outputTokens: 100,
        cachedTokens: 5_800,
        totalTokens: 6_600,
      },
    };
    const events = [pollutedStep, cleanFinal];
    const [block] = buildAgentTimeline(events, buildToolExecutionIndex(events), false);
    assert.equal(block?.kind, "assistant");
    assert.deepEqual(block.aggregatedUsage?.cacheAnomalies, [
      { code: "system_mutated", summary: "系统提示词发生变化（100B → 120B）" },
    ]);
  });

  it("parses and aggregates compatibility notices across multi-call assistant blocks", () => {
    const downgradedStep: AgentEvent = {
      id: "compat-1",
      author: "assistant",
      partial: false,
      parts: [{ type: "tool_call", callId: "c1", name: "Read", args: { path: "a.go" } }],
      usage: {
        compatibilityNotices: [
          {
            code: "gateway_params_downgraded",
            summary: "上游网关拒绝部分可选参数，已自动降级并省略：缓存路由键 (prompt_cache_key)",
          },
        ],
      },
    };
    const finalStep: AgentEvent = {
      id: "compat-2",
      author: "assistant",
      partial: false,
      parts: [{ type: "text", text: "完成" }],
      usage: {
        inputTokens: 1_200,
        outputTokens: 60,
        cachedTokens: 0,
        totalTokens: 1_260,
      },
    };
    const events = [downgradedStep, finalStep];
    const [block] = buildAgentTimeline(events, buildToolExecutionIndex(events), false);
    assert.equal(block?.kind, "assistant");
    assert.deepEqual(block.aggregatedUsage?.compatibilityNotices, [
      {
        code: "gateway_params_downgraded",
        summary: "上游网关拒绝部分可选参数，已自动降级并省略：缓存路由键 (prompt_cache_key)",
      },
    ]);
  });
});

describe("agent-timeline activity running state", () => {
  for (const stopReason of ["cancelled", "user_steer", "human_takeover"]) {
    it(`counts ${stopReason} tool results as stopped`, () => {
      for (const reason of [stopReason, stopReason.toUpperCase()]) {
        const execution = {
          call: null,
          result: {
            type: "tool_result" as const,
            name: "browser_agent",
            result: { stop_reason: reason, error: "Stopped by the user" },
          },
          callLocation: null,
          resultLocation: null,
        };
        assert.equal(toolExecutionIsInterrupted(execution), true);
        assert.equal(toolExecutionHasError(execution), false);
        const summary = summarizeActivity([{ kind: "tool_call", key: reason, execution }], true);
        assert.equal(summary.stopped, 1);
        assert.equal(buildSubagentExecutionView(execution, undefined, true).status, "interrupted");
      }
    });
  }

  it("keeps pending tool_call running when the same tail event also emits prose", () => {
    const events: AgentEvent[] = [
      {
        id: "u1",
        author: "user",
        partial: false,
        parts: [{ type: "text", text: "Speedtest测速截图" }],
      },
      {
        id: "a1",
        invocationId: "inv1",
        author: "assistant",
        partial: false,
        parts: [
          { type: "thinking", text: "先核对截图上的数字" },
          {
            type: "tool_call",
            name: "inspect_image",
            callId: "img1",
            args: { path: "shot-14.png" },
          },
          {
            type: "text",
            text: "测速已经跑完。我先核对截图上的数字，再把结果页给你。",
          },
        ],
      },
    ];

    const blocks = buildAgentTimeline(
      events,
      buildToolExecutionIndex(events),
      true
    );
    assert.equal(blocks.length, 2);
    const assistant = blocks[1];
    assert.equal(assistant?.kind, "assistant");
    assert.equal(assistant.isTailBlock, true);
    assert.equal(assistant.segments.length, 2);

    const activity = assistant.segments[0];
    assert.equal(activity?.kind, "activity");
    assert.equal(activity.isTailSegment, false);

    const runningState = resolveActivitySegmentRunningState(
      activity,
      assistant.isTailBlock,
      true
    );
    assert.deepEqual(runningState, {
      canHavePendingWork: true,
      isTailActive: false,
    });

    const liveSummary = summarizeActivity(
      activity.steps,
      runningState.canHavePendingWork
    );
    assert.equal(liveSummary.stopped, 0);
    assert.equal(liveSummary.activeTitle, "正在查看图片 · shot-14.png");

    const stoppedState = resolveActivitySegmentRunningState(
      activity,
      assistant.isTailBlock,
      false
    );
    const stoppedSummary = summarizeActivity(
      activity.steps,
      stoppedState.canHavePendingWork
    );
    assert.equal(stoppedSummary.stopped, 1);
    assert.equal(stoppedSummary.activeTitle, null);
  });

  it("marks earlier completed activity segment as done rather than active while tail turn continues", () => {
    const events: AgentEvent[] = [
      {
        id: "u1",
        author: "user",
        partial: false,
        parts: [{ type: "text", text: "Speedtest测速截图" }],
      },
      {
        id: "a1",
        invocationId: "inv1",
        author: "assistant",
        partial: false,
        parts: [
          { type: "thinking", text: "先核对截图" },
          {
            type: "tool_call",
            name: "inspect_image",
            callId: "img1",
            args: { path: "shot-14.png" },
          },
          { type: "text", text: "测速已经跑完。" },
        ],
      },
      {
        id: "r1",
        invocationId: "inv1",
        author: "assistant",
        partial: false,
        parts: [
          {
            type: "tool_result",
            name: "inspect_image",
            callId: "img1",
            result: { ok: true },
          },
        ],
      },
    ];

    const blocks = buildAgentTimeline(
      events,
      buildToolExecutionIndex(events),
      true
    );
    const assistant = blocks[1];
    assert.equal(assistant?.kind, "assistant");
    const activity = assistant.segments[0];
    assert.equal(activity?.kind, "activity");

    const state = resolveActivitySegmentRunningState(
      activity,
      assistant.isTailBlock,
      true
    );
    const summary = summarizeActivity(activity.steps, state.canHavePendingWork);
    assert.equal(summary.stopped, 0);
    assert.equal(summary.activeTitle, null);
    assert.equal(state.isTailActive, false);
  });

  it("keeps unfinished tool from a previous assistant block stopped while a newer turn runs", () => {
    const events: AgentEvent[] = [
      {
        id: "u1",
        author: "user",
        partial: false,
        parts: [{ type: "text", text: "第一轮" }],
      },
      {
        id: "a1",
        invocationId: "inv1",
        author: "assistant",
        partial: false,
        parts: [
          {
            type: "tool_call",
            name: "inspect_image",
            callId: "old1",
            args: { path: "old.png" },
          },
        ],
      },
      {
        id: "u2",
        author: "user",
        partial: false,
        parts: [{ type: "text", text: "第二轮" }],
      },
      {
        id: "a2",
        invocationId: "inv2",
        author: "assistant",
        partial: false,
        parts: [
          {
            type: "tool_call",
            name: "shell",
            callId: "new1",
            args: { command: "echo hi" },
          },
        ],
      },
    ];

    const blocks = buildAgentTimeline(
      events,
      buildToolExecutionIndex(events),
      true
    );
    const oldAssistant = blocks[1];
    assert.equal(oldAssistant?.kind, "assistant");
    assert.equal(oldAssistant.isTailBlock, false);
    const oldActivity = oldAssistant.segments[0];
    assert.equal(oldActivity?.kind, "activity");

    const oldState = resolveActivitySegmentRunningState(
      oldActivity,
      oldAssistant.isTailBlock,
      true
    );
    assert.deepEqual(oldState, {
      canHavePendingWork: false,
      isTailActive: false,
    });
    assert.equal(
      summarizeActivity(oldActivity.steps, oldState.canHavePendingWork).stopped,
      1
    );

    const newAssistant = blocks[3];
    assert.equal(newAssistant?.kind, "assistant");
    assert.equal(newAssistant.isTailBlock, true);
    const newActivity = newAssistant.segments[0];
    assert.equal(newActivity?.kind, "activity");

    const newState = resolveActivitySegmentRunningState(
      newActivity,
      newAssistant.isTailBlock,
      true
    );
    assert.deepEqual(newState, {
      canHavePendingWork: true,
      isTailActive: true,
    });
    assert.equal(
      summarizeActivity(newActivity.steps, newState.canHavePendingWork).stopped,
      0
    );
  });

  it("renders start-of-turn compaction as standalone block and mid-turn compaction inline", () => {
    const events: AgentEvent[] = [
      {
        id: "u1",
        author: "user",
        partial: false,
        parts: [{ type: "text", text: "继续分析" }],
      },
      {
        id: "c1",
        invocationId: "inv1",
        author: "system",
        partial: false,
        parts: [
          {
            type: "compaction",
            callId: "c1",
            status: "completed",
            text: "handoff summary",
            result: { budgetBefore: 162000, budgetAfter: 24000 },
          },
        ],
      },
      {
        id: "a1",
        invocationId: "inv1",
        author: "assistant",
        partial: false,
        parts: [
          {
            type: "tool_call",
            name: "Read",
            callId: "t1",
            args: { path: "README.md" },
          },
        ],
      },
      {
        id: "r1",
        invocationId: "inv1",
        author: "assistant",
        partial: false,
        parts: [
          {
            type: "tool_result",
            name: "Read",
            callId: "t1",
            result: { content: "ok" },
          },
        ],
      },
      {
        id: "c2",
        invocationId: "inv1",
        author: "system",
        partial: true,
        parts: [
          {
            type: "compaction",
            callId: "c2",
            status: "compacting",
            result: { budgetBefore: 170000, eventCount: 16 },
          },
        ],
      },
    ];

    const blocks = buildAgentTimeline(
      events,
      buildToolExecutionIndex(events),
      true
    );
    assert.equal(blocks.length, 3);
    assert.equal(blocks[0]?.kind, "user");
    assert.equal(blocks[1]?.kind, "compaction");
    assert.equal(blocks[1].part.status, "completed");
    assert.equal(blocks[2]?.kind, "assistant");
    assert.equal(blocks[2].segments.length, 2);
    assert.equal(blocks[2].segments[0]?.kind, "activity");
    assert.equal(blocks[2].segments[1]?.kind, "compaction");
    assert.equal(blocks[2].segments[1].part.status, "compacting");
  });
});

describe("early tool results", () => {
  const calls: AgentEvent = {
    id: "calls", invocationId: "inv", author: "assistant", partial: false,
    parts: [
      { type: "tool_call", name: "ask_user", callId: "ask" },
      { type: "tool_call", name: "shell", callId: "shell", args: { command: "pwd" } },
    ],
  };
  const answer = { status: "answered", answers: [{ customText: "Use a temporary database" }] };
  const early = [{ invocationId: "inv", callId: "ask", name: "ask_user", result: answer }];

  it("shows the parallel shell command as active after ask_user completes early", () => {
    const index = buildToolExecutionIndex([calls], early);
    const [block] = buildAgentTimeline([calls], index, true);
    assert.equal(block?.kind, "assistant");
    const [activity] = block.segments;
    assert.equal(activity?.kind, "activity");
    assert.equal(summarizeActivity(activity.steps, true).activeTitle, "正在执行命令 · pwd");
    assert.deepEqual(index.byCallLocation.get("0:0")?.result?.result, answer);
  });

  it("prefers the canonical response and keeps invocation IDs isolated", () => {
    const canonical: AgentEvent = {
      ...calls, id: "canonical",
      parts: [{ type: "tool_result", callId: "ask", result: { status: "dismissed" } }],
    };
    const index = buildToolExecutionIndex([calls, canonical], early);
    assert.deepEqual(index.byCallLocation.get("0:0")?.result, canonical.parts[0]);
    assert.equal(buildToolExecutionIndex(
      [{ ...calls, invocationId: "other" }], early
    ).byCallLocation.get("0:0")?.result, null);
  });

  it("updates the todo card from an early update_todos result while a parallel shell runs", () => {
    const parallel: AgentEvent = {
      id: "parallel", invocationId: "inv", author: "assistant", partial: false,
      parts: [
        {
          type: "tool_call", name: "update_todos", callId: "todos",
          args: { todos: [
            { id: "a", content: "发布 Android APK", status: "completed" },
            { id: "b", content: "构建 macOS", status: "in_progress" },
          ] },
        },
        { type: "tool_call", name: "shell", callId: "shell", args: { command: "bundle" } },
      ],
    };
    const receipt = [{ invocationId: "inv", callId: "todos", name: "update_todos",
      result: { count: 2, completed: 1, active: true } }];
    assert.equal(workCards(buildToolExecutionIndex([parallel]), [parallel]).length, 0);
    const index = buildToolExecutionIndex([parallel], receipt);
    const [card] = workCards(index, [parallel]);
    assert.equal(card?.kind, "todos");
    assert.equal(card?.heading, "任务清单 1/2 · 构建 macOS");
    assert.equal(index.byCallLocation.get("0:1")?.result, null);
  });

  it("decodes early results from session and run-event payloads", () => {
    assert.deepEqual(extractSessionDetail({ running: true, earlyToolResults: early }).earlyToolResults, early);
    assert.deepEqual(extractRunEventsDetail({ data: { running: true, earlyToolResults: [
      { invocation_id: "inv", call_id: "ask", name: "ask_user", result: answer },
      { call_id: " " },
    ] } }).earlyToolResults, early);
    assert.deepEqual(extractRunEventsDetail({}).earlyToolResults, []);
  });
});

it("labels MCP calls with early results without previewing arguments", () => {
  const execution = {
    call: null,
    result: {
      type: "tool_result" as const,
      name: "mcp_call",
      result: {
        server: "github",
        name: "list_issues",
        error_code: "outcome_unknown",
      },
    },
    callLocation: null,
    resultLocation: null,
  };
  assert.equal(toolCallPreview(execution), "结果未知 · github · list_issues");
  assert.equal(toolExecutionOutcomeUnknown(execution), true);
  assert.ok(
    toolCallPreview(
      {
        ...execution,
        result: {
          type: "tool_result",
          name: "mcp_call",
          result: {
            server: "very-long-enterprise-mcp-server",
            name: "create_or_update_production_issue_comment",
            error_code: "outcome_unknown",
          },
        },
      },
      24
    ).startsWith("结果未知 · ")
  );
  assert.equal(
    toolExecutionHasWarnings({
      call: { type: "tool_call", name: "mcp_search", args: {} },
      result: {
        type: "tool_result",
        name: "mcp_search",
        result: { tools: [], warnings: ["docs 连接失败"] },
      },
      callLocation: null,
      resultLocation: null,
    }),
    true
  );
  assert.equal(
    activityToolLabel("mcp_search", {
      ...execution,
      result: null,
      call: { type: "tool_call", name: "mcp_search", args: {} },
    }),
    "查看 MCP 服务"
  );
});

it("keeps coding child history separate from cancellation and applies progress before the receipt", () => {
  assert.equal(activityToolLabel("coding_agent"), "编码任务");
  const events: AgentEvent[] = [{
    id: "E", invocationId: "I", author: "assistant", partial: false,
    parts: [{ type: "tool_call", name: "coding_agent", callId: "C", args: { task: "修复" } }],
  }];
  const progress = new Map([["S::I::C", {
    subagentSessionId: "child", action: "queued", usage: { totalTokens: 120 },
    compaction: { count: 1, status: "completed" },
  }]]);
  const index = buildToolExecutionIndex(events, undefined, undefined, progress, "S");
  const queued = buildSubagentExecutionView(index.byCallLocation.get("0:0")!, undefined, true);
  assert.equal(queued.title, "编码子代理");
  assert.equal(queued.subagentSessionId, "child");
  assert.equal(queued.statusLabel, "排队中");
  assert.deepEqual(queued.codingDetails, ["120 tokens", "已压缩 1 次"]);
  assert.equal(queued.activeBackgroundTaskId, null);
  events[0].parts.push({
    type: "tool_result", name: "coding_agent", callId: "C",
    result: { task_id: "task", subagent_session_id: "child", completed: false, background: true, revision: 1 },
  });
  const view = (history: AgentEvent[]) =>
    buildSubagentExecutionView(buildToolExecutionIndex(history).byCallLocation.get("0:0")!, undefined, false);
  assert.equal(view(events).activeBackgroundTaskId, "task");
  assert.equal(view(events).subagentSessionId, "child");
  const finished = applySubagentTaskUpdateToEvents(events, {
    taskId: "task", invocationId: "I", callId: "C", completed: true, status: "succeeded", revision: 3,
    result: { completed: true, changed_files: ["a", "b"], revision: 3 },
  });
  assert.equal(view(finished).subagentSessionId, "child");
  assert.equal(view(finished).activeBackgroundTaskId, null);
  assert.deepEqual(view(finished).codingDetails, ["修改 2 个文件"]);
});
