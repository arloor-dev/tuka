import * as React from "react";
import { Link, NavLink, useRouteLoaderData } from "react-router";
import { Cog6ToothIcon } from "@heroicons/react/24/outline";
import { TopNavigation } from "./TopNavigation";
import { LogoutLink } from "../routes/logout";
import type { loader as rootLoader } from "../root";

/** 全站统一顶栏：三列网格把导航钉在正中，切换页面时位置不变。 */
export function SiteHeader({
  inert = false,
}: {
  inert?: boolean;
} = {}) {
  const rootData = useRouteLoaderData<typeof rootLoader>("root");
  const loggedIn = rootData?.loggedIn ?? true;

  return (
    <header
      className="gutter-bleed sticky top-0 z-30 h-16 shrink-0 border-b border-slate-200/80 bg-white/88 font-sans backdrop-blur-md"
      inert={inert || undefined}
      aria-hidden={inert ? true : undefined}
    >
      <div className="grid h-16 grid-cols-[auto_minmax(0,1fr)_auto] items-center gap-x-2 px-3 sm:grid-cols-[minmax(0,1fr)_minmax(0,auto)_minmax(0,1fr)] sm:gap-x-3 sm:px-5">
        <Link
          to="/"
          prefetch="intent"
          className="group flex min-w-0 items-center gap-2.5 justify-self-start"
          aria-label="返回首页"
        >
          <img
            src="/logo.png"
            alt=""
            className="h-9 w-9 shrink-0 rounded-xl ring-1 ring-slate-900/8 shadow-2xs transition-transform duration-150 group-hover:scale-[1.03]"
            aria-hidden="true"
          />
          <span className="hidden items-baseline gap-1.5 sm:flex">
            <strong className="text-[17px] font-bold tracking-tight text-slate-900">
              Tuka
            </strong>
            <span className="rounded-md bg-[#f3f1ff] px-1.5 py-0.5 text-[10px] font-bold uppercase tracking-[0.1em] text-[#5b49ce]">
              Stock
            </span>
          </span>
        </Link>
        <div className="min-w-0 overflow-x-auto [scrollbar-width:none] [&::-webkit-scrollbar]:hidden">
          <TopNavigation variant="pill" />
        </div>
        <div className="flex shrink-0 items-center gap-2 justify-self-end">
          {loggedIn ? (
            <>
              <NavLink
                to="/settings"
                prefetch="intent"
                aria-label="设置"
                title="设置"
                className={({ isActive }) =>
                  `grid h-9 w-9 place-items-center rounded-xl border transition-all ${
                    isActive
                      ? "border-[#5b49ce] bg-[#5b49ce] text-white shadow-xs"
                      : "border-slate-200/90 bg-white text-slate-600 shadow-2xs hover:border-[#cfc8f4] hover:bg-[#f5f3ff] hover:text-[#5b49ce]"
                  }`
                }
              >
                <Cog6ToothIcon className="h-[18px] w-[18px]" aria-hidden="true" />
              </NavLink>
              <LogoutLink />
            </>
          ) : (
            <Link
              to="/login"
              className="inline-flex h-9 items-center justify-center whitespace-nowrap rounded-xl bg-[#5b49ce] px-4 text-sm font-medium text-white shadow-xs transition-colors hover:bg-[#4c3bb8]"
            >
              登录
            </Link>
          )}
        </div>
      </div>
    </header>
  );
}
