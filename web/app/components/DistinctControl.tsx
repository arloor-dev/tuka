import { useNavigate, useSearchParams } from "react-router";
import { useState, useEffect } from "react";
import { CheckIcon } from "@heroicons/react/24/outline";

export function DistinctControl() {
  const [searchParams] = useSearchParams();
  const navigate = useNavigate();
  const [isDistinct, setIsDistinct] = useState(true); // 默认为 true

  // 检查URL参数中的distinctCode
  useEffect(() => {
    const distinctCode = searchParams.get("distinctCode");
    if (
      distinctCode === undefined ||
      distinctCode === null ||
      distinctCode === "true"
    ) {
      setIsDistinct(true);
    } else {
      setIsDistinct(false);
    }
  }, [searchParams]);

  // 处理开关重复代码
  const toggleDistinct = () => {
    const newValue = !isDistinct;
    setIsDistinct(newValue);

    const newParams = new URLSearchParams(searchParams);
    newParams.set("distinctCode", newValue.toString());

    navigate(`/?${newParams.toString()}`);
  };

  return (
    <label
      className={`inline-flex h-9 cursor-pointer select-none items-center gap-2 rounded-xl border px-3 text-sm font-medium shadow-2xs transition-all ${
        isDistinct
          ? "border-[#d4ccfa] bg-[#f5f3ff] text-[#4c3bb8]"
          : "border-slate-200 bg-white text-slate-600 hover:border-slate-300 hover:text-slate-900"
      }`}
    >
      <input
        type="checkbox"
        checked={isDistinct}
        onChange={toggleDistinct}
        className="sr-only"
      />
      <span
        className={`grid h-4 w-4 shrink-0 place-items-center rounded-[5px] border transition-colors ${
          isDistinct
            ? "border-[#5b49ce] bg-[#5b49ce] text-white"
            : "border-slate-300 bg-white"
        }`}
        aria-hidden="true"
      >
        {isDistinct && <CheckIcon className="h-3 w-3 stroke-[3]" />}
      </span>
      <span className="whitespace-nowrap">去除重复</span>
    </label>
  );
}
