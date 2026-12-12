import { useLayoutEffect, useRef, useState } from "react";
import { DocumentTextIcon } from "@heroicons/react/24/outline";
import {
  asRecord, copyTextToClipboard, eventText, isUserEvent, MarkdownBlock, toolPartLocationKey,
  type AgentEvent, type ToolExecutionIndex,
} from "./agent-view";

const ticketPattern = /^([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})(?:\s+([\s\S]+))?$/i;

export function parseWorkCommand(text: string) {
  const match = /^(\/plan|\/approve|\/keep)(?:\s+([\s\S]+))?$/.exec(text.trim());
  if (!match) return null;
  const [, command, rest = ""] = match;
  if (command === "/plan") return { kind: "plan", label: "Plan", body: rest || "进入 Plan 模式", ticket: "" } as const;
  const ticket = ticketPattern.exec(rest);
  if (command === "/approve" && ticket) {
    return { kind: "approve", label: "✓ 已批准实施方案，开始执行", body: ticket[2] ?? "", ticket: ticket[1] } as const;
  }
  if (command === "/keep" && (!rest || (ticket && !ticket[2]))) {
    return { kind: "keep", label: "已仅保留实施方案，退出计划模式", body: "", ticket: ticket?.[1] ?? "" } as const;
  }
  return null;
}

export function approvalCommand(ticket: string, draft: string) {
  const note = draft.trim();
  return `/approve ${ticket}${note ? ` ${note}` : ""}`;
}

const marks: Record<string, string> = {
  pending: "○", in_progress: "◉", completed: "✓", blocked: "阻塞", cancelled: "取消",
};

export function workCards(index: ToolExecutionIndex, events: AgentEvent[]) {
  const planTickets = new Map<number, string>();
  for (const { call, result, resultLocation } of index.byCallLocation.values()) {
    if (call?.name !== "write_artifact" || asRecord(call.args)?.type !== "implementation_plan" || !resultLocation) continue;
    const saved = asRecord(result?.result);
    if (typeof saved?.work_id !== "string" || typeof saved.revision !== "number" ||
        typeof saved.approval !== "string") continue;
    const approval = parseWorkCommand(saved.approval);
    if (approval?.kind === "approve" && !approval.body) {
      planTickets.set(resultLocation.eventIndex, approval.ticket);
    }
  }
  let reviewing = false;
  let pendingTicket = "";
  let lastKeep = -1;
  const commands = events.flatMap((event, eventIndex) => {
    const planTicket = planTickets.get(eventIndex);
    if (planTicket) {
      reviewing = true;
      pendingTicket = planTicket;
    }
    const exit = event.author === "system" && event.parts.some(p => p.type === "work_mode" && p.status === "auto");
    const command = exit ? parseWorkCommand("/keep") : isUserEvent(event) ? parseWorkCommand(eventText(event)) : null;
    if (!command) return [];
    switch (command.kind) {
      case "plan":
        reviewing = true;
        break;
      case "approve":
        if (command.ticket !== pendingTicket) return [];
        reviewing = false;
        break;
      case "keep":
        if (!reviewing || (command.ticket && command.ticket !== pendingTicket)) return [];
        reviewing = false;
        if (!exit) lastKeep = eventIndex;
        break;
    }
    pendingTicket = "";
    return [{ ...command, eventIndex }];
  });
  const seen = new Set<string>();
  return Array.from(index.byCallLocation.values()).reverse().flatMap(({ call, result, callLocation, resultLocation }) => {
    const data = asRecord(call?.args);
    const saved = asRecord(result?.result);
    if (!callLocation || !data || !saved || typeof saved.work_id !== "string" ||
        typeof saved.revision !== "number") return [];
    const kind = call?.name === "update_todos" ? "todos" : data.type;
    if (call?.name !== "update_todos" && (call?.name !== "write_artifact" ||
        (kind !== "implementation_plan" && kind !== "walkthrough"))) return [];
    if (kind !== "todos" && (typeof data.title !== "string" || typeof data.content !== "string")) return [];
    if (kind === "todos" && (resultLocation ?? callLocation).eventIndex < lastKeep) return [];
    const group = `${saved.work_id}:${kind}`;
    const artifactId = typeof saved.artifact_id === "string" ? saved.artifact_id : "";
    const latestKey = kind === "todos" ? group : artifactId || String(kind);
    const latest = !seen.has(latestKey);
    if (kind === "todos" && !latest) return [];
    seen.add(latestKey);
    const todos = kind === "todos" && Array.isArray(data.todos)
      ? data.todos.map(asRecord).filter((todo) => todo !== null) : [];
    const progress = `${todos.filter((todo) => todo.status === "completed").length}/${todos.length}`;
    const active = todos.some(todo => todo.status !== "completed" && todo.status !== "cancelled");
    const current = todos.find(todo => todo.status === "in_progress") ?? todos.find(todo => todo.status === "blocked");
    const title = String(data.title ?? "");
    const revision = saved.revision;
    const receipt = typeof saved.approval === "string" ? parseWorkCommand(saved.approval) : null;
    const ticket = kind === "implementation_plan" && receipt?.kind === "approve" && !receipt.body
      ? receipt.ticket : "";
    let status: "history" | "current" | "pending" | "approved" | "kept" =
      latest ? "current" : "history";
    if (latest && ticket) {
      const approved = artifactId && events.some((event, i) => i > (resultLocation ?? callLocation).eventIndex && isUserEvent(event) && parseWorkCommand(eventText(event))?.kind === "approve" && parseWorkCommand(eventText(event))?.ticket === ticket);
      const close = commands.find((command) =>
        command.eventIndex > (resultLocation ?? callLocation).eventIndex &&
        (command.kind === "plan" || command.ticket === ticket ||
          (command.kind === "keep" && !command.ticket)),
      );
      status = approved || close?.kind === "approve" ? "approved" : close?.kind === "keep" ? "kept" :
        close?.kind === "plan" ? "history" : "pending";
    }
    return [{
      key: `${group}:${revision}`, location: toolPartLocationKey(callLocation),
      group, kind, latest, active, workId: saved.work_id,
      summary: typeof data.summary === "string" ? data.summary : "", title, revision, status, todos, artifactId,
      path: typeof saved.file_path === "string" ? saved.file_path : "",
      unavailable: saved.file_unavailable === true,
      source: typeof saved.source === "string" ? saved.source : "",
      heading: kind === "todos" ? `任务清单 ${progress}${current ? ` · ${current.status === "blocked" ? "阻塞 · " : ""}${current.content}` : ""}` :
        `${kind === "walkthrough" ? "完工说明" : "实施方案"} · ${title}`,
      content: String(data.content ?? ""),
      approval: status === "pending" ? approvalCommand(ticket, "") : "",
      ticket,
    }];
  });
}

export type WorkCard = ReturnType<typeof workCards>[number];
export type ReviewActions = {
  disabled: boolean;
  draft: string;
  pending?: WorkCard;
  approve: (card: WorkCard) => void;
  comment: (card: WorkCard, quote?: string) => void;
};

const statusLabels = { pending: "待审阅", approved: "已批准", kept: "已保留", history: "历史版本", current: "当前版本" };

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
      {card.kind !== "todos" && <span className="agent-work-badge">v{card.revision} · {statusLabels[card.status]}</span>}
      <button type="button" onClick={close}>关闭</button>
    </header>
    <div className="agent-reader-body" ref={body} tabIndex={0}>
      {card.kind === "todos" ? card.todos.map((todo, i) => <p key={i}>
        {marks[String(todo.status)]} {String(todo.content)}{todo.reason ? ` · ${todo.reason}` : ""}
      </p>) : <>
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
      </>}
    </div>
    {review && review.pending?.key === card.key ? <footer className="agent-work-actions">
      {review.draft && <span title={review.draft}>执行附注：{review.draft}</span>}
      <button type="button" onMouseDown={event => event.preventDefault()} onClick={comment}>提出修改</button>
      <button type="button" className="agent-work-primary" disabled={review.disabled}
        onClick={() => { close(); review.approve(card); }}>{review.draft ? "附注并批准" : "批准并执行"}</button>
    </footer> : review && card.artifactId && card.kind === "implementation_plan" && !card.unavailable &&
      <footer className="agent-work-actions"><button type="button" onClick={comment}>基于此版修订</button></footer>}
  </dialog>;
}

export function WorkDocument({ card, review, shortcut = false }: {
  card: WorkCard; review?: ReviewActions; shortcut?: boolean;
}) {
  const [open, setOpen] = useState(false);
  const task = card.kind === "todos";
  return <>
    <button type="button" aria-haspopup="dialog" className={shortcut ? "agent-work" : "agent-work-document"}
      data-status={card.status} onClick={() => setOpen(true)}>
      {!task && <DocumentTextIcon aria-hidden="true" />}
      <strong>{shortcut && !task ? `审阅 v${card.revision} · ${card.title}` : card.heading}</strong>
      {!shortcut && !task && <span className="agent-work-badge" data-status={card.status}>v{card.revision} · {statusLabels[card.status]}</span>}
      <span aria-hidden="true">›</span>
      {!shortcut && card.summary && <span className="agent-work-summary">{card.summary}</span>}
    </button>
    {open && <WorkReader card={card} review={review} close={() => setOpen(false)} />}
  </>;
}

export function WorkPanel({ cards, review }: { cards: WorkCard[]; review: ReviewActions }) {
  const todos = cards.find(card => card.kind === "todos");
  const card = review.pending ?? (todos?.active && todos.workId === cards[0]?.workId ? todos : undefined);
  return card ? <WorkDocument key={card.key} card={card} review={review} shortcut /> : null;
}
