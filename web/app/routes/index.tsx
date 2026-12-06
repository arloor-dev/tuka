import { useLoaderData, useNavigation } from "react-router";
import { useEffect, useMemo, useState } from "react";
import type { MetaFunction } from "react-router";
import {
  MagnifyingGlassIcon,
  XMarkIcon,
} from "@heroicons/react/24/outline";
import { MyDatePicker } from "../components/DatePicker";
import { Panel } from "../components/Panel";
import { SiteHeader } from "../components/SiteHeader";
import { DistinctControl } from "../components/DistinctControl";
import type { Route } from "./+types";
import type { ApiResponse, StockData } from "../types/stock";
import { getStockRankData } from "../lib/stock-rank.server";

export const meta: MetaFunction = () => {
  return [{ title: "人气股票" }];
};

export async function loader({ request }: Route.LoaderArgs) {
  const url = new URL(request.url);
  const from = url.searchParams.get("date");
  const to = url.searchParams.get("date");
  const distinctCodeParam = url.searchParams.get("distinctCode");

  // 获取今天的开始时间
  const todayStart = new Date();
  // 将todayStart减去8小时，因为早上8点才有今天的数据，在8点前需要看昨天的数据
  todayStart.setHours(todayStart.getHours() - 8);
  // 置为00:00:00
  todayStart.setHours(0, 0, 0, 0);

  // 显式转换为bool类型
  let distinctCode = true;
  if (distinctCodeParam === "false") {
    distinctCode = false;
  }

  const dateRange = {
    from: from ? new Date(from) : todayStart,
    to: to ? new Date(to) : from ? new Date(from) : todayStart,
  };

  if (dateRange.from && dateRange.to) {
    try {
      const end = new Date(dateRange.to);
      end.setHours(23, 59, 59, 999);

      // 直接查询数据库而不是HTTP请求
      const res: ApiResponse = await getStockRankData(
        dateRange.from,
        end,
        distinctCode,
      );

      if (res.code !== 200) {
        return {
          data: [],
          error: res.message || "获取数据失败",
          loading: false,
        };
      } else {
        return {
          data: res.data,
          error: null,
          loading: false,
        };
      }
    } catch (err) {
      console.error("Stock rank loader error:", err);
      return {
        data: [],
        error: "获取数据失败，请稍后再试",
        loading: false,
      };
    }
  }

  return {
    data: [],
    error: null,
    loading: false,
  };
}

const SEARCH_DEBOUNCE_MS = 250;

// 股票面板页面
export default function StockPanel() {
  const loaderData = useLoaderData<typeof loader>();
  const navigation = useNavigation();
  const isNavigating = navigation.state === "loading";

  const [searchText, setSearchText] = useState("");
  const [query, setQuery] = useState("");

  // 防抖：停止输入后应用过滤
  useEffect(() => {
    const timer = window.setTimeout(() => {
      setQuery(searchText.trim().toLowerCase());
    }, SEARCH_DEBOUNCE_MS);
    return () => clearTimeout(timer);
  }, [searchText]);

  const filteredData = useMemo(() => {
    if (!query) return loaderData.data;
    return loaderData.data.filter(
      (item: StockData) =>
        item.code.toLowerCase().includes(query) ||
        item.name.toLowerCase().includes(query) ||
        (item.realtime_data?.bankuai || "").toLowerCase().includes(query),
    );
  }, [loaderData.data, query]);

  const applySectorFilter = (sector: string) => {
    const normalized = sector.trim();
    if (searchText.trim().toLowerCase() === normalized.toLowerCase()) {
      setSearchText("");
      setQuery("");
    } else {
      setSearchText(normalized);
      setQuery(normalized.toLowerCase());
    }
  };

  const clearSearch = () => {
    setSearchText("");
    setQuery("");
  };

  return (
    <div className="min-h-screen bg-[#f7f8fb]">
      <SiteHeader />
      <main className="w-full px-4 py-3.5">
        <div className="flex flex-col gap-3 lg:flex-row lg:items-center lg:justify-between">
          <div className="flex flex-wrap items-baseline gap-x-3 gap-y-1">
            <h1 className="text-xl font-bold tracking-tight text-slate-900">
              人气股票
            </h1>
            <p className="text-sm text-slate-500">
              股吧人气榜与相关热帖，可按日期回看。
            </p>
            {loaderData.data.length > 0 && (
              <span className="text-xs font-medium tabular-nums text-slate-400">
                {query
                  ? `已筛选 ${filteredData.length} / ${loaderData.data.length} 条`
                  : `共 ${loaderData.data.length} 条`}
              </span>
            )}
          </div>

          <div className="flex flex-wrap items-center gap-2.5">
            <div className="relative w-full sm:w-56 sm:flex-none">
              <MagnifyingGlassIcon
                className="pointer-events-none absolute top-1/2 left-3 h-4 w-4 -translate-y-1/2 text-slate-400"
                aria-hidden="true"
              />
              <input
                type="text"
                value={searchText}
                onChange={(e) => setSearchText(e.target.value)}
                placeholder="搜索代码 / 名称 / 板块"
                aria-label="搜索股票"
                className="h-9 w-full rounded-xl border border-slate-200 bg-white pr-8 pl-9 text-sm text-slate-900 placeholder:text-slate-400 shadow-2xs transition-all focus:border-[#5b49ce] focus:outline-none focus:ring-2 focus:ring-[#5b49ce]/20"
              />
              {searchText && (
                <button
                  type="button"
                  onClick={clearSearch}
                  aria-label="清空搜索"
                  className="absolute top-1/2 right-2 grid h-5 w-5 -translate-y-1/2 place-items-center rounded-md text-slate-400 transition-colors hover:bg-slate-100 hover:text-slate-600"
                >
                  <XMarkIcon className="h-3.5 w-3.5" aria-hidden="true" />
                </button>
              )}
            </div>
            <MyDatePicker />
            <DistinctControl />
          </div>
        </div>

        <div
          className={`mt-3 transition-opacity duration-150 ${
            isNavigating ? "opacity-60" : "opacity-100"
          }`}
        >
          <Panel
            loaderData={{ ...loaderData, data: filteredData }}
            emptyMessage={
              query ? "没有匹配的股票，换个关键词试试" : undefined
            }
            onClearFilter={query ? clearSearch : undefined}
            onSectorClick={applySectorFilter}
          />
        </div>
      </main>
    </div>
  );
}
