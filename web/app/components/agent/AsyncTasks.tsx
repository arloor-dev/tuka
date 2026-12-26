import { createContext, useEffect, useState } from "react";
import { tukaFetch } from "~/lib/tuka-client";
import type { TukaTarget } from "~/lib/tuka-targets";
import { asyncLabels, mergeTask, taskScreenshots, type AsyncTask } from "~/lib/async-tasks";

export const AsyncStatusContext = createContext<Record<string, string>>({});

// Global SSE only carries counters. Fetch a bounded tail for the one expanded row.
export function AsyncTasks({
  target,
  sessionId,
  onStatus,
  onOpenGallery,
}: {
  target: TukaTarget;
  sessionId: string;
  onOpenGallery: (images: {src: string; alt: string}[]) => void;
  onStatus: (labels: Record<string, string>) => void;
}) {
  const [rows, setRows] = useState<AsyncTask[]>([]);
  const [open, setOpen] = useState("");
  const [stream, setStream] = useState("stdout");
  const [shots, setShots] = useState<string[]>([]);
  const [text, setText] = useState("");
  const [error, setError] = useState("");
  const [more, setMore] = useState(false);
  const path = `sessions/${encodeURIComponent(sessionId)}/async-tasks`;
  const selected = rows.find((t) => t.taskId === open);
  const statusKey = JSON.stringify(
    rows.map((t) => [t.taskId, asyncLabels[t.status] || t.status]),
  );
  useEffect(() => {
    onStatus(Object.fromEntries(JSON.parse(statusKey)));
  }, [statusKey, onStatus]);
  useEffect(() => () => onStatus({}), [onStatus]);
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    let busy = false;
    let revision = 0;
    const refresh = async () => {
      if (document.hidden || busy) return;
      busy = true;
      const before = revision;
      try {
        const response = await tukaFetch(target, path, {
          signal,
          timeoutMs: 8000,
        });
        if (!response.ok) throw Error();
        const { tasks }: { tasks: AsyncTask[] } = await response.json();
        if (!signal.aborted && before === revision)
          setRows((old) =>
            tasks
              .filter((t) => t.sessionId === sessionId && t.tool === "shell")
              .map((t) =>
                mergeTask(
                  old.find((x) => x.taskId === t.taskId),
                  t,
                ),
              ),
          );
      } catch {
        /* a lost frame is repaired by the next snapshot */
      } finally {
        busy = false;
      }
    };
    const event = (e: Event) => {
      const task = (e as CustomEvent<AsyncTask>).detail;
      if (
        document.hidden ||
        task?.sessionId !== sessionId ||
        !task?.taskId ||
        task.tool !== "shell"
      )
        return;
      revision++;
      setRows((old) =>
        [
          mergeTask(
            old.find((x) => x.taskId === task.taskId),
            task,
          ),
          ...old.filter((x) => x.taskId !== task.taskId),
        ]
          .sort(
            (a, b) =>
              Number(!!a.finishedAt) - Number(!!b.finishedAt) ||
              b.startedAt - a.startedAt,
          )
          .slice(0, 64),
      );
    };
    void refresh();
    const timer = window.setInterval(refresh, 15000);
    window.addEventListener("tuka-async", event);
    window.addEventListener("tuka-async-reconnect", refresh);
    document.addEventListener("visibilitychange", refresh);
    return () => {
      controller.abort();
      window.clearInterval(timer);
      window.removeEventListener("tuka-async", event);
      window.removeEventListener("tuka-async-reconnect", refresh);
      document.removeEventListener("visibilitychange", refresh);
    };
  }, [target, path, sessionId]);
  const showing = !!selected && (more || !selected.finishedAt);
  const selectedTool = selected?.tool;
  useEffect(() => {
    if (!open || !showing) return;
    const isShell = selectedTool === "shell";
    const controller = new AbortController();
    let cursor: number | undefined;
    let tail = "";
    let busy = false;
    let dirty = false;
    let seenBytes = -1;
    let seenRev = -1;
    const read = async () => {
      if (busy || document.hidden || controller.signal.aborted) return;
      busy = true;
      try {
        const query = isShell ? new URLSearchParams({ stream }) : null;
        if (query && cursor !== undefined) query.set("cursor", String(cursor));
        const suffix = query ? `?${query}` : "";
        const response = await tukaFetch(
          target,
          `${path}/${encodeURIComponent(open)}/output${suffix}`,
          { signal: controller.signal, timeoutMs: 8000 },
        );
        if (!response.ok)
          throw Error(
            response.status === 410 ? "输出已过期" : "读取失败，重新展开可重试",
          );
        const data = await response.json();
        if (
          controller.signal.aborted ||
          data.task.taskId !== open ||
          data.task.sessionId !== sessionId
        )
          return;
        if (data.gap || cursor !== data.from) tail = data.from > 0 ? "…\n" : "";
        tail = (tail + (data.text ?? ""))
          .slice(-8192)
          .replace(/^[\uDC00-\uDFFF]/, "");
        setText(tail || data.result?.summary || "暂无输出");
        if (!isShell) setShots(taskScreenshots(data.result?.screenshots, sessionId, open));
        const prevCursor = cursor;
        cursor = isShell && data.totalBytes - data.next <= 4096 ? data.next : undefined;
        if (isShell && prevCursor !== undefined && data.next < data.totalBytes && data.next > data.from) {
          dirty = true;
        }
      } catch (e) {
        if (!controller.signal.aborted) { setShots([]); setText(String(e)); }
      } finally {
        busy = false;
        if (dirty && !controller.signal.aborted) {
          dirty = false;
          void read();
        }
      }
    };
    const trigger = () => {
      if (document.hidden || controller.signal.aborted) return;
      if (busy) {
        dirty = true;
        return;
      }
      void read();
    };
    const onTask = (e: Event) => {
      const task = (e as CustomEvent<AsyncTask>).detail;
      if (!task || task.sessionId !== sessionId || task.taskId !== open) return;
      const offset = stream === "stderr" ? task.stderrBytes : task.stdoutBytes;
      if (offset > seenBytes || task.revision > seenRev) {
        seenBytes = Math.max(seenBytes, offset);
        seenRev = Math.max(seenRev, task.revision);
        trigger();
      }
    };
    void read();
    const timer = selected?.finishedAt ? undefined : window.setInterval(trigger, 15000);
    if (!selected?.finishedAt) {
      window.addEventListener("tuka-async", onTask);
      window.addEventListener("tuka-async-reconnect", trigger);
    }
    document.addEventListener("visibilitychange", trigger);
    return () => {
      controller.abort();
      if (timer !== undefined) window.clearInterval(timer);
      window.removeEventListener("tuka-async", onTask);
      window.removeEventListener("tuka-async-reconnect", trigger);
      document.removeEventListener("visibilitychange", trigger);
    };
  }, [target, path, sessionId, open, showing, stream, selectedTool, selected?.finishedAt]);
  const cancel = async (id: string) => {
    setError("");
    try {
      const response = await tukaFetch(
        target,
        `${path}/${encodeURIComponent(id)}/cancel`,
        { method: "POST" },
      );
      if (!response.ok) throw Error();
      const task = await response.json();
      setRows((old) =>
        old.map((row) => (row.taskId === id ? mergeTask(row, task) : row)),
      );
    } catch {
      setError("停止失败，请重试");
    }
  };
  if (!rows.length) return null;
  const active = rows.filter((t) => !t.finishedAt);
  return (
    <section
      className="agent-queue-panel"
      aria-label="后台任务"
      style={{ maxHeight: "26vh", overflowY: "auto", fontSize: 13 }}
    >
      <button type="button" onClick={() => setMore(!more)} aria-expanded={more}>
        后台任务 · {active.length} 进行中 / {rows.length} 条 {more ? "▴" : "▾"}
      </button>
      {error && <span role="alert">{error}</span>}
      {(more ? rows : active).map((t) => (
        <div key={t.taskId}>
          <div style={{ display: "flex", alignItems: "center", gap: 12 }}>
            <button
              style={{ flex: 1, textAlign: "left" }}
              type="button"
              onClick={() => {
                setOpen(open === t.taskId ? "" : t.taskId);
                setShots([]);
                setText("");
                setStream("stdout");
              }}
            >
              {t.tool} · {t.taskId.slice(0, 6)} ·{" "}
              {asyncLabels[t.status] || t.status}{t.matches?.length ? ` · 命中 ${t.matches.length}` : ""} {t.finishedAt ? "" : t.action}
            </button>
            {!t.finishedAt && (
              <button
                type="button"
                disabled={t.status === "cancelling"}
                onClick={() => void cancel(t.taskId)}
              >
                停止
              </button>
            )}
          </div>
          {open === t.taskId && (
            <>
              {t.tool === "shell" &&
                ["stdout", "stderr"].map((s) => (
                  <button
                    key={s}
                    type="button"
                    disabled={s === stream}
                    onClick={() => {
                      setStream(s);
                      setText("");
                    }}
                  >
                    {s}　
                  </button>
                ))}
              {t.usage && <span>用量 {t.usage.totalTokens} tokens · 输入 {t.usage.inputTokens} / 输出 {t.usage.outputTokens}　</span>}
              {shots.length > 0 && <button type="button" onClick={() => onOpenGallery(shots.map((src, i) => ({src, alt:`后台任务截图 ${i+1}`})))}>查看截图（{shots.length}）</button>}
              <pre
                style={{
                  whiteSpace: "pre-wrap",
                  overflowWrap: "anywhere",
                  maxHeight: 144,
                  overflow: "auto",
                }}
              >
                {text}
              </pre>
            </>
          )}
        </div>
      ))}
    </section>
  );
}
