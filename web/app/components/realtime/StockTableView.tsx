import { useMemo, useState } from "react";
import {
  ChevronDownIcon,
  ChevronUpIcon,
} from "@heroicons/react/24/outline";
import type { StockEntry, StockHqData } from "../../types/real-time";

interface Props {
  stocksData: (StockHqData | null)[];
  codes: StockEntry[];
  colored: boolean;
}

type SortKey =
  | "default"
  | "price"
  | "changePercent"
  | "profit"
  | "weeklyChange"
  | "monthlyChange"
  | "positionValue";

type SortDirection = "asc" | "desc";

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

function SortChevron({
  active,
  direction,
}: {
  active: boolean;
  direction: SortDirection;
}) {
  if (!active) return null;
  return direction === "asc" ? (
    <ChevronUpIcon
      className="h-3 w-3 shrink-0 text-[#5b49ce] stroke-[2.5]"
      aria-hidden="true"
    />
  ) : (
    <ChevronDownIcon
      className="h-3 w-3 shrink-0 text-[#5b49ce] stroke-[2.5]"
      aria-hidden="true"
    />
  );
}

export function StockTableView({ stocksData, codes, colored }: Props) {
  const [sortKey, setSortKey] = useState<SortKey>("default");
  const [sortDir, setSortDir] = useState<SortDirection>("desc");

  const handleSort = (key: SortKey) => {
    if (sortKey !== key) {
      setSortKey(key);
      setSortDir("desc");
    } else if (sortDir === "desc") {
      setSortDir("asc");
    } else {
      setSortKey("default");
    }
  };

  // 计算总持仓金额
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

  const rows = useMemo(() => {
    const paired = stocksData.map((stock, index) => ({
      stock,
      code: codes[index]?.code ?? String(index),
      index,
    }));

    if (sortKey === "default") return paired;

    const factor = sortDir === "asc" ? 1 : -1;
    return [...paired].sort((a, b) => {
      if (!a.stock && !b.stock) return 0;
      if (!a.stock) return 1;
      if (!b.stock) return -1;

      const getValue = (s: StockHqData): number => {
        switch (sortKey) {
          case "price":
            return s.price || 0;
          case "changePercent":
            return parseNum(s.changePercent);
          case "profit":
            return s.profit ? parseNum(s.profit) : Number.NEGATIVE_INFINITY;
          case "weeklyChange":
            return s.weeklyChange
              ? parseNum(s.weeklyChange)
              : Number.NEGATIVE_INFINITY;
          case "monthlyChange":
            return s.monthlyChange
              ? parseNum(s.monthlyChange)
              : Number.NEGATIVE_INFINITY;
          case "positionValue":
            return s.positionValue ? parseNum(s.positionValue) : -1;
          default:
            return 0;
        }
      };

      const va = getValue(a.stock);
      const vb = getValue(b.stock);
      if (va === vb) return a.index - b.index;
      return (va - vb) * factor;
    });
  }, [stocksData, codes, sortKey, sortDir]);

  const quoteClass = (value: string | undefined) => {
    if (!value) return "text-slate-400";
    const num = Number.parseFloat(value);
    if (Number.isNaN(num) || num === 0) return "text-slate-500";
    if (!colored) return num < 0 ? "text-slate-500" : "text-slate-900";
    return num > 0 ? "text-rose-600" : "text-emerald-600";
  };

  const sortBtnClass = (key: SortKey) =>
    `inline-flex items-center justify-end gap-0.5 whitespace-nowrap font-semibold transition-colors hover:text-slate-900 ${
      sortKey === key ? "text-[#5b49ce]" : "text-slate-600"
    }`;

  return (
    <div className="overflow-hidden rounded-2xl border border-slate-200/85 bg-white shadow-xs">
      <div className="overflow-x-auto">
        <table className="min-w-full border-collapse text-sm">
          <thead>
            <tr className="border-b border-slate-200/80 bg-[#f5f4fb] text-xs font-semibold text-slate-600">
              <th className="py-2.5 pr-3 pl-4 text-left whitespace-nowrap">
                名称代码
              </th>
              <th className="px-2.5 py-2.5 text-right whitespace-nowrap">
                <button
                  type="button"
                  onClick={() => handleSort("price")}
                  className={sortBtnClass("price")}
                >
                  <span>当前价</span>
                  <SortChevron active={sortKey === "price"} direction={sortDir} />
                </button>
              </th>
              <th className="px-2.5 py-2.5 text-right whitespace-nowrap">
                <button
                  type="button"
                  onClick={() => handleSort("changePercent")}
                  className={sortBtnClass("changePercent")}
                >
                  <span>涨跌幅</span>
                  <SortChevron
                    active={sortKey === "changePercent"}
                    direction={sortDir}
                  />
                </button>
              </th>
              <th className="px-2.5 py-2.5 text-right whitespace-nowrap">
                涨跌额
              </th>
              <th className="px-2.5 py-2.5 text-right whitespace-nowrap">
                <button
                  type="button"
                  onClick={() => handleSort("profit")}
                  className={sortBtnClass("profit")}
                >
                  <span>今日盈亏</span>
                  <SortChevron active={sortKey === "profit"} direction={sortDir} />
                </button>
              </th>
              <th className="px-2.5 py-2.5 text-right whitespace-nowrap">
                <button
                  type="button"
                  onClick={() => handleSort("weeklyChange")}
                  className={sortBtnClass("weeklyChange")}
                >
                  <span>周同比</span>
                  <SortChevron
                    active={sortKey === "weeklyChange"}
                    direction={sortDir}
                  />
                </button>
              </th>
              <th className="px-2.5 py-2.5 text-right whitespace-nowrap">
                <button
                  type="button"
                  onClick={() => handleSort("monthlyChange")}
                  className={sortBtnClass("monthlyChange")}
                >
                  <span>月同比</span>
                  <SortChevron
                    active={sortKey === "monthlyChange"}
                    direction={sortDir}
                  />
                </button>
              </th>
              <th className="px-2.5 py-2.5 text-right whitespace-nowrap">
                <button
                  type="button"
                  onClick={() => handleSort("positionValue")}
                  className={sortBtnClass("positionValue")}
                >
                  <span>持仓金额</span>
                  <SortChevron
                    active={sortKey === "positionValue"}
                    direction={sortDir}
                  />
                </button>
              </th>
              <th className="px-2.5 py-2.5 text-right whitespace-nowrap">
                持仓(股)
              </th>
              <th className="px-2.5 py-2.5 text-right whitespace-nowrap">
                持仓比例
              </th>
              <th className="px-2.5 py-2.5 text-right whitespace-nowrap">
                最高
              </th>
              <th className="px-2.5 py-2.5 text-right whitespace-nowrap">
                最低
              </th>
              <th className="py-2.5 pr-4 pl-2.5 text-left whitespace-nowrap">
                时间
              </th>
              {/* 吸收剩余宽度，让数据列保持紧凑 */}
              <th aria-hidden className="w-full p-0" />
            </tr>
          </thead>
          <tbody className="divide-y divide-slate-100">
            {rows.map(({ stock, code }) =>
              stock ? (
                <tr
                  key={code}
                  className={`group transition-colors duration-100 hover:bg-[rgba(116,99,228,0.06)] ${
                    !colored && parseFloat(stock.changePercent) < 0
                      ? "bg-slate-50/75"
                      : ""
                  }`}
                >
                  <td className="py-2.5 pr-3 pl-4 whitespace-nowrap">
                    <a
                      className="hidden items-baseline gap-1.5 sm:inline-flex"
                      target="_blank"
                      href={stock.url}
                      rel="noreferrer"
                    >
                      <span className="font-semibold text-slate-900 transition-colors group-hover:text-[#5b49ce]">
                        {stock.name}
                      </span>
                      <span className="font-mono text-xs text-slate-400">
                        ({stock.market}
                        {stock.code})
                      </span>
                    </a>
                    <a
                      className="inline-block font-semibold text-slate-900 sm:hidden"
                      href={stock.wapHref}
                      target="_blank"
                      rel="noreferrer"
                    >
                      {stock.name}
                    </a>
                  </td>
                  <td
                    className={`px-2.5 py-2.5 text-right font-semibold tabular-nums whitespace-nowrap ${quoteClass(
                      stock.changePercent,
                    )}`}
                  >
                    {stock.price === 0 ? "-" : stock.priceFormatted}
                  </td>
                  <td
                    className={`px-2.5 py-2.5 text-right font-semibold tabular-nums whitespace-nowrap ${quoteClass(
                      stock.changePercent,
                    )}`}
                  >
                    {stock.price === 0
                      ? "-"
                      : formatSignedStr(stock.changePercent, "%")}
                  </td>
                  <td
                    className={`px-2.5 py-2.5 text-right font-semibold tabular-nums whitespace-nowrap ${quoteClass(
                      stock.changePercent,
                    )}`}
                  >
                    {stock.price === 0
                      ? "-"
                      : formatSignedStr(stock.priceChange)}
                  </td>
                  <td
                    className={`px-2.5 py-2.5 text-right font-semibold tabular-nums whitespace-nowrap ${
                      stock.profit
                        ? quoteClass(stock.profit)
                        : "text-slate-300"
                    }`}
                  >
                    {formatSignedMoney(stock.profit)}
                  </td>
                  <td
                    className={`px-2.5 py-2.5 text-right font-medium tabular-nums whitespace-nowrap ${quoteClass(
                      stock.weeklyChange,
                    )}`}
                  >
                    {stock.weeklyChange
                      ? formatSignedStr(stock.weeklyChange, "%")
                      : "-"}
                  </td>
                  <td
                    className={`px-2.5 py-2.5 text-right font-medium tabular-nums whitespace-nowrap ${quoteClass(
                      stock.monthlyChange,
                    )}`}
                  >
                    {stock.monthlyChange
                      ? formatSignedStr(stock.monthlyChange, "%")
                      : "-"}
                  </td>
                  <td className="px-2.5 py-2.5 text-right tabular-nums text-slate-700 whitespace-nowrap">
                    {stock.positionValue
                      ? Math.floor(
                          parseFloat(stock.positionValue),
                        ).toLocaleString("zh-CN")
                      : <span className="text-slate-300">-</span>}
                  </td>
                  <td className="px-2.5 py-2.5 text-right tabular-nums text-slate-600 whitespace-nowrap">
                    {stock.count
                      ? stock.count.toLocaleString("zh-CN")
                      : <span className="text-slate-300">-</span>}
                  </td>
                  <td className="px-2.5 py-2.5 text-right tabular-nums text-slate-600 whitespace-nowrap">
                    {stock.positionValue && totalPositionValue > 0 ? (
                      `${(
                        (parseFloat(stock.positionValue) / totalPositionValue) *
                        100
                      ).toFixed(2)}%`
                    ) : (
                      <span className="text-slate-300">-</span>
                    )}
                  </td>
                  <td className="px-2.5 py-2.5 text-right tabular-nums text-slate-600 whitespace-nowrap">
                    {stock.high || "-"}
                  </td>
                  <td className="px-2.5 py-2.5 text-right tabular-nums text-slate-600 whitespace-nowrap">
                    {stock.low || "-"}
                  </td>
                  <td className="py-2.5 pr-4 pl-2.5 font-mono text-xs tabular-nums text-slate-400 whitespace-nowrap">
                    {stock.date} {stock.time}
                  </td>
                  <td aria-hidden className="p-0" />
                </tr>
              ) : (
                <tr key={code} className="bg-slate-50/40">
                  <td className="py-2.5 pr-3 pl-4 font-mono text-xs text-slate-500">
                    {code}
                  </td>
                  <td
                    colSpan={13}
                    className="px-2.5 py-2.5 text-center text-xs text-slate-400"
                  >
                    无数据
                  </td>
                </tr>
              ),
            )}
          </tbody>
        </table>
      </div>
    </div>
  );
}
