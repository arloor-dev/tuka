import { useMemo } from "react";
import {
  asRecord,
  MarkdownBlock,
  type AgentEvent,
  type ToolExecutionIndex,
} from "./agent-view";

const marks: Record<string, string> = {
  pending: "○",
  in_progress: "◉",
  completed: "✓",
  blocked: "阻塞",
  cancelled: "取消",
};

export function workCards(index: ToolExecutionIndex, events: AgentEvent[]) {
  const lastCommand = events.reduce(
    (last, e, i) =>
      e.author === "user" &&
      e.parts.some((p) =>
        /^\/(plan|approve|keep)(?:\s|$)/.test(p.text?.trim() ?? ""),
      )
        ? i
        : last,
    -1,
  );
  const seen = new Set<string>();
  return Array.from(index.byCallLocation.values())
    .reverse()
    .flatMap(({ call, result, callLocation }) => {
      if (call?.name !== "update_todos" && call?.name !== "write_artifact")
        return [];
      const data = asRecord(call.args);
      const saved = asRecord(result?.result);
      if (!data || !saved || typeof saved.work_id !== "string") return [];
      const list = call.name === "update_todos";
      const key = `${saved.work_id}:${list ? "todos" : data.type}`;
      if (list && seen.has(key)) return [];
      const latest = !seen.has(key);
      seen.add(key);
      const todos =
        list && Array.isArray(data.todos)
          ? data.todos.map(asRecord).filter((x) => x !== null)
          : [];
      const progress = `${todos.filter((x) => x.status === "completed").length}/${todos.length}`;
      const heading = list
        ? `任务清单 ${progress}`
        : `${data.type === "walkthrough" ? "完工说明" : "实施方案"} · ${data.title} v${saved.revision}`;
      return [
        {
          key: `${key}:${saved.revision}`,
          group: key,
          latest,
          heading,
          todos,
          content: String(data.content ?? ""),
          approval:
            (callLocation?.eventIndex ?? -1) > lastCommand
              ? String(saved.approval ?? "")
              : "",
        },
      ];
    });
}

export function WorkPanel({
  index,
  events,
  disabled,
  send,
  comment,
}: {
  events: AgentEvent[];
  comment: (message: string) => void;
  index: ToolExecutionIndex;
  disabled: boolean;
  send: (message: string) => void;
}) {
  const cards = useMemo(() => workCards(index, events), [index, events]);
  if (!cards.length) return null;
  const current = cards[0].todos.find((t) => t.status === "in_progress");
  return (
    <details className="agent-work" onClick={(e) => e.stopPropagation()}>
      <summary>
        {cards[0].heading}
        {current ? ` · ${current.content}` : ""} · 工作产物
      </summary>
      <div className="agent-work-list">
        {cards.map((card, index) => {
          const previous =
            card.content &&
            cards.slice(index + 1).find((c) => c.group === card.group);
          return (
            <details key={card.key} open={card.latest && card === cards[0]}>
              <summary>
                {card.heading}
                {!card.latest && "（历史）"}
              </summary>
              {card.todos.map((t) => (
                <div key={String(t.id)}>
                  {marks[String(t.status)]} {String(t.content)}
                  {t.reason ? ` · ${t.reason}` : ""}
                </div>
              ))}
              {card.content && (
                <>
                  <MarkdownBlock content={card.content} streaming={false} />
                  {previous && (
                    <details>
                      <summary>与上一版对照</summary>
                      <div className="agent-work-compare">
                        {[previous, card].map((version) => (
                          <div key={version.key}>
                            <strong>{version.heading}</strong>
                            <pre>{version.content}</pre>
                          </div>
                        ))}
                      </div>
                    </details>
                  )}
                  <button
                    type="button"
                    onClick={() =>
                      void navigator.clipboard.writeText(card.content)
                    }
                  >
                    复制 Markdown
                  </button>
                  <a
                    download={`${card.key.replaceAll(":", "-")}.md`}
                    href={`data:text/markdown;charset=utf-8,${encodeURIComponent(card.content)}`}
                  >
                    导出
                  </a>
                </>
              )}
              {card.latest &&
                /^\/approve [0-9a-f-]{36}$/.test(card.approval) && (
                  <>
                    <button
                      disabled={disabled}
                      onClick={() => send(card.approval)}
                    >
                      批准并执行
                    </button>
                    <button
                      disabled={disabled}
                      onClick={() =>
                        send(card.approval.replace("/approve ", "/keep "))
                      }
                    >
                      仅保留
                    </button>
                    <button
                      disabled={disabled}
                      onClick={(e) => {
                        const quote = window.getSelection();
                        const inCard =
                          quote?.anchorNode &&
                          e.currentTarget
                            .closest("details")
                            ?.contains(quote.anchorNode);
                        comment(
                          inCard && quote?.toString()
                            ? `关于「${quote.toString().slice(0, 1000)}」，请修改：`
                            : "请修改方案：",
                        );
                      }}
                    >
                      提出修改
                    </button>
                  </>
                )}
            </details>
          );
        })}
      </div>
    </details>
  );
}
