import { useLayoutEffect, useRef, useState } from "react";
import { ChevronDownIcon, ChevronRightIcon, DocumentTextIcon } from "@heroicons/react/24/outline";
import {
  asRecord, copyTextToClipboard, isUserEvent, MarkdownBlock, toolPartLocationKey,
  type AgentEvent, type ToolExecution, type ToolExecutionIndex,
} from "./agent-view";

export function parseWorkCommand(text: string) {
  const match = /^(\/plan|\/coding)(?:\s+([\s\S]+))?$/.exec(text.trim());
  if (!match) return null;
  const [, , rest = ""] = match;
  if (match[1] === "/coding") {
    return { kind: "coding", label: "编码子代理", body: rest } as const;
  }
  return { kind: "plan", label: "Plan", body: rest || "进入 Plan 模式" } as const;
}

const marks: Record<string, string> = {
  pending: "○", in_progress: "◉", completed: "✓", blocked: "阻塞", cancelled: "取消",
};

export function isSuccessfulTodosExecution({ call, result }: ToolExecution) {
  if (call?.name !== "update_todos") return false;
  const todos = asRecord(call.args)?.todos;
  const saved = asRecord(result?.result);
  if (!Array.isArray(todos) || todos.length === 0 || !saved || saved.error != null) return false;
  return (typeof saved.work_id === "string" && saved.work_id !== "" && typeof saved.revision === "number") ||
    (saved.count === todos.length && typeof saved.completed === "number" && typeof saved.active === "boolean");
}

export type WorkCard = {
  key: string;
  location: string;
  group: string;
  kind: string;
  latest: boolean;
  todoState?: "blocked" | "finished" | "active";
  summary: string;
  title: string;
  revision: number;
  status: "history" | "current";
  todos: Array<Record<string, unknown>>;
  artifactId: string;
  path: string;
  unavailable: boolean;
  source: string;
  heading: string;
  content: string;
};

export function todoCardFromExecution(
  execution: ToolExecution,
  replyStart: number
): WorkCard | null {
  const { call, callLocation } = execution;
  if (!callLocation || !isSuccessfulTodosExecution(execution)) return null;
  const args = asRecord(call?.args);
  const saved = asRecord(execution.result?.result);
  const todos = Array.isArray(args?.todos)
    ? args.todos.map(asRecord).filter((todo) => todo !== null)
    : [];
  if (!args || !saved || todos.length === 0) return null;
  const savedWorkId = typeof saved.work_id === "string" && typeof saved.revision === "number" ? saved.work_id : "";
  const group = `${savedWorkId || `reply-${replyStart}`}:todos`;
  const done = todos.filter(todo => todo.status === "completed").length;
  const total = todos.length;
  const blocked = todos.find(todo => todo.status === "blocked");
  let todoState: "blocked" | "finished" | "active" = "active";
  let heading = `任务清单 ${done}/${total}`;
  if (todos.every(todo => todo.status === "completed" || todo.status === "cancelled")) {
    todoState = "finished";
    heading = done === total ? `✓ ${done} 项已完成` : `已结束 · ${done} 完成 · ${total - done} 取消`;
  } else if (blocked) {
    todoState = "blocked";
    const content = typeof blocked.content === "string" ? blocked.content.trim() : "";
    const reason = typeof blocked.reason === "string" ? blocked.reason.trim() : "";
    heading += " · 阻塞";
    if (content) heading += ` · ${content}`;
    if (reason) heading += `：${reason}`;
  } else {
    const task = todos.find(todo => todo.status === "in_progress") ?? todos.find(todo => todo.status === "pending");
    const current = typeof task?.content === "string" ? task.content.trim() : "";
    if (current) heading += ` · ${current}`;
  }
  const revision = typeof saved.revision === "number" ? saved.revision : 0;
  return {
    key: `${group}:${!savedWorkId ? toolPartLocationKey(callLocation) : revision}`,
    location: toolPartLocationKey(callLocation),
    group,
    kind: "todos",
    latest: true,
    todoState,
    summary: "",
    title: "",
    revision,
    status: "current",
    todos,
    artifactId: "",
    path: "",
    unavailable: false,
    source: "",
    heading,
    content: "",
  };
}

export function workCards(index: ToolExecutionIndex, events: AgentEvent[]): WorkCard[] {
  let replyStart = -1;
  const replyStarts: number[] = [];
  for (let eventIndex = 0; eventIndex < events.length; eventIndex++) {
    if (isUserEvent(events[eventIndex])) replyStart = eventIndex;
    replyStarts.push(replyStart);
  }
  const seen = new Set<string>();
  return Array.from(index.byCallLocation.values()).reverse().flatMap(execution => {
    const { call, result, callLocation } = execution;
    if (!callLocation) return [];
    if (call?.name === "update_todos") {
      const card = todoCardFromExecution(execution, replyStarts[callLocation.eventIndex] ?? -1);
      if (!card || seen.has(card.group)) return [];
      seen.add(card.group);
      return [card];
    }
    const data = asRecord(call?.args);
    const saved = asRecord(result?.result);
    if (!data || !saved || saved.error != null) return [];
    const rawType = (typeof saved.type === "string" && saved.type.trim()) || (typeof data.type === "string" && data.type.trim()) || "implementation_plan";
    if (call?.name !== "write_artifact" || (rawType !== "implementation_plan" && rawType !== "walkthrough")) return [];
    if (typeof data.title !== "string" || typeof data.content !== "string" || typeof saved.revision !== "number") return [];
    const artifactId = typeof saved.artifact_id === "string" ? saved.artifact_id : "";
    const savedWorkId = typeof saved.work_id === "string" && typeof saved.revision === "number" ? saved.work_id : "";
    const docId = artifactId || savedWorkId || call?.callId || toolPartLocationKey(callLocation);
    const group = `${docId}:${rawType}`;
    const latestKey = artifactId || rawType;
    const latest = !seen.has(latestKey);
    seen.add(latestKey);
    const title = String(data.title ?? "");
    const revision = saved.revision as number;
    const status: "history" | "current" = latest ? "current" : "history";
    return [{
      key: `${group}:${revision}`,
      location: toolPartLocationKey(callLocation),
      group, kind: rawType, latest, todoState: undefined,
      summary: typeof data.summary === "string" ? data.summary : "", title, revision, status, todos: [], artifactId,
      path: typeof saved.file_path === "string" ? saved.file_path : "",
      unavailable: saved.file_unavailable === true,
      source: typeof saved.source === "string" ? saved.source : "",
      heading: `${rawType === "walkthrough" ? "完工说明" : "实施方案"} · ${title}`,
      content: String(data.content ?? ""),
    }];
  });
}

export type ReviewActions = {
  disabled: boolean;
  draft: string;
  execute: (card: WorkCard) => void;
  comment: (card: WorkCard, quote?: string) => void;
};

const statusLabels = { history: "历史版本", current: "当前版本" };

function WorkReader({ card, review, close }: { card: WorkCard; review?: ReviewActions; close: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const body = useRef<HTMLDivElement>(null);
  const [copied, setCopied] = useState("");
  useLayoutEffect(() => {
    const node = dialog.current!;
    node.showModal();
    return () => node.close();
  }, []);
  const comment = () => {
    const selection = window.getSelection();
    const quote = selection?.anchorNode && selection.focusNode && body.current?.contains(selection.anchorNode) &&
      body.current.contains(selection.focusNode) ? selection.toString().trim().slice(0, 1000) : undefined;
    dialog.current?.close();
    close();
    review?.comment(card, quote);
  };
  return <dialog className="agent-reader" ref={dialog} aria-label={card.heading} onCancel={close}
    onClick={event => { event.stopPropagation(); if (event.target === event.currentTarget) close(); }}>
    <header className="agent-work-actions">
      <strong>{card.heading}</strong>
      <span className="agent-work-badge">v{card.revision} · {statusLabels[card.status]}</span>
      <button type="button" onClick={close}>关闭</button>
    </header>
    <div className="agent-reader-body" ref={body} tabIndex={0}>
      <MarkdownBlock content={card.content} streaming={false} />
      <div className="agent-work-actions">
        <button type="button" onClick={async () => setCopied(await copyTextToClipboard(card.content) ? "md" : "")}>
          {copied === "md" ? "已复制" : "复制 Markdown"}
        </button>
        {card.path && review && <button type="button" title={card.path} onClick={async () =>
          setCopied(await copyTextToClipboard(card.path) ? "path" : "")}>{copied === "path" ? "已复制" : "复制服务端路径"}</button>}
        <a download={`${card.key.replaceAll(":", "-")}.md`} href={`data:text/markdown;charset=utf-8,${encodeURIComponent(card.content)}`}>导出</a>
        {card.source && <span>已导入</span>}
        {card.unavailable && <span>文件不可用</span>}
      </div>
    </div>
    {review && card.kind === "implementation_plan" && <footer className="agent-work-actions">
      {review.draft && <span title={review.draft}>执行附注：{review.draft}</span>}
      <button type="button" onMouseDown={event => event.preventDefault()} onClick={comment}>提出修改</button>
      <button type="button" className="agent-work-primary" disabled={review.disabled}
        onClick={() => { close(); review.execute(card); }}>{review.draft ? "附注并执行" : "按此方案执行"}</button>
    </footer>}
  </dialog>;
}

export function WorkDocument({ card, review, todoExpanded, onToggleTodo }: {
  card: WorkCard; review?: ReviewActions; todoExpanded: boolean; onToggleTodo: () => void;
}) {
  const [open, setOpen] = useState(false);
  if (card.kind === "todos") {
    return <section className="agent-todo-card" data-state={card.todoState}>
      <button type="button" aria-expanded={todoExpanded} onClick={onToggleTodo}>
        <strong>{card.heading}</strong>
        {todoExpanded ? <ChevronDownIcon aria-hidden="true" /> : <ChevronRightIcon aria-hidden="true" />}
      </button>
      {todoExpanded && <ul>
        {card.todos.map((todo, i) => <li key={String(todo.id ?? i)} data-status={String(todo.status)}>
          <span>{marks[String(todo.status)]}</span>
          <div>
            <span>{String(todo.content ?? "")}</span>
            {typeof todo.reason === "string" && todo.reason.trim() &&
              <span className="agent-todo-reason">{todo.reason}</span>}
          </div>
        </li>)}
      </ul>}
    </section>;
  }
  return <>
    <button type="button" aria-haspopup="dialog" className="agent-work-document"
      data-status={card.status} onClick={() => setOpen(true)}>
      <DocumentTextIcon aria-hidden="true" />
      <strong>{card.heading}</strong>
      <span className="agent-work-badge" data-status={card.status}>v{card.revision} · {statusLabels[card.status]}</span>
      <span aria-hidden="true">›</span>
      {card.summary && <span className="agent-work-summary">{card.summary}</span>}
    </button>
    {open && <WorkReader card={card} review={review} close={() => setOpen(false)} />}
  </>;
}
