import * as React from "react";
import { addDays, format, isSameDay, subDays } from "date-fns";
import type { DateRange } from "react-day-picker";
import { DayPicker } from "react-day-picker";
import { useNavigate, useSearchParams } from "react-router";
import {
  CalendarDaysIcon,
  ChevronLeftIcon,
  ChevronRightIcon,
} from "@heroicons/react/24/outline";
import "react-day-picker/style.css";
import { fromZonedTime } from "date-fns-tz";

function getEffectiveToday(): Date {
  const today = new Date();
  // 减去 8 小时，因为早上 8 点才有今天的数据
  today.setHours(today.getHours() - 8);
  today.setHours(0, 0, 0, 0);
  return today;
}

export function RangeDatePicker({ className }: { className?: string }) {
  const [searchParams] = useSearchParams();
  const navigate = useNavigate();
  const [isOpen, setIsOpen] = React.useState(false);
  const containerRef = React.useRef<HTMLDivElement>(null);

  const todayStart = React.useMemo(() => {
    const d = new Date();
    d.setHours(0, 0, 0, 0);
    return d;
  }, []);

  const fromParam = searchParams.get("from");
  const toParam = searchParams.get("to");

  const [date, setDate] = React.useState<DateRange | undefined>({
    from: fromParam ? new Date(fromParam) : todayStart,
    to: toParam
      ? new Date(toParam)
      : fromParam
        ? new Date(fromParam)
        : todayStart,
  });

  React.useEffect(() => {
    if (!isOpen) return;
    const handlePointerDown = (event: MouseEvent) => {
      if (
        containerRef.current &&
        !containerRef.current.contains(event.target as Node)
      ) {
        setIsOpen(false);
      }
    };
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setIsOpen(false);
    };
    document.addEventListener("mousedown", handlePointerDown);
    document.addEventListener("keydown", handleKeyDown);
    return () => {
      document.removeEventListener("mousedown", handlePointerDown);
      document.removeEventListener("keydown", handleKeyDown);
    };
  }, [isOpen]);

  const handleDateChange = (range?: DateRange) => {
    setDate(range);
    if (range?.from) {
      const newParams = new URLSearchParams(searchParams);
      newParams.set("from", format(range.from, "yyyy-MM-dd"));

      if (range.to && range.to.getTime() !== range.from.getTime()) {
        newParams.set("to", format(range.to, "yyyy-MM-dd"));
      } else {
        newParams.delete("to");
      }

      navigate(`/?${newParams.toString()}`);
      setIsOpen(false);
    }
  };

  const formatDateRange = () => {
    if (!date?.from) return "选择日期范围";
    if (!date.to || date.to.getTime() === date.from.getTime()) {
      return format(date.from, "yyyy-MM-dd");
    }
    return `${format(date.from, "yyyy-MM-dd")} - ${format(date.to, "yyyy-MM-dd")}`;
  };

  return (
    <div ref={containerRef} className={`relative ${className || ""}`}>
      <button
        type="button"
        onClick={() => setIsOpen((prev) => !prev)}
        className="inline-flex h-9 w-full items-center gap-2 rounded-xl border border-slate-200 bg-white px-3 text-sm text-slate-700 shadow-2xs transition-colors hover:border-slate-300 focus:border-[#5b49ce] focus:outline-none focus:ring-2 focus:ring-[#5b49ce]/20"
      >
        <CalendarDaysIcon
          className="h-4 w-4 shrink-0 text-slate-400"
          aria-hidden="true"
        />
        <span className="tabular-nums">{formatDateRange()}</span>
      </button>
      {isOpen && (
        <div className="absolute right-0 top-full z-50 mt-2 max-w-[calc(100vw-2rem)] overflow-x-auto rounded-2xl border border-slate-200/90 bg-white p-3 shadow-xl shadow-slate-900/10">
          <DayPicker
            mode="range"
            defaultMonth={date?.from}
            selected={date}
            onSelect={handleDateChange}
            numberOfMonths={2}
            disabled={{ after: todayStart }}
            className="tuke-day-picker"
          />
        </div>
      )}
    </div>
  );
}

export function MyDatePicker() {
  const [searchParams] = useSearchParams();
  const navigate = useNavigate();
  const [isOpen, setIsOpen] = React.useState(false);
  const [alignRight, setAlignRight] = React.useState(true);
  const containerRef = React.useRef<HTMLDivElement>(null);

  const today = React.useMemo(() => getEffectiveToday(), []);
  const dateParam = searchParams.get("date");

  const selectedDate = React.useMemo(() => {
    if (dateParam) {
      const parsed = fromZonedTime(dateParam, "Asia/Shanghai");
      if (!Number.isNaN(parsed.getTime())) return parsed;
    }
    return today;
  }, [dateParam, today]);

  const isToday = isSameDay(selectedDate, today) || selectedDate > today;

  React.useEffect(() => {
    if (!isOpen) return;
    const handlePointerDown = (event: MouseEvent) => {
      if (
        containerRef.current &&
        !containerRef.current.contains(event.target as Node)
      ) {
        setIsOpen(false);
      }
    };
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setIsOpen(false);
    };
    document.addEventListener("mousedown", handlePointerDown);
    document.addEventListener("keydown", handleKeyDown);
    return () => {
      document.removeEventListener("mousedown", handlePointerDown);
      document.removeEventListener("keydown", handleKeyDown);
    };
  }, [isOpen]);

  const navigateToDate = (nextDate: Date) => {
    const newParams = new URLSearchParams(searchParams);
    if (isSameDay(nextDate, today)) {
      newParams.delete("date");
    } else {
      newParams.set("date", format(nextDate, "yyyy-MM-dd"));
    }
    const qs = newParams.toString();
    navigate(qs ? `/?${qs}` : "/");
    setIsOpen(false);
  };

  const handleToggleOpen = () => {
    if (!isOpen && containerRef.current) {
      const rect = containerRef.current.getBoundingClientRect();
      const popupWidth = 310;
      setAlignRight(rect.left + popupWidth > window.innerWidth - 16);
    }
    setIsOpen((prev) => !prev);
  };

  const handlePrevDay = () => {
    navigateToDate(subDays(selectedDate, 1));
  };

  const handleNextDay = () => {
    if (isToday) return;
    const next = addDays(selectedDate, 1);
    navigateToDate(next > today ? today : next);
  };

  return (
    <div ref={containerRef} className="relative inline-flex items-center">
      <div className="inline-flex h-9 items-center overflow-hidden rounded-xl border border-slate-200 bg-white shadow-2xs">
        <button
          type="button"
          onClick={handlePrevDay}
          className="grid h-full w-8 place-items-center border-r border-slate-100 text-slate-500 transition-colors hover:bg-slate-50 hover:text-slate-900"
          aria-label="前一天"
          title="前一天"
        >
          <ChevronLeftIcon className="h-4 w-4" aria-hidden="true" />
        </button>

        <button
          type="button"
          onClick={handleToggleOpen}
          aria-expanded={isOpen}
          aria-haspopup="dialog"
          className={`inline-flex h-full items-center gap-1.5 px-3 text-sm font-medium transition-colors ${
            isOpen
              ? "bg-[#f5f3ff] text-[#5b49ce]"
              : "text-slate-700 hover:bg-slate-50"
          }`}
        >
          <CalendarDaysIcon
            className={`h-4 w-4 shrink-0 ${
              isOpen ? "text-[#5b49ce]" : "text-slate-400"
            }`}
            aria-hidden="true"
          />
          <span className="tabular-nums">{format(selectedDate, "yyyy-MM-dd")}</span>
          {isToday && (
            <span className="rounded bg-[#f3f1ff] px-1.5 py-0.5 text-[10px] font-semibold text-[#5b49ce]">
              最新
            </span>
          )}
        </button>

        <button
          type="button"
          onClick={handleNextDay}
          disabled={isToday}
          className="grid h-full w-8 place-items-center border-l border-slate-100 text-slate-500 transition-colors hover:bg-slate-50 hover:text-slate-900 disabled:cursor-not-allowed disabled:opacity-35 disabled:hover:bg-transparent"
          aria-label="后一天"
          title={isToday ? "已是最新交易数据日" : "后一天"}
        >
          <ChevronRightIcon className="h-4 w-4" aria-hidden="true" />
        </button>
      </div>

      {isOpen && (
        <div
          role="dialog"
          aria-label="选择日期"
          className={`absolute top-full z-50 mt-2 rounded-2xl border border-slate-200/90 bg-white p-3 shadow-xl shadow-slate-900/12 ${
            alignRight ? "right-0" : "left-0"
          }`}
        >
          <DayPicker
            animate
            mode="single"
            defaultMonth={selectedDate}
            selected={selectedDate}
            onSelect={(next) => {
              if (next) navigateToDate(next);
            }}
            disabled={{ after: today }}
            className="tuke-day-picker"
          />
          <div className="mt-2 flex items-center justify-between border-t border-slate-100 pt-2.5">
            <button
              type="button"
              onClick={() => navigateToDate(today)}
              disabled={isToday}
              className="rounded-lg px-2.5 py-1 text-xs font-medium text-[#5b49ce] transition-colors hover:bg-[#f3f1ff] disabled:cursor-default disabled:text-slate-400 disabled:hover:bg-transparent"
            >
              回到最新
            </button>
            <button
              type="button"
              onClick={() => setIsOpen(false)}
              className="rounded-lg px-2.5 py-1 text-xs font-medium text-slate-500 transition-colors hover:bg-slate-100 hover:text-slate-700"
            >
              关闭
            </button>
          </div>
        </div>
      )}
    </div>
  );
}
