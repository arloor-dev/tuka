import { useMemo, useState } from "react";
import type { StockEntry, StockHqData } from "../../types/real-time";

interface StockCardViewProps {
  stocksData: (StockHqData | null)[];
  codes?: StockEntry[];
  colored: boolean;
}

type SortKey = "default" | "changePercent" | "profit" | "positionValue";

const MARKET_BADGE: Record<string, string> = {
  sh: "bg-rose-50 text-rose-600 ring-rose-200/70",
  sz: "bg-sky-50 text-sky-600 ring-sky-200/70",
  bj: "bg-amber-50 text-amber-700 ring-amber-200/70",
  hk: "bg-purple-50 text-[#5b49ce] ring-purple-200/70",
};

function parseNum(value?: string | number | null): number {
  if (typeof value === "number") return Number.isNaN(value) ? 0 : value;
  if (!value) return 0;
  const parsed = Number.parseFloat(value);
  return Number.isNaN(parsed) ? 0 : parsed;
}

function formatSignedStr(value?: string, suffix = ""): string {
  if (!value) return "-";
  const num = Number.parseFloat(value);
  if (Number.isNaN(num)) return "-";
  if (num > 0) return `+${value}${suffix}`;
  return `${value}${suffix}`;
}

function formatSignedMoney(value?: string): string {
  if (!value) return "-";
  const num = Number.parseFloat(value);
  if (Number.isNaN(num)) return "-";
  const hasDecimal = value.includes(".");
  const formatted = Math.abs(num).toLocaleString("zh-CN", {
    minimumFractionDigits: hasDecimal ? 1 : 0,
    maximumFractionDigits: hasDecimal ? 1 : 0,
  });
  if (num > 0) return `+${formatted}`;
  if (num < 0) return `-${formatted}`;
  return formatted;
}

export function StockCardView({
  stocksData,
  codes = [],
  colored,
}: StockCardViewProps) {
  const [sortKey, setSortKey] = useState<SortKey>("default");

  const totalPositionValue = useMemo(
    () =>
      stocksData.reduce((total, stock) => {
        if (stock && stock.positionValue) {
          return total + parseFloat(stock.positionValue);
        }
        return total;
      }, 0),
    [stocksData],
  );

  const items = useMemo(() => {
    const paired = stocksData.map((stock, index) => ({
      stock,
      code: codes[index]?.code ?? String(index),
      index,
    }));
    if (sortKey === "default") return paired;

    return [...paired].sort((a, b) => {
      if (!a.stock && !b.stock) return 0;
      if (!a.stock) return 1;
      if (!b.stock) return -1;
      const getVal = (s: StockHqData) => {
        if (sortKey === "changePercent") return parseNum(s.changePercent);
        if (sortKey === "profit")
          return s.profit ? parseNum(s.profit) : Number.NEGATIVE_INFINITY;
        if (sortKey === "positionValue")
          return s.positionValue ? parseNum(s.positionValue) : -1;
        return 0;
      };
      return getVal(b.stock) - getVal(a.stock);
    });
  }, [stocksData, codes, sortKey]);

  const quoteTextClass = (value: string | undefined) => {
    if (!value) return "text-slate-400";
    const num = Number.parseFloat(value);
    if (Number.isNaN(num) || num === 0) return "text-slate-500";
    if (!colored) return num < 0 ? "text-slate-500" : "text-slate-900";
    return num > 0 ? "text-rose-600" : "text-emerald-600";
  };

  const quotePillClass = (value: string | undefined) => {
    if (!value) return "bg-slate-100 text-slate-500";
    const num = Number.parseFloat(value);
    if (Number.isNaN(num) || num === 0) return "bg-slate-100 text-slate-500";
    if (!colored) {
      return num > 0
        ? "bg-slate-100 text-slate-800 ring-1 ring-inset ring-slate-200"
        : "bg-slate-50 text-slate-500 ring-1 ring-inset ring-slate-200/70";
    }
    return num > 0
      ? "bg-rose-50 text-rose-600 ring-1 ring-inset ring-rose-200/70"
      : "bg-emerald-50 text-emerald-700 ring-1 ring-inset ring-emerald-200/70";
  };

  return (
    <div className="space-y-3">
      <div className="flex items-center justify-between px-0.5">
        <span className="text-xs font-medium text-slate-500">
          共 <span className="tabular-nums text-slate-700">{items.length}</span>{" "}
          只自选股
        </span>
        <select
          aria-label="排序方式"
          value={sortKey}
          onChange={(e) => setSortKey(e.target.value as SortKey)}
          className="h-8 rounded-lg border border-slate-200 bg-white px-2.5 text-xs font-medium text-slate-700 shadow-2xs focus:border-[#5b49ce] focus:outline-none"
        >
          <option value="default">自定义顺序</option>
          <option value="changePercent">按涨跌幅</option>
          <option value="profit">按今日盈亏</option>
          <option value="positionValue">按持仓金额</option>
        </select>
      </div>

      {items.map(({ stock, code }) => {
        if (!stock) {
          return (
            <div
              key={code}
              className="flex items-center justify-between rounded-2xl border border-slate-200/80 bg-white px-4 py-3.5 text-xs text-slate-400 shadow-xs"
            >
              <span className="font-mono text-slate-600">{code}</span>
              <span>暂无行情数据</span>
            </div>
          );
        }

        const marketLower = (stock.market || "").toLowerCase();
        const badgeTone = !colored
          ? "bg-slate-100 text-slate-500 ring-slate-200/70"
          : MARKET_BADGE[marketLower] ||
            "bg-slate-100 text-slate-600 ring-slate-200/70";

        const posRatio =
          stock.positionValue && totalPositionValue > 0
            ? (parseFloat(stock.positionValue) / totalPositionValue) * 100
            : null;

        return (
          <article
            key={code}
            className="rounded-2xl border border-slate-200/85 bg-white p-4 shadow-xs"
          >
            {/* 头部：名称代码 & 价格涨跌 */}
            <div className="flex items-start justify-between gap-3">
              <div className="min-w-0">
                <a
                  href={stock.wapHref}
                  target="_blank"
                  rel="noreferrer"
                  className="block truncate text-[15px] font-bold text-slate-900 hover:text-[#5b49ce]"
                >
                  {stock.name}
                </a>
                <div className="mt-1 flex items-center gap-1.5">
                  <span
                    className={`inline-flex items-center rounded px-1.5 py-0.5 text-[10px] font-semibold uppercase ring-1 ring-inset ${badgeTone}`}
                  >
                    {stock.market}
                  </span>
                  <span className="font-mono text-xs text-slate-400">
                    {stock.code}
                  </span>
                </div>
              </div>

              <div className="flex shrink-0 items-center gap-2.5">
                <div className="text-right">
                  <div
                    className={`text-base font-bold tabular-nums ${quoteTextClass(
                      stock.changePercent,
                    )}`}
                  >
                    {stock.price === 0 ? "-" : stock.priceFormatted}
                  </div>
                  <div
                    className={`text-xs font-medium tabular-nums ${quoteTextClass(
                      stock.changePercent,
                    )}`}
                  >
                    {stock.price === 0
                      ? "-"
                      : formatSignedStr(stock.priceChange)}
                  </div>
                </div>
                <span
                  className={`inline-flex min-w-[68px] items-center justify-center rounded-xl px-2 py-1.5 text-xs font-bold tabular-nums ${quotePillClass(
                    stock.changePercent,
                  )}`}
                >
                  {stock.price === 0
                    ? "-"
                    : formatSignedStr(stock.changePercent, "%")}
                </span>
              </div>
            </div>

            {/* 持仓信息条 */}
            {stock.count ? (
              <div className="mt-3 rounded-xl bg-slate-50/90 p-3">
                <div className="grid grid-cols-3 gap-2 text-xs">
                  <div>
                    <span className="block text-[11px] text-slate-400">
                      今日盈亏
                    </span>
                    <span
                      className={`mt-0.5 block font-bold tabular-nums ${quoteTextClass(
                        stock.profit,
                      )}`}
                    >
                      {formatSignedMoney(stock.profit)}
                    </span>
                  </div>
                  <div>
                    <span className="block text-[11px] text-slate-400">
                      持仓金额
                    </span>
                    <span className="mt-0.5 block font-semibold tabular-nums text-slate-800">
                      {stock.positionValue
                        ? `¥${Math.floor(
                            parseFloat(stock.positionValue),
                          ).toLocaleString("zh-CN")}`
                        : "-"}
                    </span>
                  </div>
                  <div className="text-right">
                    <span className="block text-[11px] text-slate-400">
                      持仓股数
                    </span>
                    <span className="mt-0.5 block font-medium tabular-nums text-slate-700">
                      {stock.count.toLocaleString("zh-CN")} 股
                    </span>
                  </div>
                </div>
                {posRatio !== null && (
                  <div className="mt-2.5 flex items-center gap-2">
                    <span className="text-[11px] text-slate-400">占比</span>
                    <div className="h-1.5 flex-1 overflow-hidden rounded-full bg-slate-200/70">
                      <div
                        className={`h-full rounded-full ${
                          colored ? "bg-[#5b49ce]/85" : "bg-slate-500"
                        }`}
                        style={{ width: `${Math.min(100, posRatio)}%` }}
                      />
                    </div>
                    <span className="text-[11px] font-semibold tabular-nums text-slate-600">
                      {posRatio.toFixed(1)}%
                    </span>
                  </div>
                )}
              </div>
            ) : null}

            {/* 同比 & 区间 & 时间 */}
            <div className="mt-3 flex flex-wrap items-center justify-between gap-2 border-t border-slate-100 pt-2.5 text-xs tabular-nums">
              <div className="flex flex-wrap items-center gap-3">
                <span>
                  <span className="text-slate-400">周 </span>
                  <span
                    className={`font-medium ${quoteTextClass(
                      stock.weeklyChange,
                    )}`}
                  >
                    {stock.weeklyChange
                      ? formatSignedStr(stock.weeklyChange, "%")
                      : "-"}
                  </span>
                </span>
                <span>
                  <span className="text-slate-400">月 </span>
                  <span
                    className={`font-medium ${quoteTextClass(
                      stock.monthlyChange,
                    )}`}
                  >
                    {stock.monthlyChange
                      ? formatSignedStr(stock.monthlyChange, "%")
                      : "-"}
                  </span>
                </span>
                <span className="text-slate-500">
                  <span className="text-slate-400">高</span> {stock.high || "-"}
                  <span className="mx-1 text-slate-300">/</span>
                  <span className="text-slate-400">低</span> {stock.low || "-"}
                </span>
              </div>
              <span className="font-mono text-[11px] text-slate-400">
                {stock.time || stock.date}
              </span>
            </div>
          </article>
        );
      })}
    </div>
  );
}
