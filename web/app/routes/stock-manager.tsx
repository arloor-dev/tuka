import {
  data,
  redirect,
  useLoaderData,
  useLocation,
  Form,
  useActionData,
  useNavigation,
  Link,
} from "react-router";
import type { MetaFunction } from "react-router";
import { useState, useEffect, useMemo, useRef } from "react";
import type { DragEvent } from "react";
import type { StockEntry, StockHqData } from "../types/real-time";
import { SiteHeader } from "~/components/SiteHeader";
import { useToast } from "~/components/ui/toaster";
import type { Route } from "./+types";
import { getSession } from "~/lib/sessions.server";
import {
  ArrowLeftIcon,
  Bars3Icon,
  CheckIcon,
  ChevronDownIcon,
  ChevronUpIcon,
  ExclamationTriangleIcon,
  MagnifyingGlassIcon,
  PencilSquareIcon,
  PlusIcon,
  TrashIcon,
} from "@heroicons/react/24/outline";
import { getUserStocks, saveUserStocks } from "~/lib/user-stocks.server";
import { normalizeStockCode } from "~/lib/stock-code";

interface StockCodeSuggestion {
  code: string;
  name: string;
}

interface StockSearchResponse {
  ok: boolean;
  data?: StockCodeSuggestion[];
  message?: string;
}

const STOCK_CODE_SEARCH_DEBOUNCE_MS = 320;
const HAN_CHARACTER_REGEX = /[\u3400-\u9fff]/;

const MARKET_BADGE: Record<string, string> = {
  sh: "bg-rose-50 text-rose-600 ring-rose-200/70",
  sz: "bg-sky-50 text-sky-600 ring-sky-200/70",
  bj: "bg-amber-50 text-amber-700 ring-amber-200/70",
  hk: "bg-purple-50 text-[#5b49ce] ring-purple-200/70",
};

function containsHanCharacter(value: string): boolean {
  return HAN_CHARACTER_REGEX.test(value);
}

function splitMarketCode(fullCode: string): { market: string; number: string } {
  const match = fullCode.match(/^(sh|sz|bj|hk)(.+)$/i);
  if (match) {
    return { market: match[1].toLowerCase(), number: match[2] };
  }
  return { market: "", number: fullCode };
}

export const meta: MetaFunction = () => {
  return [
    { title: "股票列表管理 | Tuka Stock" },
    {
      name: "description",
      content: "管理您的股票列表，添加、编辑、删除和排序股票。",
    },
  ];
};

export async function loader({ request }: Route.LoaderArgs) {
  const session = await getSession(request.headers.get("Cookie"));

  if (!session.has("userId")) {
    return redirect("/login");
  }

  try {
    const stockCells: StockEntry[] = await getUserStocks(
      session.get("userId") as string,
    );

    return data({
      error: session.get("error"),
      userId: session.get("userId"),
      stockCells,
    });
  } catch (err) {
    console.error("加载股票列表失败:", err);
    return data({
      error: err instanceof Error ? err.message : "加载股票列表失败",
    });
  }
}

export async function action({ request }: Route.ActionArgs) {
  const session = await getSession(request.headers.get("Cookie"));

  if (!session.has("userId")) {
    return redirect("/login");
  }

  try {
    const formData = await request.formData();
    const actionType = formData.get("action");

    if (actionType === "save") {
      const stocksData = formData.get("stocks");
      if (!stocksData || typeof stocksData !== "string") {
        throw new Error("无效的股票数据");
      }

      const stocks: StockEntry[] = JSON.parse(stocksData);
      const normalizedStocks = stocks.map((stock) => {
        const normalizedCode = normalizeStockCode(stock.code);
        if (!normalizedCode) {
          throw new Error(`股票代码格式不正确：${stock.code}`);
        }

        return {
          ...stock,
          code: normalizedCode,
        };
      });

      await saveUserStocks(session.get("userId") as string, normalizedStocks);

      return data({ success: true, message: "股票列表已保存" });
    }

    throw new Error("无效的操作");
  } catch (err) {
    console.error("保存股票列表失败:", err);
    return data({
      success: false,
      error: err instanceof Error ? err.message : "保存失败",
    });
  }
}

export default function StockManagerPage() {
  const location = useLocation();
  const navigation = useNavigation();
  const actionData = useActionData<typeof action>();
  const loaderData = useLoaderData();
  const { addToast } = useToast();

  const error = loaderData.error || "";
  const stockCells: StockEntry[] = loaderData.stockCells || [];

  const [entries, setEntries] = useState<StockEntry[]>(stockCells);
  const [newCode, setNewCode] = useState("");
  const [selectedNewCodeName, setSelectedNewCodeName] = useState<string | null>(
    null,
  );
  const [newCount, setNewCount] = useState("");
  const [searchingStockCode, setSearchingStockCode] = useState(false);
  const [stockCodeSuggestions, setStockCodeSuggestions] = useState<
    StockCodeSuggestion[]
  >([]);
  const [stockCodeSearchError, setStockCodeSearchError] = useState<
    string | null
  >(null);
  const [hasSearchedStockCode, setHasSearchedStockCode] = useState(false);
  const [dropdownOpen, setDropdownOpen] = useState(false);
  const [editIndex, setEditIndex] = useState<number | null>(null);
  const [editCount, setEditCount] = useState("");
  const [deleteIndex, setDeleteIndex] = useState<number | null>(null);
  const [sortOrder, setSortOrder] = useState<"asc" | "desc" | null>(null);
  const [draggingIndex, setDraggingIndex] = useState<number | null>(null);
  const [dragOverIndex, setDragOverIndex] = useState<number | null>(null);

  const [stockDetailsMap, setStockDetailsMap] = useState<
    Record<string, StockHqData>
  >({});
  const latestNewCodeRef = useRef(newCode);
  const stockCodeSearchAbortRef = useRef<AbortController | null>(null);
  const searchBoxRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    latestNewCodeRef.current = newCode;
  }, [newCode]);

  useEffect(() => {
    if (location.state && location.state.stockData) {
      const stockData = location.state.stockData as StockHqData[];
      const stockMap: Record<string, StockHqData> = {};
      stockData.forEach((stock) => {
        if (stock && stock.code) {
          stockMap[`${stock.market}${stock.code}`.toLowerCase()] = stock;
        }
      });
      setStockDetailsMap(stockMap);
    }
  }, [location.state]);

  // 点击外部关闭联想列表
  useEffect(() => {
    if (!dropdownOpen) return;
    const handlePointerDown = (event: MouseEvent) => {
      if (
        searchBoxRef.current &&
        !searchBoxRef.current.contains(event.target as Node)
      ) {
        setDropdownOpen(false);
      }
    };
    document.addEventListener("mousedown", handlePointerDown);
    return () => document.removeEventListener("mousedown", handlePointerDown);
  }, [dropdownOpen]);

  // Escape 关闭删除确认框
  useEffect(() => {
    if (deleteIndex === null) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setDeleteIndex(null);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [deleteIndex]);

  const calculatePositionValueNum = (
    code: string,
    count?: number,
  ): number | null => {
    if (!count) return null;
    const stockDetails = stockDetailsMap[code.toLowerCase()];
    if (!stockDetails || stockDetails.price === 0) return null;

    if (stockDetails.positionValue && count === stockDetails.count) {
      const parsed = parseFloat(stockDetails.positionValue);
      return Number.isNaN(parsed) ? null : parsed;
    }

    const isHkStock = code.toLowerCase().startsWith("hk");
    const exchangeRate =
      isHkStock && stockDetails.hkdCnyRate
        ? parseFloat(stockDetails.hkdCnyRate)
        : isHkStock
          ? 0.934
          : 1;

    return stockDetails.price * count * exchangeRate;
  };

  const formatPositionValue = (code: string, count?: number): string => {
    const val = calculatePositionValueNum(code, count);
    if (val === null) return "-";
    return val.toLocaleString("zh-CN", {
      minimumFractionDigits: 2,
      maximumFractionDigits: 2,
    });
  };

  useEffect(() => {
    if (actionData) {
      if (actionData.success) {
        addToast({
          title: "message" in actionData ? actionData.message : "保存成功",
          type: "success",
        });
      } else {
        addToast({
          title: "error" in actionData ? actionData.error : "保存失败",
          type: "error",
        });
      }
    }
  }, [actionData, addToast]);

  useEffect(() => {
    const normalizedQuery = newCode.trim();

    if (stockCodeSearchAbortRef.current) {
      stockCodeSearchAbortRef.current.abort();
      stockCodeSearchAbortRef.current = null;
    }

    if (!normalizedQuery || !containsHanCharacter(normalizedQuery)) {
      setSearchingStockCode(false);
      setStockCodeSuggestions([]);
      setStockCodeSearchError(null);
      setHasSearchedStockCode(false);
      setDropdownOpen(false);
      return;
    }

    setDropdownOpen(true);

    const timer = window.setTimeout(async () => {
      const controller = new AbortController();
      stockCodeSearchAbortRef.current = controller;
      setSearchingStockCode(true);
      setStockCodeSearchError(null);

      try {
        const response = await fetch(
          `/api/stock-search?q=${encodeURIComponent(normalizedQuery)}`,
          {
            signal: controller.signal,
            headers: {
              Accept: "application/json",
            },
          },
        );

        const payload = (await response.json()) as StockSearchResponse;
        if (latestNewCodeRef.current.trim() !== normalizedQuery) {
          return;
        }

        if (!response.ok || !payload.ok) {
          throw new Error(payload.message || "搜索股票失败");
        }

        setStockCodeSuggestions(
          Array.isArray(payload.data) ? payload.data : [],
        );
        setStockCodeSearchError(null);
        setHasSearchedStockCode(true);
      } catch (err) {
        if ((err as { name?: string }).name === "AbortError") {
          return;
        }

        if (latestNewCodeRef.current.trim() !== normalizedQuery) {
          return;
        }

        setStockCodeSuggestions([]);
        setStockCodeSearchError(
          err instanceof Error ? err.message : "搜索股票失败",
        );
        setHasSearchedStockCode(true);
      } finally {
        if (stockCodeSearchAbortRef.current === controller) {
          stockCodeSearchAbortRef.current = null;
        }

        if (latestNewCodeRef.current.trim() === normalizedQuery) {
          setSearchingStockCode(false);
        }
      }
    }, STOCK_CODE_SEARCH_DEBOUNCE_MS);

    return () => {
      clearTimeout(timer);
      if (stockCodeSearchAbortRef.current) {
        stockCodeSearchAbortRef.current.abort();
        stockCodeSearchAbortRef.current = null;
      }
    };
  }, [newCode]);

  const handleSave = () => {
    const form = document.getElementById("saveStocksForm") as HTMLFormElement;
    if (form) {
      const stocksInput = form.querySelector(
        'input[name="stocks"]',
      ) as HTMLInputElement;
      stocksInput.value = JSON.stringify(entries);
      form.requestSubmit();
    }
  };

  const isDuplicateCode = (code: string) =>
    entries.some((entry) => entry.code.toLowerCase() === code.toLowerCase());

  const handleAdd = () => {
    if (searchingStockCode) {
      addToast({ title: "正在搜索股票，请稍候", type: "warning" });
      return;
    }

    const normalizedInput = newCode.trim();
    if (!normalizedInput) return;

    if (containsHanCharacter(normalizedInput)) {
      addToast({ title: "请先从候选列表中选择股票", type: "warning" });
      return;
    }

    const normalizedCode = normalizeStockCode(normalizedInput);
    if (!normalizedCode) {
      addToast({
        title: "股票代码格式不正确",
        description: "例如 000001、600000、00700",
        type: "error",
      });
      return;
    }

    if (isDuplicateCode(normalizedCode)) {
      addToast({ title: "该股票代码已存在", type: "error" });
      return;
    }

    const parsedCount = newCount ? parseInt(newCount, 10) : undefined;
    const newEntry: StockEntry = {
      code: normalizedCode,
      count:
        parsedCount !== undefined && !Number.isNaN(parsedCount) && parsedCount > 0
          ? parsedCount
          : undefined,
    };

    setEntries([...entries, newEntry]);
    setNewCode("");
    setSelectedNewCodeName(null);
    setNewCount("");
    setSearchingStockCode(false);
    setStockCodeSuggestions([]);
    setStockCodeSearchError(null);
    setHasSearchedStockCode(false);
    setDropdownOpen(false);
  };

  const handleNewCodeChange = (value: string) => {
    setNewCode(value);
    setSelectedNewCodeName(null);
    setStockCodeSuggestions([]);
    setStockCodeSearchError(null);
    setHasSearchedStockCode(false);
  };

  const handleSelectStockCodeSuggestion = (suggestion: StockCodeSuggestion) => {
    if (stockCodeSearchAbortRef.current) {
      stockCodeSearchAbortRef.current.abort();
      stockCodeSearchAbortRef.current = null;
    }

    setSearchingStockCode(false);
    setStockCodeSuggestions([]);
    setStockCodeSearchError(null);
    setHasSearchedStockCode(false);
    setDropdownOpen(false);
    setNewCode(suggestion.code);
    setSelectedNewCodeName(suggestion.name);
  };

  const confirmDelete = () => {
    if (deleteIndex === null) return;
    setEntries((prev) => prev.filter((_, i) => i !== deleteIndex));
    if (editIndex === deleteIndex) {
      setEditIndex(null);
      setEditCount("");
    }
    setDeleteIndex(null);
  };

  const handleStartEdit = (index: number, count?: number) => {
    setEditIndex(index);
    setEditCount(count?.toString() || "");
  };

  const handleSaveEdit = (index: number) => {
    const newEntries = [...entries];
    const parsed = editCount ? parseInt(editCount, 10) : undefined;
    newEntries[index] = {
      ...newEntries[index],
      count:
        parsed !== undefined && !Number.isNaN(parsed) && parsed > 0
          ? parsed
          : undefined,
    };

    setEntries(newEntries);
    setEditIndex(null);
    setEditCount("");
  };

  const handleCancelEdit = () => {
    setEditIndex(null);
    setEditCount("");
  };

  const handleMoveUp = (index: number) => {
    if (index === 0) return;
    const newEntries = [...entries];
    [newEntries[index - 1], newEntries[index]] = [
      newEntries[index],
      newEntries[index - 1],
    ];
    setEntries(newEntries);
  };

  const handleMoveDown = (index: number) => {
    if (index === entries.length - 1) return;
    const newEntries = [...entries];
    [newEntries[index], newEntries[index + 1]] = [
      newEntries[index + 1],
      newEntries[index],
    ];
    setEntries(newEntries);
  };

  const reorderEntries = (fromIndex: number, toIndex: number) => {
    if (fromIndex === toIndex) return;

    setEntries((currentEntries) => {
      if (
        fromIndex < 0 ||
        toIndex < 0 ||
        fromIndex >= currentEntries.length ||
        toIndex >= currentEntries.length
      ) {
        return currentEntries;
      }

      const newEntries = [...currentEntries];
      const [movedEntry] = newEntries.splice(fromIndex, 1);
      newEntries.splice(toIndex, 0, movedEntry);
      return newEntries;
    });
  };

  const handleDragStart = (
    event: DragEvent<HTMLButtonElement>,
    index: number,
  ) => {
    if (editIndex !== null) {
      event.preventDefault();
      addToast({ title: "请先保存或取消当前编辑", type: "warning" });
      return;
    }

    setDraggingIndex(index);
    event.dataTransfer.effectAllowed = "move";
    event.dataTransfer.setData("text/plain", index.toString());
  };

  const handleDragOver = (
    event: DragEvent<HTMLTableRowElement>,
    index: number,
  ) => {
    if (draggingIndex === null || draggingIndex === index) return;

    event.preventDefault();
    event.dataTransfer.dropEffect = "move";
    setDragOverIndex(index);
  };

  const handleDrop = (
    event: DragEvent<HTMLTableRowElement>,
    index: number,
  ) => {
    event.preventDefault();

    const dataTransferValue = event.dataTransfer.getData("text/plain");
    const dataTransferIndex = Number(dataTransferValue);
    const fromIndex =
      dataTransferValue && Number.isInteger(dataTransferIndex)
        ? dataTransferIndex
        : draggingIndex;

    if (fromIndex !== null) {
      reorderEntries(fromIndex, index);
    }

    setDraggingIndex(null);
    setDragOverIndex(null);
  };

  const handleDragEnd = () => {
    setDraggingIndex(null);
    setDragOverIndex(null);
  };

  const fingerprintEntries = (list: StockEntry[]) =>
    JSON.stringify(list.map((e) => [e.code.toLowerCase(), e.count ?? 0]));
  const hasUnsavedChanges =
    fingerprintEntries(entries) !== fingerprintEntries(stockCells);

  const handleSortByPositionValue = () => {
    const newSortOrder = sortOrder === "desc" ? "asc" : "desc";
    setSortOrder(newSortOrder);

    const sortedEntries = [...entries].sort((a, b) => {
      const valueA = calculatePositionValueNum(a.code, a.count) ?? 0;
      const valueB = calculatePositionValueNum(b.code, b.count) ?? 0;
      return newSortOrder === "desc" ? valueB - valueA : valueA - valueB;
    });

    setEntries(sortedEntries);
  };

  const stats = useMemo(() => {
    let holdings = 0;
    let totalValue = 0;
    let hasPrices = false;
    for (const entry of entries) {
      if (entry.count && entry.count > 0) holdings += 1;
      const val = calculatePositionValueNum(entry.code, entry.count);
      if (val !== null) {
        totalValue += val;
        hasPrices = true;
      }
    }
    return {
      total: entries.length,
      holdings,
      watchOnly: entries.length - holdings,
      totalValue,
      hasPrices,
    };
  }, [entries, stockDetailsMap]);

  const deleteEntry = deleteIndex !== null ? entries[deleteIndex] : null;
  const deleteStockName = deleteEntry
    ? stockDetailsMap[deleteEntry.code.toLowerCase()]?.name
    : undefined;

  return (
    <div className="min-h-screen bg-[#f7f8fb]">
      <SiteHeader />
      <main className="mx-auto max-w-5xl px-4 py-7">
        {/* 隐藏的保存表单 */}
        <Form method="post" id="saveStocksForm" style={{ display: "none" }}>
          <input type="hidden" name="action" value="save" />
          <input type="hidden" name="stocks" value="" />
        </Form>

        {/* 页头与操作区 */}
        <div className="mb-5 flex flex-col gap-4 sm:flex-row sm:items-center sm:justify-between">
          <div className="min-w-0">
            <div className="flex flex-wrap items-center gap-2.5">
              <h1 className="text-2xl font-bold tracking-tight text-slate-900">
                股票列表管理
              </h1>
              {hasUnsavedChanges && navigation.state !== "submitting" && (
                <span
                  role="status"
                  className="inline-flex items-center gap-1.5 rounded-full border border-amber-200 bg-amber-50 px-2.5 py-0.5 text-xs font-medium text-amber-700"
                >
                  <span className="h-1.5 w-1.5 rounded-full bg-amber-500" />
                  有未保存更改
                </span>
              )}
            </div>
            <p className="mt-1 text-sm text-slate-500">
              支持拖拽或点击箭头调整顺序，修改完成后记得点击右上角保存。
            </p>
          </div>

          <div className="flex shrink-0 items-center gap-2.5">
            <Link
              to="/realtime"
              prefetch="render"
              className="inline-flex h-10 items-center justify-center gap-1.5 whitespace-nowrap rounded-xl border border-slate-200 bg-white px-4 text-sm font-medium text-slate-700 shadow-2xs transition-colors hover:border-slate-300 hover:bg-slate-50"
            >
              <ArrowLeftIcon className="h-4 w-4" aria-hidden="true" />
              返回实时数据
            </Link>
            <button
              type="button"
              onClick={handleSave}
              disabled={navigation.state === "submitting"}
              className={`inline-flex h-10 items-center justify-center gap-1.5 whitespace-nowrap rounded-xl px-4 text-sm font-medium text-white shadow-xs transition-all disabled:opacity-50 ${
                hasUnsavedChanges
                  ? "bg-[#5b49ce] shadow-[#5b49ce]/25 hover:bg-[#4c3bb8]"
                  : "bg-[#5b49ce]/90 hover:bg-[#4c3bb8]"
              }`}
            >
              <CheckIcon className="h-4 w-4" aria-hidden="true" />
              {navigation.state === "submitting" ? "保存中…" : "保存更改"}
            </button>
          </div>
        </div>

        {/* 摘要信息条 */}
        <div className="mb-5 grid grid-cols-2 gap-3 sm:grid-cols-4">
          <div className="rounded-2xl border border-slate-200/80 bg-white px-4 py-3 shadow-2xs">
            <span className="text-xs text-slate-400">自选总数</span>
            <p className="mt-0.5 text-lg font-bold tabular-nums text-slate-900">
              {stats.total}{" "}
              <span className="text-xs font-normal text-slate-400">只</span>
            </p>
          </div>
          <div className="rounded-2xl border border-slate-200/80 bg-white px-4 py-3 shadow-2xs">
            <span className="text-xs text-slate-400">已设持仓</span>
            <p className="mt-0.5 text-lg font-bold tabular-nums text-[#5b49ce]">
              {stats.holdings}{" "}
              <span className="text-xs font-normal text-slate-400">只</span>
            </p>
          </div>
          <div className="rounded-2xl border border-slate-200/80 bg-white px-4 py-3 shadow-2xs">
            <span className="text-xs text-slate-400">仅观察</span>
            <p className="mt-0.5 text-lg font-bold tabular-nums text-slate-700">
              {stats.watchOnly}{" "}
              <span className="text-xs font-normal text-slate-400">只</span>
            </p>
          </div>
          <div className="rounded-2xl border border-slate-200/80 bg-white px-4 py-3 shadow-2xs">
            <span className="text-xs text-slate-400">预估持仓市值</span>
            <p className="mt-0.5 text-lg font-bold tabular-nums text-slate-900">
              {stats.hasPrices
                ? `¥${Math.floor(stats.totalValue).toLocaleString("zh-CN")}`
                : "--"}
            </p>
          </div>
        </div>

        {/* 错误信息显示区域 */}
        {error && (
          <div className="mb-5 flex items-start gap-3 rounded-2xl border border-rose-200 bg-rose-50 p-4 text-rose-700 shadow-xs">
            <ExclamationTriangleIcon
              className="mt-0.5 h-5 w-5 shrink-0 text-rose-500"
              aria-hidden="true"
            />
            <div>
              <h2 className="text-sm font-semibold">{error}</h2>
              <p className="mt-0.5 text-xs text-rose-600/90">
                请检查网络连接或稍后再试。
              </p>
            </div>
          </div>
        )}

        {/* 主卡片：添加区 + 列表区 */}
        <div className="rounded-2xl border border-slate-200/85 bg-white p-4 shadow-xs sm:p-6">
          {/* 添加新股票 */}
          <div className="border-b border-slate-100 pb-5">
            <h2 className="mb-3 text-sm font-semibold text-slate-900">
              添加新股票
            </h2>
            <div className="grid grid-cols-[minmax(0,1fr)_auto] items-start gap-3 sm:grid-cols-[minmax(0,1fr)_10rem_auto]">
              <div
                ref={searchBoxRef}
                className="relative col-span-2 min-w-0 sm:col-span-1"
              >
                <label
                  htmlFor="stockCode"
                  className="mb-1.5 block text-xs font-medium text-slate-600"
                >
                  股票代码 / 中文名称
                </label>
                <div className="relative">
                  <MagnifyingGlassIcon
                    className="pointer-events-none absolute top-1/2 left-3 h-4 w-4 -translate-y-1/2 text-slate-400"
                    aria-hidden="true"
                  />
                  <input
                    id="stockCode"
                    type="text"
                    value={newCode}
                    onChange={(e) => handleNewCodeChange(e.target.value)}
                    onFocus={() => {
                      if (
                        containsHanCharacter(newCode.trim()) &&
                        (stockCodeSuggestions.length > 0 ||
                          hasSearchedStockCode)
                      ) {
                        setDropdownOpen(true);
                      }
                    }}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") {
                        e.preventDefault();
                        handleAdd();
                      } else if (e.key === "Escape") {
                        setDropdownOpen(false);
                      }
                    }}
                    placeholder="输入代码或名称，如 000001、贵州茅台"
                    className="h-10 w-full rounded-xl border border-slate-200 bg-white pr-3 pl-9 text-sm text-slate-900 placeholder:text-slate-400 transition-all focus:border-[#5b49ce] focus:outline-none focus:ring-3 focus:ring-[#5b49ce]/15"
                  />
                </div>
                {selectedNewCodeName && (
                  <p className="mt-1.5 text-xs font-medium text-[#5b49ce]">
                    已选择：{selectedNewCodeName}
                  </p>
                )}
                {dropdownOpen &&
                  containsHanCharacter(newCode.trim()) &&
                  (searchingStockCode ||
                    stockCodeSearchError ||
                    stockCodeSuggestions.length > 0 ||
                    hasSearchedStockCode) && (
                    <div className="absolute z-20 mt-1.5 w-full overflow-hidden rounded-xl border border-slate-200 bg-white shadow-xl shadow-slate-900/10">
                      {searchingStockCode && (
                        <p className="px-3.5 py-2.5 text-sm text-slate-500">
                          搜索中…
                        </p>
                      )}

                      {!searchingStockCode && stockCodeSearchError && (
                        <p className="px-3.5 py-2.5 text-sm text-rose-600">
                          搜索失败：{stockCodeSearchError}
                        </p>
                      )}

                      {!searchingStockCode &&
                        !stockCodeSearchError &&
                        stockCodeSuggestions.length === 0 &&
                        hasSearchedStockCode && (
                          <p className="px-3.5 py-2.5 text-sm text-slate-500">
                            未找到匹配股票
                          </p>
                        )}

                      {!searchingStockCode &&
                        !stockCodeSearchError &&
                        stockCodeSuggestions.length > 0 && (
                          <ul className="max-h-64 divide-y divide-slate-100 overflow-y-auto py-1">
                            {stockCodeSuggestions.map((suggestion) => (
                              <li key={suggestion.code}>
                                <button
                                  type="button"
                                  onClick={() =>
                                    handleSelectStockCodeSuggestion(suggestion)
                                  }
                                  className="flex w-full items-center justify-between px-3.5 py-2.5 text-left text-sm transition-colors hover:bg-[#f5f3ff]"
                                >
                                  <span className="font-medium text-slate-900">
                                    {suggestion.name}
                                  </span>
                                  <span className="rounded-md bg-slate-100 px-2 py-0.5 font-mono text-xs text-slate-600">
                                    {suggestion.code}
                                  </span>
                                </button>
                              </li>
                            ))}
                          </ul>
                        )}
                    </div>
                  )}
              </div>

              <div className="min-w-0">
                <label
                  htmlFor="stockCount"
                  className="mb-1.5 block text-xs font-medium text-slate-600"
                >
                  持仓数量（股）
                </label>
                <input
                  id="stockCount"
                  type="number"
                  value={newCount}
                  onChange={(e) => setNewCount(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.preventDefault();
                      handleAdd();
                    }
                  }}
                  placeholder="选填"
                  className="h-10 w-full rounded-xl border border-slate-200 bg-white px-3 text-sm tabular-nums text-slate-900 placeholder:text-slate-400 transition-all focus:border-[#5b49ce] focus:outline-none focus:ring-3 focus:ring-[#5b49ce]/15"
                  min="0"
                />
              </div>

              <div className="pt-6">
                <button
                  type="button"
                  onClick={handleAdd}
                  className="inline-flex h-10 items-center justify-center gap-1 whitespace-nowrap rounded-xl border border-[#d4ccfa] bg-[#f5f3ff] px-4 text-sm font-semibold text-[#5b49ce] transition-colors hover:bg-[#ebe6ff]"
                >
                  <PlusIcon className="h-4 w-4" aria-hidden="true" />
                  添加股票
                </button>
              </div>
            </div>
          </div>

          {/* 股票列表表格 */}
          <div className="mt-5">
            <div className="max-w-full overflow-x-auto rounded-xl border border-slate-200/80">
              {entries.length === 0 ? (
                <div className="px-6 py-14 text-center">
                  <p className="text-sm font-medium text-slate-700">
                    暂无自选股票
                  </p>
                  <p className="mt-1 text-xs text-slate-400">
                    在上方输入股票代码或中文名称即可添加到列表
                  </p>
                </div>
              ) : (
                <table className="min-w-full border-collapse text-sm">
                  <thead>
                    <tr className="border-b border-slate-200/80 bg-[#f6f5fc] text-left text-xs font-semibold text-slate-500">
                      <th className="w-[104px] px-3 py-3">
                        <span className="sr-only">排序</span>
                        顺序
                      </th>
                      <th className="px-3 py-3">股票代码 / 名称</th>
                      <th className="px-3 py-3 text-right whitespace-nowrap">
                        持仓数量
                      </th>
                      <th className="px-3 py-3 text-right whitespace-nowrap">
                        <button
                          type="button"
                          onClick={handleSortByPositionValue}
                          className="inline-flex items-center justify-end gap-1 text-slate-500 transition-colors hover:text-slate-900"
                          title="按持仓金额排序"
                        >
                          <span>持仓金额 (元)</span>
                          <span className="flex flex-col">
                            <ChevronUpIcon
                              className={`-mb-1 h-3.5 w-3.5 stroke-[2.5] ${
                                sortOrder === "asc"
                                  ? "text-[#5b49ce]"
                                  : "text-slate-400"
                              }`}
                            />
                            <ChevronDownIcon
                              className={`h-3.5 w-3.5 stroke-[2.5] ${
                                sortOrder === "desc"
                                  ? "text-[#5b49ce]"
                                  : "text-slate-400"
                              }`}
                            />
                          </span>
                        </button>
                      </th>
                      <th className="min-w-[144px] px-4 py-3 text-right">
                        操作
                      </th>
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-slate-100">
                    {entries.map((entry, index) => {
                      const { market, number } = splitMarketCode(entry.code);
                      const badgeTone =
                        MARKET_BADGE[market] ||
                        "bg-slate-100 text-slate-600 ring-slate-200/70";
                      const detail = stockDetailsMap[entry.code.toLowerCase()];

                      return (
                        <tr
                          key={entry.code}
                          onDragOver={(event) => handleDragOver(event, index)}
                          onDrop={(event) => handleDrop(event, index)}
                          className={`transition-colors hover:bg-[#f8f7fe] ${
                            draggingIndex === index
                              ? "bg-[#f3f1ff] opacity-50"
                              : ""
                          } ${
                            dragOverIndex === index && draggingIndex !== index
                              ? "bg-[#f3f1ff] ring-2 ring-inset ring-[#5b49ce]/30"
                              : ""
                          }`}
                        >
                          {/* 排序控制 */}
                          <td className="px-3 py-3">
                            <div className="flex items-center gap-0.5">
                              <button
                                type="button"
                                draggable={editIndex === null}
                                onDragStart={(event) =>
                                  handleDragStart(event, index)
                                }
                                onDragEnd={handleDragEnd}
                                className="cursor-grab rounded-lg p-1.5 text-slate-400 transition-colors hover:bg-slate-100 hover:text-slate-700 active:cursor-grabbing disabled:cursor-not-allowed disabled:opacity-35"
                                title={
                                  editIndex === null
                                    ? "拖拽调整顺序"
                                    : "请先保存或取消当前编辑"
                                }
                                disabled={editIndex !== null}
                                aria-label="拖拽排序"
                              >
                                <Bars3Icon className="h-4 w-4" />
                              </button>
                              <button
                                type="button"
                                onClick={() => handleMoveUp(index)}
                                disabled={index === 0}
                                className="rounded-lg p-1 text-slate-500 transition-colors hover:bg-slate-100 hover:text-slate-900 disabled:opacity-25 disabled:hover:bg-transparent"
                                title="上移"
                                aria-label="上移"
                              >
                                <ChevronUpIcon className="h-4 w-4" />
                              </button>
                              <button
                                type="button"
                                onClick={() => handleMoveDown(index)}
                                disabled={index === entries.length - 1}
                                className="rounded-lg p-1 text-slate-500 transition-colors hover:bg-slate-100 hover:text-slate-900 disabled:opacity-25 disabled:hover:bg-transparent"
                                title="下移"
                                aria-label="下移"
                              >
                                <ChevronDownIcon className="h-4 w-4" />
                              </button>
                            </div>
                          </td>

                          {/* 股票代码与名称 */}
                          <td className="px-3 py-3">
                            <div className="flex flex-wrap items-center gap-2">
                              {market && (
                                <span
                                  className={`inline-flex items-center rounded px-1.5 py-0.5 text-[10px] font-semibold uppercase ring-1 ring-inset ${badgeTone}`}
                                >
                                  {market}
                                </span>
                              )}
                              <span className="font-mono font-semibold text-slate-900 whitespace-nowrap">
                                {number}
                              </span>
                              {detail?.name && (
                                <span className="text-slate-500">
                                  {detail.name}
                                </span>
                              )}
                            </div>
                          </td>

                          {/* 持仓数量 */}
                          <td className="px-3 py-3 text-right whitespace-nowrap">
                            {editIndex === index ? (
                              <input
                                type="number"
                                value={editCount}
                                onChange={(e) => setEditCount(e.target.value)}
                                onKeyDown={(e) => {
                                  if (e.key === "Enter") {
                                    e.preventDefault();
                                    handleSaveEdit(index);
                                  } else if (e.key === "Escape") {
                                    handleCancelEdit();
                                  }
                                }}
                                autoFocus
                                className="h-8 w-28 rounded-lg border border-[#5b49ce] bg-white px-2.5 text-right text-sm tabular-nums text-slate-900 focus:outline-none focus:ring-3 focus:ring-[#5b49ce]/15"
                                min="0"
                                placeholder="股数"
                              />
                            ) : (
                              <span
                                className={
                                  entry.count
                                    ? "font-medium tabular-nums text-slate-700"
                                    : "text-slate-300"
                                }
                              >
                                {entry.count
                                  ? `${entry.count.toLocaleString("zh-CN")} 股`
                                  : "-"}
                              </span>
                            )}
                          </td>

                          {/* 持仓金额 */}
                          <td className="px-3 py-3 text-right tabular-nums whitespace-nowrap">
                            <span className="text-slate-600">
                              {editIndex === index
                                ? formatPositionValue(
                                    entry.code,
                                    editCount
                                      ? parseInt(editCount, 10)
                                      : undefined,
                                  )
                                : formatPositionValue(entry.code, entry.count)}
                            </span>
                          </td>

                          {/* 操作 */}
                          <td className="px-4 py-3 text-right">
                            <div className="inline-flex items-center justify-end gap-1.5">
                              {editIndex === index ? (
                                <>
                                  <button
                                    type="button"
                                    onClick={() => handleSaveEdit(index)}
                                    className="rounded-lg bg-[#5b49ce] px-3 py-1.5 text-xs font-medium text-white transition-colors hover:bg-[#4c3bb8]"
                                  >
                                    确定
                                  </button>
                                  <button
                                    type="button"
                                    onClick={handleCancelEdit}
                                    className="rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-xs font-medium text-slate-600 transition-colors hover:bg-slate-50"
                                  >
                                    取消
                                  </button>
                                </>
                              ) : (
                                <>
                                  <button
                                    type="button"
                                    onClick={() =>
                                      handleStartEdit(index, entry.count)
                                    }
                                    className="inline-flex items-center gap-1 rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs font-medium text-slate-700 transition-colors hover:border-slate-300 hover:bg-slate-50"
                                  >
                                    <PencilSquareIcon
                                      className="h-3.5 w-3.5 text-slate-400"
                                      aria-hidden="true"
                                    />
                                    编辑
                                  </button>
                                  <button
                                    type="button"
                                    onClick={() => setDeleteIndex(index)}
                                    className="inline-flex items-center gap-1 rounded-lg border border-rose-200 bg-rose-50/70 px-2.5 py-1.5 text-xs font-medium text-rose-600 transition-colors hover:bg-rose-100/80"
                                  >
                                    <TrashIcon
                                      className="h-3.5 w-3.5"
                                      aria-hidden="true"
                                    />
                                    删除
                                  </button>
                                </>
                              )}
                            </div>
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              )}
            </div>
          </div>
        </div>

        {/* 删除确认弹窗 */}
        {deleteEntry && (
          <div
            className="fixed inset-0 z-50 flex items-center justify-center bg-slate-900/40 p-4 backdrop-blur-[2px]"
            role="alertdialog"
            aria-modal="true"
            aria-label="删除自选股票"
            onClick={() => setDeleteIndex(null)}
          >
            <div
              className="w-full max-w-sm rounded-2xl border border-slate-200/80 bg-white p-6 shadow-2xl"
              onClick={(event) => event.stopPropagation()}
            >
              <h2 className="text-base font-semibold text-slate-900">
                移除自选股票
              </h2>
              <p className="mt-2 text-sm leading-6 text-slate-600">
                确定从列表中移除{" "}
                <span className="font-mono font-semibold text-slate-900">
                  {deleteEntry.code}
                </span>
                {deleteStockName ? `（${deleteStockName}）` : ""}
                ？移除后需点击「保存更改」生效。
              </p>
              <div className="mt-5 flex justify-end gap-2">
                <button
                  type="button"
                  onClick={() => setDeleteIndex(null)}
                  className="rounded-xl border border-slate-200 px-4 py-2 text-sm font-medium text-slate-700 transition-colors hover:bg-slate-50"
                >
                  取消
                </button>
                <button
                  type="button"
                  onClick={confirmDelete}
                  className="rounded-xl bg-rose-600 px-4 py-2 text-sm font-medium text-white shadow-xs transition-colors hover:bg-rose-700"
                >
                  确认移除
                </button>
              </div>
            </div>
          </div>
        )}
      </main>
    </div>
  );
}
