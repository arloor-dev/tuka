import * as React from "react";
import { NavLink } from "react-router";
import {
  FireIcon,
  PresentationChartLineIcon,
  SparklesIcon,
} from "@heroicons/react/24/outline";

const NAV_ITEMS = [
  { to: "/", label: "首页", end: true, icon: FireIcon },
  { to: "/realtime", label: "实时数据", icon: PresentationChartLineIcon },
  { to: "/agent", label: "AI 助手", icon: SparklesIcon },
] as const;

export function TopNavigation({
  variant = "plain",
}: {
  /** plain：简洁文字链接；pill：胶囊容器。 */
  variant?: "plain" | "pill";
}) {
  const navClassName = ({ isActive }: { isActive: boolean }) =>
    variant === "pill"
      ? `group inline-flex h-8 shrink-0 items-center justify-center gap-1.5 whitespace-nowrap rounded-lg px-2.5 text-sm transition-all sm:px-3.5 ${
          isActive
            ? "bg-white font-semibold text-slate-900 shadow-xs ring-1 ring-slate-200/80"
            : "font-medium text-slate-500 hover:text-slate-900"
        }`
      : `inline-flex shrink-0 items-center gap-1.5 whitespace-nowrap rounded-lg px-3 py-2 text-sm font-medium transition-colors ${
          isActive
            ? "bg-[#5b49ce] text-white shadow-xs"
            : "text-slate-600 hover:bg-slate-100 hover:text-slate-950"
        }`;

  return (
    <nav
      className={
        variant === "pill"
          ? "mx-auto flex w-max flex-nowrap items-center gap-0.5 rounded-xl border border-slate-200/80 bg-slate-100/75 p-1"
          : "flex flex-nowrap gap-1"
      }
      aria-label="主导航"
    >
      {NAV_ITEMS.map((item) => {
        const Icon = item.icon;
        return (
          <NavLink
            key={item.to}
            to={item.to}
            prefetch="intent"
            className={navClassName}
            end={"end" in item ? item.end : undefined}
          >
            {({ isActive }) => (
              <>
                <Icon
                  className={`hidden h-4 w-4 shrink-0 transition-colors sm:block ${
                    variant === "pill"
                      ? isActive
                        ? "text-[#5b49ce]"
                        : "text-slate-400 group-hover:text-slate-600"
                      : isActive
                        ? "text-white"
                        : "text-slate-400"
                  }`}
                  aria-hidden="true"
                />
                <span>{item.label}</span>
              </>
            )}
          </NavLink>
        );
      })}
    </nav>
  );
}
