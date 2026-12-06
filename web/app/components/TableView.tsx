import { useMemo, useState } from "react";
import {
  ChevronDownIcon,
  ChevronUpIcon,
} from "@heroicons/react/24/outline";
import type { StockData } from "../types/stock";
import { formatVolume } from "./utils";

interface TableViewProps {
  data: StockData[];
  onSectorClick?: (sector: string) => void;
}

type SortKey =
  | "default"
  | "day_change"
  | "price_change_rate"
  | "turnover_rate"
  | "float_market_capitalization"
  | "trading_volume"
  | "calc_time";

type SortDirection = "asc" | "desc";

function formatSignedNumber(
  value: number | undefined | null,
  decimals?: number,
): string {
  if (typeof value !== "number" || Number.isNaN(value)) return "--";
  const formatted =
    decimals !== undefined ? value.toFixed(decimals) : String(value);
  return value > 0 ? `+${formatted}` : formatted;
}

function formatFloatCap(cap?: number): string {
  if (typeof cap !== "number" || Number.isNaN(cap) || cap <= 0) return "--";
  return `${(cap / 100000000).toFixed(2)}亿`;
}

function changeTextClass(value: number | undefined | null): string {
  if (typeof value !== "number" || Number.isNaN(value) || value === 0) {
    return "text-slate-500";
  }
  return value > 0 ? "text-rose-600" : "text-emerald-600";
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

const MOBILE_SORT_OPTIONS: { value: SortKey; label: string }[] = [
  { value: "default", label: "默认顺序" },
  { value: "price_change_rate", label: "按涨跌幅" },
  { value: "day_change", label: "按 24小时变化" },
  { value: "turnover_rate", label: "按换手率" },
  { value: "float_market_capitalization", label: "按流通市值" },
  { value: "trading_volume", label: "按成交量" },
];

export function TableView({ data, onSectorClick }: TableViewProps) {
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

  const sortedData = useMemo(() => {
    if (sortKey === "default") return data;
    const factor = sortDir === "asc" ? 1 : -1;
    return [...data].sort((a, b) => {
      if (sortKey === "calc_time") {
        return (a.calc_time || "").localeCompare(b.calc_time || "") * factor;
      }
      const getNumeric = (item: StockData): number => {
        switch (sortKey) {
          case "day_change":
            return Number(item.day_change) || 0;
          case "price_change_rate":
            return Number(item.realtime_data?.price_change_rate) || 0;
          case "turnover_rate":
            return Number(item.realtime_data?.turnover_rate) || 0;
          case "float_market_capitalization":
            return Number(item.realtime_data?.float_market_capitalization) || 0;
          case "trading_volume":
            return Number(item.realtime_data?.trading_volume) || 0;
          default:
            return 0;
        }
      };
      return (getNumeric(a) - getNumeric(b)) * factor;
    });
  }, [data, sortKey, sortDir]);

  const sortBtnClass = (key: SortKey, alignRight = true) =>
    `inline-flex items-center gap-0.5 whitespace-nowrap font-semibold transition-colors hover:text-slate-900 ${
      alignRight ? "justify-end" : "justify-start"
    } ${sortKey === key ? "text-[#5b49ce]" : "text-slate-600"}`;

  return (
    <>
      {/* 移动端紧凑卡片视图 */}
      <div className="space-y-2.5 md:hidden">
        <div className="flex items-center justify-between gap-2 px-0.5">
          <span className="text-xs text-slate-500">
            共 <span className="tabular-nums text-slate-700">{sortedData.length}</span>{" "}
            条
          </span>
          <div className="flex items-center gap-1.5">
            <select
              aria-label="排序方式"
              value={sortKey}
              onChange={(e) => {
                const next = e.target.value as SortKey;
                setSortKey(next);
                setSortDir("desc");
              }}
              className="h-8 rounded-lg border border-slate-200 bg-white px-2.5 text-xs font-medium text-slate-700 shadow-2xs focus:border-[#5b49ce] focus:outline-none"
            >
              {MOBILE_SORT_OPTIONS.map((opt) => (
                <option key={opt.value} value={opt.value}>
                  {opt.label}
                </option>
              ))}
            </select>
            {sortKey !== "default" && (
              <button
                type="button"
                onClick={() => setSortDir((d) => (d === "desc" ? "asc" : "desc"))}
                className="inline-flex h-8 items-center rounded-lg border border-slate-200 bg-white px-2 text-xs font-medium text-[#5b49ce] shadow-2xs"
              >
                {sortDir === "desc" ? "降序" : "升序"}
              </button>
            )}
          </div>
        </div>

        {sortedData.map((item, index) => {
          const marketLower = (item.market || "").toLowerCase();
          const rate = item.realtime_data?.price_change_rate;
          const dayChange = Number(item.day_change);
          const sector = item.realtime_data?.bankuai;

          return (
            <article
              key={`${item.market}-${item.code}-${item.calc_time}-${index}`}
              className="rounded-2xl border border-slate-200/85 bg-white p-3.5 shadow-xs"
            >
              <div className="flex items-baseline justify-between gap-2">
                <div className="min-w-0">
                  <a
                    href={`https://wap.eastmoney.com/quote/stock/${
                      marketLower === "sz" ? "0" : "1"
                    }.${item.code}.html`}
                    target="_blank"
                    rel="noreferrer"
                    className="inline-flex items-baseline gap-1.5 text-sm font-bold text-slate-900 hover:text-[#5b49ce]"
                  >
                    <span className="font-mono text-xs font-medium text-slate-500">
                      {item.code}
                    </span>
                    <span className="truncate">{item.name}</span>
                  </a>
                  {sector && (
                    <button
                      type="button"
                      onClick={() => onSectorClick?.(sector)}
                      className="ml-2 text-xs text-slate-500 hover:text-[#5b49ce]"
                    >
                      {sector}
                    </button>
                  )}
                </div>
                <div className="flex shrink-0 items-baseline gap-2 tabular-nums">
                  <span
                    className={`text-xs font-medium ${changeTextClass(
                      dayChange,
                    )}`}
                  >
                    24h {formatSignedNumber(dayChange)}
                  </span>
                  <span
                    className={`text-sm font-bold ${changeTextClass(rate)}`}
                  >
                    {typeof rate === "number"
                      ? `${formatSignedNumber(rate, 2)}%`
                      : "--"}
                  </span>
                </div>
              </div>

              <div className="mt-2 flex flex-wrap items-center gap-x-4 gap-y-1 text-xs tabular-nums text-slate-500">
                <span>
                  换手{" "}
                  <span className="text-slate-700">
                    {typeof item.realtime_data?.turnover_rate === "number"
                      ? `${item.realtime_data.turnover_rate}%`
                      : "--"}
                  </span>
                </span>
                <span>
                  流通{" "}
                  <span className="text-slate-700">
                    {formatFloatCap(
                      item.realtime_data?.float_market_capitalization,
                    )}
                  </span>
                </span>
                <span>
                  成交{" "}
                  <span className="text-slate-700">
                    {formatVolume(item.realtime_data?.trading_volume)}
                  </span>
                </span>
              </div>

              {item.today_posts && item.today_posts.length > 0 && (
                <ol className="mt-2 list-decimal space-y-1 border-t border-slate-100 pt-2 pl-4 text-xs leading-5 text-slate-600 marker:text-slate-400">
                  {item.today_posts.map((post) => (
                    <li key={`${post.stockbar_code},${post.post_id}`}>
                      <a
                        href={`https://mguba.eastmoney.com/mguba/article/0/${post.post_id}`}
                        target="_blank"
                        rel="noreferrer"
                        className="text-[#5b49ce] hover:underline"
                      >
                        {post.post_title}
                      </a>
                    </li>
                  ))}
                </ol>
              )}

              <div className="mt-2 text-right font-mono text-[11px] tabular-nums text-slate-400">
                {item.calc_time}
              </div>
            </article>
          );
        })}
      </div>

      {/* 桌面端紧凑表格视图（延续原版列结构与高密度视觉） */}
      <div className="hidden overflow-hidden rounded-2xl border border-slate-200/85 bg-white shadow-xs md:block">
        <div className="overflow-x-auto">
          <table className="min-w-full border-collapse text-sm">
            <thead>
              <tr className="border-b border-slate-200/80 bg-[#f5f4fb] text-left text-xs font-semibold text-slate-600">
                <th className="px-4 py-2.5 whitespace-nowrap">股票</th>
                <th className="min-w-[100px] px-3 py-2.5 whitespace-nowrap">
                  板块
                </th>
                <th className="px-3 py-2.5 text-right whitespace-nowrap">
                  <button
                    type="button"
                    onClick={() => handleSort("day_change")}
                    className={sortBtnClass("day_change")}
                  >
                    <span>24小时变化</span>
                    <SortChevron
                      active={sortKey === "day_change"}
                      direction={sortDir}
                    />
                  </button>
                </th>
                <th className="px-4 py-2.5">相关帖子</th>
                <th className="px-3 py-2.5 text-right whitespace-nowrap">
                  <button
                    type="button"
                    onClick={() => handleSort("price_change_rate")}
                    className={sortBtnClass("price_change_rate")}
                  >
                    <span>涨跌幅</span>
                    <SortChevron
                      active={sortKey === "price_change_rate"}
                      direction={sortDir}
                    />
                  </button>
                </th>
                <th className="px-3 py-2.5 text-right whitespace-nowrap">
                  <button
                    type="button"
                    onClick={() => handleSort("turnover_rate")}
                    className={sortBtnClass("turnover_rate")}
                  >
                    <span>换手率</span>
                    <SortChevron
                      active={sortKey === "turnover_rate"}
                      direction={sortDir}
                    />
                  </button>
                </th>
                <th className="px-3 py-2.5 text-right whitespace-nowrap">
                  <button
                    type="button"
                    onClick={() => handleSort("float_market_capitalization")}
                    className={sortBtnClass("float_market_capitalization")}
                  >
                    <span>流通市值</span>
                    <SortChevron
                      active={sortKey === "float_market_capitalization"}
                      direction={sortDir}
                    />
                  </button>
                </th>
                <th className="px-3 py-2.5 text-right whitespace-nowrap">
                  <button
                    type="button"
                    onClick={() => handleSort("trading_volume")}
                    className={sortBtnClass("trading_volume")}
                  >
                    <span>成交量</span>
                    <SortChevron
                      active={sortKey === "trading_volume"}
                      direction={sortDir}
                    />
                  </button>
                </th>
                <th className="px-4 py-2.5 whitespace-nowrap">
                  <button
                    type="button"
                    onClick={() => handleSort("calc_time")}
                    className={sortBtnClass("calc_time", false)}
                  >
                    <span>计算时间</span>
                    <SortChevron
                      active={sortKey === "calc_time"}
                      direction={sortDir}
                    />
                  </button>
                </th>
              </tr>
            </thead>
            <tbody className="divide-y divide-slate-100">
              {sortedData.map((item, index) => {
                const marketLower = (item.market || "").toLowerCase();
                const rate = item.realtime_data?.price_change_rate;
                const dayChange = Number(item.day_change);
                const sector = item.realtime_data?.bankuai;

                return (
                  <tr
                    key={`${item.market}-${item.code}-${item.calc_time}-${index}`}
                    className="group align-top transition-colors hover:bg-[rgba(116,99,228,0.05)]"
                  >
                    <td className="px-4 py-3 whitespace-nowrap">
                      <a
                        target="_blank"
                        href={`https://quote.eastmoney.com/concept/${marketLower}${item.code}.html`}
                        rel="noreferrer"
                        className="inline-flex items-baseline gap-1.5 font-semibold text-slate-900 transition-colors group-hover:text-[#5b49ce]"
                      >
                        <span className="font-mono text-xs font-medium text-slate-500">
                          {item.code}
                        </span>
                        <span>{item.name}</span>
                      </a>
                    </td>
                    <td className="px-3 py-3 text-slate-700 whitespace-nowrap">
                      {sector ? (
                        <button
                          type="button"
                          onClick={() => onSectorClick?.(sector)}
                          title={`按「${sector}」筛选`}
                          className="text-left transition-colors hover:text-[#5b49ce] hover:underline hover:underline-offset-2"
                        >
                          {sector}
                        </button>
                      ) : (
                        <span className="text-slate-300">--</span>
                      )}
                    </td>
                    <td className="px-3 py-3 text-right whitespace-nowrap">
                      <span
                        className={`font-semibold tabular-nums ${changeTextClass(
                          dayChange,
                        )}`}
                      >
                        {formatSignedNumber(dayChange)}
                      </span>
                    </td>
                    <td className="px-4 py-3">
                      {item.today_posts && item.today_posts.length > 0 ? (
                        <ol className="list-decimal space-y-0.5 pl-4 text-[13px] leading-5 marker:text-slate-400">
                          {item.today_posts.map((post) => (
                            <li
                              key={`${post.stockbar_code},${post.post_id}`}
                            >
                              <a
                                target="_blank"
                                href={`https://guba.eastmoney.com/news,${post.stockbar_code},${post.post_id}.html`}
                                rel="noreferrer"
                                className="text-[#5b49ce] transition-colors hover:text-[#4332b0] hover:underline hover:underline-offset-2"
                              >
                                {post.post_title}
                              </a>
                            </li>
                          ))}
                        </ol>
                      ) : (
                        <span className="text-xs text-slate-400">-</span>
                      )}
                    </td>
                    <td className="px-3 py-3 text-right whitespace-nowrap">
                      <span
                        className={`font-semibold tabular-nums ${changeTextClass(
                          rate,
                        )}`}
                      >
                        {typeof rate === "number"
                          ? `${formatSignedNumber(rate, 2)}%`
                          : "--"}
                      </span>
                    </td>
                    <td className="px-3 py-3 text-right tabular-nums text-slate-700 whitespace-nowrap">
                      {typeof item.realtime_data?.turnover_rate === "number"
                        ? `${item.realtime_data.turnover_rate}%`
                        : "--"}
                    </td>
                    <td className="px-3 py-3 text-right tabular-nums text-slate-700 whitespace-nowrap">
                      {formatFloatCap(
                        item.realtime_data?.float_market_capitalization,
                      )}
                    </td>
                    <td className="px-3 py-3 text-right tabular-nums text-slate-700 whitespace-nowrap">
                      {formatVolume(item.realtime_data?.trading_volume)}
                    </td>
                    <td className="px-4 py-3 font-mono text-xs tabular-nums text-slate-500 whitespace-nowrap">
                      {item.calc_time}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      </div>
    </>
  );
}
