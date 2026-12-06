import {
  ExclamationTriangleIcon,
  InboxIcon,
} from "@heroicons/react/24/outline";
import type { StockData } from "../types/stock";
import { ScrollToTopButton } from "./ScrollToTopButton";
import { TableView } from "./TableView";

interface LoaderData {
  data: StockData[];
  error: string | null;
  loading: boolean;
}

interface PanelProps {
  loaderData: LoaderData;
  emptyMessage?: string;
  onClearFilter?: () => void;
  onSectorClick?: (sector: string) => void;
}

function StateCard({
  title,
  description,
  tone = "muted",
  action,
}: {
  title: string;
  description?: string;
  tone?: "muted" | "error" | "loading";
  action?: React.ReactNode;
}) {
  return (
    <div
      className={`rounded-2xl border bg-white px-6 py-16 text-center shadow-xs ${
        tone === "error" ? "border-rose-200 bg-rose-50/40" : "border-slate-200/85"
      }`}
    >
      <div
        className={`mx-auto mb-3 grid h-11 w-11 place-items-center rounded-2xl ${
          tone === "error"
            ? "bg-rose-100 text-rose-600"
            : tone === "loading"
              ? "bg-[#f3f1ff] text-[#5b49ce]"
              : "bg-slate-100 text-slate-400"
        }`}
      >
        {tone === "error" ? (
          <ExclamationTriangleIcon className="h-5 w-5" aria-hidden="true" />
        ) : tone === "loading" ? (
          <span
            className="h-5 w-5 animate-spin rounded-full border-2 border-[#5b49ce] border-t-transparent"
            aria-hidden="true"
          />
        ) : (
          <InboxIcon className="h-5 w-5" aria-hidden="true" />
        )}
      </div>
      <p
        className={`text-sm font-semibold ${
          tone === "error" ? "text-rose-700" : "text-slate-800"
        }`}
      >
        {title}
      </p>
      {description && (
        <p className="mt-1 text-xs text-slate-500">{description}</p>
      )}
      {action && <div className="mt-4">{action}</div>}
    </div>
  );
}

export function Panel({
  loaderData,
  emptyMessage,
  onClearFilter,
  onSectorClick,
}: PanelProps) {
  const { data, error, loading } = loaderData;

  if (loading) {
    return (
      <StateCard
        tone="loading"
        title="数据加载中…"
        description="正在获取当日股吧人气榜数据，请稍候"
      />
    );
  }

  if (error) {
    return (
      <StateCard
        tone="error"
        title={error}
        description="请检查网络连接或切换其他日期重试"
      />
    );
  }

  if (data.length === 0) {
    return (
      <StateCard
        title={emptyMessage || "当日暂无人气股票数据"}
        description={
          emptyMessage
            ? "可以清空搜索关键词或尝试其他板块"
            : "非交易日或早盘 8:00 前数据可能尚未更新，可切换前一天查看"
        }
        action={
          onClearFilter ? (
            <button
              type="button"
              onClick={onClearFilter}
              className="inline-flex h-9 items-center rounded-xl border border-[#d4ccfa] bg-[#f5f3ff] px-4 text-xs font-semibold text-[#5b49ce] transition-colors hover:bg-[#ebe6ff]"
            >
              清空筛选条件
            </button>
          ) : undefined
        }
      />
    );
  }

  return (
    <>
      <TableView data={data} onSectorClick={onSectorClick} />
      <ScrollToTopButton />
    </>
  );
}
