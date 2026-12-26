import assert from "node:assert/strict";
import { test } from "node:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { AgentConversationTimeline, buildToolExecutionIndex, type AgentEvent } from "./agent-view";
import { ComposerMenu } from "./ComposerMenu";
import { parseAnsweredAskUser } from "./AskUserCard";
import { isSuccessfulTodosExecution, parseWorkCommand, WorkDocument, workCards } from "./work-panel";

test("work history keeps plan revisions and only the last successful list per reply/work", () => {
  const events: AgentEvent[] = [];
  function add(
    name: string,
    artifact_id: string,
    revision: number | undefined,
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
            : name === "write_artifact"
              ? {
                  artifact_id,
                  file_path: `/测试 files/v${revision}.md`,
                  revision,
                }
              : { count: 1, completed: 1, active: false },
        },
      ],
    });
  }
  add("write_artifact", "doc-b", 1);
  add("write_artifact", "doc-b", 2);
  add("update_todos", "", 1);
  add("update_todos", "", 2);
  add("update_todos", "", 3, true);
  const index = buildToolExecutionIndex(events);
  const cards = workCards(index, events);
  assert.deepEqual([...index.byCallLocation.values()].map(isSuccessfulTodosExecution), [
    false, false, true, true, false,
  ]);
  assert.equal(cards.length, 3);
  assert.equal(cards[0].kind, "todos");
  assert.equal(cards[1].key, "doc-b:implementation_plan:2");
  assert.equal(cards[2].key, "doc-b:implementation_plan:1");
  assert.equal(cards[1].status, "current");
  assert.equal(cards[2].status, "history");
  assert.deepEqual(cards.slice(1, 3).map(c => c.path), ["/测试 files/v2.md", "/测试 files/v1.md"]);

  const html = renderToStaticMarkup(createElement(AgentConversationTimeline, {
    events, toolExecutions: index, lastUserIndex: -1,
    onImageOpen: () => {},
  }));
  assert.match(html, /agent-work-document/);
  assert.equal(html.match(/class="agent-todo-card"/g)?.length, 1);
  assert.match(html, /agent-todo-card" data-state="finished"><button[^>]*aria-expanded="true"/);
  assert.match(html, /当前版本/);
  assert.match(html, /历史版本/);
  assert.doesNotMatch(html, /<h1|按此方案执行|服务端路径|与上一版对照/);
  assert.match(html, /✓ 1 项已完成/);
  assert.equal((html.match(/更新任务清单/g) ?? []).length, 1);
  assert.match(html, /class="agent-activity-title">更新任务清单 1 次<\/span>/);

  const successfulEvents = events.slice(0, -1);
  const successfulHtml = renderToStaticMarkup(createElement(AgentConversationTimeline, {
    events: successfulEvents, toolExecutions: buildToolExecutionIndex(successfulEvents), lastUserIndex: -1,
    onImageOpen: () => {},
  }));
  assert.doesNotMatch(successfulHtml, /agent-activity-summary|更新任务清单/);

  events.length = 0;
  const replay = () => workCards(buildToolExecutionIndex(events), events);
  for (const n of [0, 1, 2]) add("write_artifact", "A", n);
  assert.equal(replay()[0].revision, 2);
  events.pop();
  assert.equal(replay()[0].revision, 1);
  add("write_artifact", "A", 3);
  add("write_artifact", "B", 0);
  add("write_artifact", "incomplete", undefined);
  assert.deepEqual(replay().map(c => [c.artifactId, c.revision, c.status]), [
    ["B", 0, "current"], ["A", 3, "current"], ["A", 1, "history"], ["A", 0, "history"],
  ]);
  assert.match(renderToStaticMarkup(createElement(WorkDocument, { card: replay()[0], todoExpanded: false, onToggleTodo: () => {} })), /v0/);
});

test("new activity folds inherit the previous todo list within a reply and reset on user messages", () => {
  const events: AgentEvent[] = [
    {
      id: "update-1", invocationId: "inv", author: "assistant", partial: false,
      parts: [
        { type: "tool_call", name: "update_todos", callId: "t1", args: { todos: [{ id: "1", content: "检查", status: "in_progress" }] } },
        { type: "tool_result", name: "update_todos", callId: "t1", result: { work_id: "w", revision: 1 } },
      ],
    },
    { id: "text-1", invocationId: "inv", author: "assistant", partial: false, parts: [{ type: "text", text: "第一阶段完成" }] },
    {
      id: "read-1", invocationId: "inv", author: "assistant", partial: false,
      parts: [
        { type: "tool_call", name: "Read", callId: "r1", args: { path: "a.ts" } },
        { type: "tool_result", name: "Read", callId: "r1", result: { ok: true } },
      ],
    },
    { id: "user-2", author: "user", partial: false, parts: [{ type: "text", text: "新任务" }] },
    {
      id: "read-2", invocationId: "inv2", author: "assistant", partial: false,
      parts: [
        { type: "tool_call", name: "Read", callId: "r2", args: { path: "b.ts" } },
        { type: "tool_result", name: "Read", callId: "r2", result: { ok: true } },
      ],
    },
  ];
  const render = (history: AgentEvent[]) => renderToStaticMarkup(createElement(AgentConversationTimeline, {
    events: history, toolExecutions: buildToolExecutionIndex(history), lastUserIndex: history.length > 3 ? 3 : -1,
    onImageOpen: () => {},
  }));
  const html = render(events.slice(0, 3));
  assert.equal(html.match(/class="agent-todo-card"/g)?.length, 1);
  assert.equal(html.match(/aria-expanded="true"/g)?.length, 1);
  assert.equal(html.match(/任务清单 0\/1 · 检查/g)?.length, 1);
  assert.equal(html.match(/class="agent-activity-wrap"/g)?.length, 2);
  assert.doesNotMatch(render(events), /agent-todo-card/);
});

test("todo revisions share a stable group and show status-specific headings and SVG disclosure", () => {
  const completed = { id: "1", status: "completed", content: "准备" };
  const active = { id: "2", status: "in_progress", content: "验证" };
  const blocked = { id: "3", status: "blocked", content: "构建", reason: "缺少输入" };
  const pending = { id: "4", status: "pending", content: "发布" };
  const cases = [
    { todos: [completed, active, blocked], state: "blocked", heading: "任务清单 1/3 · 阻塞 · 构建：缺少输入" },
    { todos: [completed, { ...blocked, reason: "" }], state: "blocked", heading: "任务清单 1/2 · 阻塞 · 构建" },
    { todos: [completed, pending, active], state: "active", heading: "任务清单 1/3 · 验证" },
    { todos: [completed, pending], state: "active", heading: "任务清单 1/2 · 发布" },
    { todos: [{ ...active, content: " " }, pending], state: "active", heading: "任务清单 0/2" },
    { todos: [completed], state: "finished", heading: "✓ 1 项已完成" },
    { todos: [completed, { ...blocked, status: "cancelled" }], state: "finished", heading: "已结束 · 1 完成 · 1 取消" },
  ];
  const events: AgentEvent[] = [];
  function add(todos: { status: string }[], receipt?: object) {
    const callId = String(events.length + 1);
    const done = todos.filter(t => t.status === "completed").length;
    const isActive = todos.some(t => t.status !== "completed" && t.status !== "cancelled");
    events.push({
      id: callId, invocationId: "inv", author: "assistant", partial: false,
      parts: [
        { type: "tool_call", name: "update_todos", callId, args: { todos } },
        { type: "tool_result", name: "update_todos", callId, result: receipt ?? { count: todos.length, completed: done, active: isActive } },
      ],
    });
  }
  let group: string | undefined;
  const versions = new Set<string>();
  for (const [index, { todos, state, heading }] of cases.entries()) {
    add(todos);
    const [card] = workCards(buildToolExecutionIndex(events), events);
    group ??= card.group;
    assert.equal(card.group, group);
    assert.ok(!versions.has(card.key));
    versions.add(card.key);
    assert.equal(card.heading, heading);
    assert.equal(card.todoState, state);
    if (index === 0) {
      const render = (todoExpanded: boolean) => renderToStaticMarkup(createElement(WorkDocument, {
        card, todoExpanded, onToggleTodo() {},
      }));
      const closed = render(false);
      const opened = render(true);
      const svg = /<svg\b[^>]*aria-hidden="true"[\s\S]*?<\/svg>/;
      assert.match(closed, svg);
      assert.match(opened, svg);
      assert.notEqual(closed.match(svg)?.[0], opened.match(svg)?.[0]);
      assert.doesNotMatch(closed, /<ul>/);
      assert.match(opened, /<span>构建<\/span><span class="agent-todo-reason">缺少输入<\/span>/);
      assert.match(opened, /data-state="blocked"/);
    }
  }
  add([]);
  const index = buildToolExecutionIndex(events);
  assert.equal(isSuccessfulTodosExecution([...index.byCallLocation.values()].at(-1)!), false);
  add([active], { work_id: "legacy", revision: 1 });
  add([completed], { work_id: "legacy", revision: 2 });
  const legacy = workCards(buildToolExecutionIndex(events), events).filter(card => card.group === "legacy:todos");
  assert.equal(legacy.length, 1);
  assert.equal(legacy[0].key, "legacy:todos:2");
  assert.equal(legacy[0].heading, "✓ 1 项已完成");
});

test("work command only parses /plan prefix", () => {
  assert.equal(parseWorkCommand("/plan 新需求")?.body, "新需求");
  assert.equal(parseWorkCommand("/plan")?.body, "进入 Plan 模式");
  assert.equal(parseWorkCommand("/approve 12345678-1234-1234-1234-123456789012"), null);
  assert.equal(parseWorkCommand("/keep"), null);
});

test("composer keeps one closed trigger, separate multi-select pickers and no plan badge", () => {
  const html = renderToStaticMarkup(createElement(ComposerMenu, {
    images: true, files: true, plan: true, reading: false,
    attachmentDisabled: true, planDisabled: false,
    onOpen() {}, onSelect() {}, onTogglePlan() {},
  }));
  assert.equal(html.match(/<button /g)?.length, 1);
  assert.match(html, /type="button"/);
  assert.match(html, /aria-expanded="false"/);
  assert.doesNotMatch(html, /<button[^>]*disabled|>Auto<|>Plan<|>计划模式</);
  const inputs = html.match(/<input[^>]+>/g) ?? [];
  assert.equal(inputs.length, 2);
  assert.ok(inputs.every(input => input.includes("multiple") && input.includes("hidden")));
  assert.match(inputs[0], /image\/png/);
  assert.doesNotMatch(inputs[0], /\.pdf/);
  assert.match(inputs[1], /\.pdf/);
  assert.doesNotMatch(inputs[1], /image\//);
});

test("answered ask_user renders prominent Q&A card outside collapsed activity", () => {
  const events: AgentEvent[] = [
    {
      id: "a1",
      invocationId: "inv",
      author: "assistant",
      partial: false,
      parts: [
        {
          type: "tool_call",
          name: "ask_user",
          callId: "ask-1",
          args: {
            questions: [
              { id: "q1", question: "范围是否去掉轮间注入？" },
              { id: "q2", question: "读取方式选哪种？" },
              { id: "q3", question: "开关加在哪些工具上？" },
            ],
          },
        },
        {
          type: "tool_result",
          name: "ask_user",
          callId: "ask-1",
          result: {
            status: "answered",
            answers: [
              { question_id: "q1", custom_text: "先介绍下这个机制" },
              { questionId: "q2", selected: ["(Recommended) 去掉 task_output"] },
              { question_id: "q3", selected: ["shell", "browser_agent"] },
            ],
          },
        },
      ],
    },
  ];
  const index = buildToolExecutionIndex(events);
  const parsed = parseAnsweredAskUser([...index.byCallLocation.values()][0]!);
  assert.equal(parsed?.items.length, 3);
  assert.equal(parsed?.items[0]?.customText, "先介绍下这个机制");
  assert.deepEqual(parsed?.items[1]?.selected, ["(Recommended) 去掉 task_output"]);

  const html = renderToStaticMarkup(createElement(AgentConversationTimeline, {
    events,
    toolExecutions: index,
    lastUserIndex: -1,
    onImageOpen: () => {},
  }));
  assert.match(html, /agent-ask-user-answered/);
  assert.match(html, /3 个问题/);
  assert.match(html, /范围是否去掉轮间注入？/);
  assert.match(html, /先介绍下这个机制<span class="agent-ask-user-answered-manual">（手填）<\/span>/);
  assert.match(html, /\(Recommended\) 去掉 task_output/);
  assert.match(html, /shell · browser_agent/);
  assert.doesNotMatch(html, /agent-activity-summary/);

  const mixedEvents: AgentEvent[] = [
    {
      id: "read-1",
      invocationId: "inv",
      author: "assistant",
      partial: false,
      parts: [
        { type: "tool_call", name: "Read", callId: "r1", args: { path: "a.ts" } },
        { type: "tool_result", name: "Read", callId: "r1", result: { ok: true } },
      ],
    },
    ...events,
  ];
  const mixedHtml = renderToStaticMarkup(createElement(AgentConversationTimeline, {
    events: mixedEvents,
    toolExecutions: buildToolExecutionIndex(mixedEvents),
    lastUserIndex: -1,
    onImageOpen: () => {},
  }));
  assert.match(mixedHtml, /agent-activity-summary/);
  assert.match(mixedHtml, /agent-ask-user-answered/);
});

test("coding command requires a token boundary and preserves multiline tasks", () => {
  assert.deepEqual(parseWorkCommand("/coding 修复\n并验证"), {
    kind: "coding", label: "编码子代理", body: "修复\n并验证",
  });
  assert.equal(parseWorkCommand("/coding")?.label, "编码子代理");
  assert.equal(parseWorkCommand("/codingExtra"), null);
  const events: AgentEvent[] = [
    { id: "u", author: "user", partial: false, parts: [{ type: "text", text: "/coding 修复解析器" }] },
    { id: "a", author: "assistant", partial: false, invocationId: "I", parts: [
      { type: "tool_call", name: "coding_agent", callId: "C", args: { task: "修复解析器" } },
      { type: "tool_result", name: "coding_agent", callId: "C",
        result: { subagent_session_id: "child", changed_files: ["parser.ts"] } },
    ] },
  ];
  const html = renderToStaticMarkup(createElement(AgentConversationTimeline, {
    events, toolExecutions: buildToolExecutionIndex(events), lastUserIndex: 0, onImageOpen: () => {},
  }));
  assert.match(html, /agent-work-command">编码子代理/);
  assert.match(html, /修复解析器/);
  assert.match(html, /agent-subagent-card/);
  assert.match(html, /修改 1 个文件/);
});
