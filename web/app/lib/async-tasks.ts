export interface AsyncTask {
  taskId: string;
  sessionId: string;
  tool: string;
  status: string;
  startedAt: number;
  finishedAt?: number;
  revision: number;
  stdoutBytes: number;
  stderrBytes: number;
  action?: string;
  usage?: { inputTokens: number; outputTokens: number; totalTokens: number };
  screenshotCount?: number;
  matches?: { rule: number; stream: string; offset: number }[];
  summary?: string;
  exitCode?: number;
}

export const asyncLabels: Record<string, string> = {
  reserved: "已提交",
  queued: "排队中",
  running: "后台运行",
  cancelling: "正在停止",
  cancelled: "已取消",
  succeeded: "已完成",
  failed: "失败",
  timed_out: "已超时",
  partial: "部分完成",
  interrupted: "已中断，结果未知",
};

export function mergeTask(
  old: AsyncTask | undefined,
  next: AsyncTask,
): AsyncTask {
  if (!old || old.taskId !== next.taskId || old.sessionId !== next.sessionId)
    return next;
  const latest =
    old.revision > next.revision || (old.finishedAt && !next.finishedAt)
      ? old
      : next;
  return {
    ...latest,
    stdoutBytes: Math.max(old.stdoutBytes, next.stdoutBytes),
    stderrBytes: Math.max(old.stderrBytes, next.stderrBytes),
  };
}

// Only references already bound to the selected session/task can reach the
// image viewer. In particular, never follow arbitrary URLs in tool output.
export function taskScreenshots(value: unknown, session: string, id: string): string[] {
  if (!Array.isArray(value)) return [];
  const prefix = `/__tuka_async__/${session}/${id}/`;
  return value.filter((path): path is string =>
    typeof path === "string" && path.startsWith(prefix) &&
    /^[a-f0-9-]{36}\.(?:png|jpe?g|webp|gif)$/.test(path.slice(prefix.length))
  ).slice(-32);
}
