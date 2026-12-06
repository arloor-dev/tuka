import { useCallback, useEffect, useState } from "react";
import { ArrowUpIcon } from "@heroicons/react/24/outline";

export function ScrollToTopButton() {
  const [isVisible, setIsVisible] = useState(false);

  const toggleVisibility = useCallback(() => {
    setIsVisible(window.scrollY > 320);
  }, []);

  const scrollToTop = useCallback(() => {
    window.scrollTo({
      top: 0,
      behavior: "smooth",
    });
  }, []);

  useEffect(() => {
    toggleVisibility();
    window.addEventListener("scroll", toggleVisibility, { passive: true });
    return () => {
      window.removeEventListener("scroll", toggleVisibility);
    };
  }, [toggleVisibility]);

  if (!isVisible) return null;

  return (
    <div className="fixed right-5 bottom-6 z-40">
      <button
        type="button"
        onClick={scrollToTop}
        className="inline-flex h-10 items-center gap-1.5 rounded-full border border-slate-200/90 bg-white/95 px-3.5 text-xs font-medium text-slate-600 shadow-lg shadow-slate-900/10 backdrop-blur-md transition-all hover:-translate-y-0.5 hover:border-[#cfc8f4] hover:bg-[#f5f3ff] hover:text-[#5b49ce]"
        aria-label="回到顶部"
        title="回到顶部"
      >
        <ArrowUpIcon className="h-4 w-4" aria-hidden="true" />
        <span className="hidden sm:inline">顶部</span>
      </button>
    </div>
  );
}
