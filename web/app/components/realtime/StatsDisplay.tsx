import type { stockStats } from "./stockUtils";

interface StatsDisplayProps {
  stats: stockStats;
  colored: boolean;
}

function formatNumber(value: string, signed = false): string {
  const num = Number.parseFloat(value);
  if (Number.isNaN(num)) return value || "--";
  const hasDecimal = value.includes(".");
  const abs = Math.abs(num).toLocaleString("zh-CN", {
    minimumFractionDigits: hasDecimal ? 1 : 0,
    maximumFractionDigits: hasDecimal ? 1 : 0,
  });
  if (num < 0) return `-${abs}`;
  if (signed && num > 0) return `+${abs}`;
  return abs;
}

function formatSignedRate(value: string): string {
  const num = Number.parseFloat(value);
  if (Number.isNaN(num)) return "--";
  if (num > 0) return `+${num.toFixed(2)}%`;
  return `${num.toFixed(2)}%`;
}

export function StatsDisplay({ stats, colored }: StatsDisplayProps) {
  const {
    totalProfit,
    totalPositionValue,
    totalProfitRate,
    shRiseCount,
    shFallCount,
    szRiseCount,
    szFallCount,
    bjRiseCount,
    bjFallCount,
  } = stats;

  const profitNum = Number.parseFloat(totalProfit) || 0;
  const totalRiseCount =
    typeof shRiseCount === "number" &&
    typeof szRiseCount === "number" &&
    typeof bjRiseCount === "number"
      ? shRiseCount + szRiseCount + bjRiseCount
      : undefined;
  const totalFallCount =
    typeof shFallCount === "number" &&
    typeof szFallCount === "number" &&
    typeof bjFallCount === "number"
      ? shFallCount + szFallCount + bjFallCount
      : undefined;
  const totalCount =
    typeof totalRiseCount === "number" && typeof totalFallCount === "number"
      ? totalRiseCount + totalFallCount
      : undefined;

  const formatCount = (count?: number) =>
    typeof count === "number" ? count.toString() : "--";
  const formatRatio = (count?: number) =>
    typeof count === "number" && typeof totalCount === "number" && totalCount > 0
      ? `${((count / totalCount) * 100).toFixed(1)}%`
      : "--";
  const risePct =
    typeof totalRiseCount === "number" &&
    typeof totalCount === "number" &&
    totalCount > 0
      ? (totalRiseCount / totalCount) * 100
      : undefined;

  const profitColor = !colored
    ? "text-slate-900"
    : profitNum > 0
      ? "text-rose-600"
      : profitNum < 0
        ? "text-emerald-600"
        : "text-slate-700";

  const marketDetailTitle =
    typeof shRiseCount === "number" &&
    typeof szRiseCount === "number" &&
    typeof bjRiseCount === "number"
      ? `沪 ${shRiseCount}/${shFallCount} · 深 ${szRiseCount}/${szFallCount} · 北 ${bjRiseCount}/${bjFallCount}`
      : undefined;

  return (
    <div className="flex flex-wrap items-center gap-x-5 gap-y-1.5 text-sm">
      <div className="inline-flex items-baseline gap-1">
        <span className="font-medium text-slate-500">今日盈亏</span>
        <span className={`font-bold tabular-nums ${profitColor}`}>
          {formatNumber(totalProfit, true)}
        </span>
      </div>

      <div className="inline-flex items-baseline gap-1">
        <span className="font-medium text-slate-500">今日收益率</span>
        <span className={`font-bold tabular-nums ${profitColor}`}>
          {formatSignedRate(totalProfitRate)}
        </span>
      </div>

      <div className="inline-flex items-baseline gap-1">
        <span className="font-medium text-slate-500">总持仓</span>
        <span className="font-bold tabular-nums text-slate-900">
          {formatNumber(totalPositionValue)}
        </span>
      </div>

      <div
        className="inline-flex flex-wrap items-center gap-1.5"
        title={marketDetailTitle}
      >
        <span className="font-medium text-slate-500">涨跌家数</span>
        <span className="inline-flex items-baseline gap-1.5 font-bold tabular-nums">
          <span>
            <span className={colored ? "text-rose-600" : "text-slate-800"}>
              {formatCount(totalRiseCount)}
            </span>
            <span className="font-semibold text-slate-700">涨</span>
            <span className="text-xs font-medium text-slate-400">
              ({formatRatio(totalRiseCount)})
            </span>
          </span>
          {risePct !== undefined && (
            <span
              className="hidden h-1.5 w-14 overflow-hidden rounded-full bg-slate-200/80 sm:inline-flex"
              aria-hidden="true"
            >
              <span
                className={colored ? "bg-rose-500" : "bg-slate-600"}
                style={{ width: `${risePct}%` }}
              />
              <span
                className={colored ? "bg-emerald-500" : "bg-slate-300"}
                style={{ width: `${100 - risePct}%` }}
              />
            </span>
          )}
          <span>
            <span className={colored ? "text-emerald-600" : "text-slate-500"}>
              {formatCount(totalFallCount)}
            </span>
            <span className="font-semibold text-slate-700">跌</span>
            <span className="text-xs font-medium text-slate-400">
              ({formatRatio(totalFallCount)})
            </span>
          </span>
        </span>
      </div>
    </div>
  );
}
