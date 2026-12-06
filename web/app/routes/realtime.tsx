import {
  data,
  redirect,
  useLoaderData,
  useSearchParams,
  useNavigate,
} from "react-router";
import type { MetaFunction } from "react-router";
import {
  ArrowPathIcon,
  ExclamationTriangleIcon,
  EyeSlashIcon,
  PauseIcon,
  PlayIcon,
  SwatchIcon,
} from "@heroicons/react/24/outline";
import { SiteHeader } from "~/components/SiteHeader";
import { ScrollToTopButton } from "~/components/ScrollToTopButton";
import { StockTableView } from "~/components/realtime/StockTableView";
import { StockCardView } from "~/components/realtime/StockCardView";
import { StatsDisplay } from "~/components/realtime/StatsDisplay";
import type { Route } from "./+types";
import { getSession } from "~/lib/sessions.server";
import { useCallback, useEffect, useRef, useState } from "react";
import { loadData, type UserStockData } from "~/lib/loader.server";
import { useToast } from "~/components/ui/toaster";

const INTERVAL_IN_MILLISECONDS = 3000; // 3秒

export const meta: MetaFunction = () => {
  return [
    { title: "数据" },
    { name: "description", content: "实时监控股票数据，获取最新行情变化。" },
  ];
};

export async function loader({ request }: Route.LoaderArgs) {
  const session = await getSession(request.headers.get("Cookie"));

  if (!session.has("userId")) {
    return redirect("/login?callback=/realtime");
  }
  const userId = session.get("userId");
  const userStockData = await loadData(userId);
  return data({ ...userStockData, userId: userId });
}

// 创建接收UserStockData参数的组件
export interface RealtimeProps {
  data: UserStockData;
  colored?: boolean;
  error?: string;
  autoRefresh?: boolean;
  refreshing?: boolean;
  onToggleAutoRefresh?: () => void;
  onManualRefresh?: () => void;
  onToggleColored?: () => void;
}

export function RealtimeComponent({
  data,
  colored = true,
  error = "",
  autoRefresh = true,
  refreshing = false,
  onToggleAutoRefresh,
  onManualRefresh,
  onToggleColored,
}: RealtimeProps) {
  const { stockCells, allStocksData, statsData } = data;
  const navigate = useNavigate();

  const handleNavigateToStockManager = () => {
    navigate("/stock-manager", {
      state: {
        stockData: allStocksData.filter(Boolean),
      },
    });
  };

  return (
    <div className="min-h-screen bg-[#f7f8fb]">
      <SiteHeader />
      <main className="w-full px-4 py-3.5">
        {/* 紧凑单行顶栏：左侧统计指标，右侧精简操作 */}
        <div className="flex flex-col gap-2.5 lg:flex-row lg:items-center lg:justify-between">
          <div className="min-w-0">
            <StatsDisplay stats={statsData} colored={colored} />
          </div>

          <div className="flex shrink-0 flex-wrap items-center gap-1.5 self-start lg:self-auto">
            {onToggleAutoRefresh && (
              <button
                type="button"
                onClick={onToggleAutoRefresh}
                className="inline-flex h-8 items-center gap-1 rounded-lg border border-slate-200 bg-white px-2.5 text-xs font-medium text-slate-600 shadow-2xs transition-colors hover:border-slate-300 hover:bg-slate-50 hover:text-slate-900"
                title={autoRefresh ? "每 3 秒自动刷新中，点击暂停" : "已暂停自动刷新，点击继续"}
              >
                <span
                  className={`h-1.5 w-1.5 rounded-full ${
                    autoRefresh
                      ? "animate-pulse bg-emerald-500"
                      : "bg-slate-400"
                  }`}
                />
                {autoRefresh ? (
                  <PauseIcon className="h-3.5 w-3.5" aria-hidden="true" />
                ) : (
                  <PlayIcon className="h-3.5 w-3.5" aria-hidden="true" />
                )}
              </button>
            )}

            {onManualRefresh && (
              <button
                type="button"
                onClick={onManualRefresh}
                disabled={refreshing}
                className="grid h-8 w-8 place-items-center rounded-lg border border-slate-200 bg-white text-slate-600 shadow-2xs transition-colors hover:border-slate-300 hover:bg-slate-50 hover:text-slate-900 disabled:opacity-60"
                title="立即刷新"
                aria-label="立即刷新"
              >
                <ArrowPathIcon
                  className={`h-3.5 w-3.5 ${refreshing ? "animate-spin text-[#5b49ce]" : ""}`}
                  aria-hidden="true"
                />
              </button>
            )}

            {onToggleColored && (
              <button
                type="button"
                onClick={onToggleColored}
                className={`inline-flex h-8 items-center gap-1 rounded-lg border px-2.5 text-xs font-medium shadow-2xs transition-colors ${
                  !colored
                    ? "border-[#d4ccfa] bg-[#f5f3ff] text-[#4c3bb8]"
                    : "border-slate-200 bg-white text-slate-600 hover:border-slate-300 hover:bg-slate-50 hover:text-slate-900"
                }`}
                title={colored ? "切换低调无色模式" : "恢复彩色显示"}
              >
                {colored ? (
                  <>
                    <EyeSlashIcon className="h-3.5 w-3.5" aria-hidden="true" />
                    <span>低调</span>
                  </>
                ) : (
                  <>
                    <SwatchIcon className="h-3.5 w-3.5" aria-hidden="true" />
                    <span>彩色</span>
                  </>
                )}
              </button>
            )}

            <button
              type="button"
              onClick={handleNavigateToStockManager}
              className="inline-flex h-8 items-center justify-center rounded-lg bg-[#5b49ce] px-3.5 text-sm font-medium text-white shadow-2xs transition-colors hover:bg-[#4c3bb8]"
            >
              设置股票
            </button>
          </div>
        </div>

        {/* 主表格 / 移动端卡片 */}
        <div className="mt-3">
          {error ? (
            <div className="rounded-2xl border border-rose-200 bg-rose-50/70 p-6 text-center shadow-xs">
              <div className="mx-auto mb-2 grid h-10 w-10 place-items-center rounded-xl bg-rose-100 text-rose-600">
                <ExclamationTriangleIcon className="h-5 w-5" aria-hidden="true" />
              </div>
              <h2 className="text-base font-semibold text-rose-800">{error}</h2>
              <p className="mt-1 text-sm text-rose-600/90">
                请检查网络连接或稍后再试。
              </p>
            </div>
          ) : stockCells.length === 0 ? (
            <div className="rounded-2xl border border-slate-200/85 bg-white p-6 shadow-xs">
              <h2 className="mb-1.5 text-lg font-semibold text-slate-900">
                未找到股票数据
              </h2>
              <p className="text-sm text-slate-500">
                请点击右上角的「设置股票」按钮进入股票管理页面添加您的股票。
              </p>
            </div>
          ) : (
            <>
              <div className="md:hidden">
                <StockCardView
                  stocksData={allStocksData}
                  codes={stockCells}
                  colored={colored}
                />
              </div>
              <div className="hidden md:block">
                <StockTableView
                  stocksData={allStocksData}
                  codes={stockCells}
                  colored={colored}
                />
              </div>
            </>
          )}
        </div>

        <ScrollToTopButton />
      </main>
    </div>
  );
}

// 客户端渲染的主组件
export default function RealtimePage() {
  const initialData: UserStockData = useLoaderData();
  const [userStockData, setUserStockData] = useState(initialData);
  const [autoRefresh, setAutoRefresh] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const lastErrorToastAtRef = useRef(0);
  const { addToast } = useToast();
  const [searchParams, setSearchParams] = useSearchParams();
  const colored = searchParams.get("colored") !== "false";

  useEffect(() => {
    setUserStockData(initialData);
  }, [initialData]);

  // 获取数据的函数
  const fetchData = useCallback(async () => {
    setRefreshing(true);
    try {
      const response = await fetch("/data");
      if (!response.ok) {
        throw new Error(`请求失败: ${response.status}`);
      }

      const newData: UserStockData = await response.json();
      setUserStockData(newData);
    } catch (err) {
      console.error("获取数据失败:", err);
      const now = Date.now();
      if (now - lastErrorToastAtRef.current > 10_000) {
        lastErrorToastAtRef.current = now;
        addToast({
          title: "行情刷新失败",
          description:
            err instanceof Error ? err.message : "请检查网络连接或稍后再试",
          type: "error",
        });
      }
    } finally {
      setRefreshing(false);
    }
  }, [addToast]);

  // 自动刷新逻辑
  useEffect(() => {
    if (!autoRefresh) return;
    const intervalId = window.setInterval(() => {
      void fetchData();
    }, INTERVAL_IN_MILLISECONDS);

    return () => {
      window.clearInterval(intervalId);
    };
  }, [autoRefresh, fetchData]);

  const handleToggleColored = () => {
    const nextParams = new URLSearchParams(searchParams);
    if (colored) {
      nextParams.set("colored", "false");
    } else {
      nextParams.delete("colored");
    }
    setSearchParams(nextParams, { replace: true });
  };

  return (
    <RealtimeComponent
      data={userStockData}
      colored={colored}
      autoRefresh={autoRefresh}
      refreshing={refreshing}
      onToggleAutoRefresh={() => setAutoRefresh((prev) => !prev)}
      onManualRefresh={() => void fetchData()}
      onToggleColored={handleToggleColored}
    />
  );
}
