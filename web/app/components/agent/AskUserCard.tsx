import { useEffect, useRef, useState } from "react";
import { CheckIcon, QuestionMarkCircleIcon } from "@heroicons/react/24/outline";

import type {
  TukaPendingQuestion,
  TukaQuestionAnswer,
} from "~/lib/tuka-client";

interface AskUserCardProps {
  question: TukaPendingQuestion;
  submitting: boolean;
  error?: string | null;
  onSubmit: (answers: TukaQuestionAnswer[]) => void;
  onDismiss: () => void;
}

export function AskUserCard({
  question,
  submitting,
  error,
  onSubmit,
  onDismiss,
}: AskUserCardProps) {
  const [selectedMap, setSelectedMap] = useState<Record<string, string[]>>({});
  const [customMap, setCustomMap] = useState<Record<string, string>>({});

  const customInputs = useRef<(HTMLInputElement | null)[]>([]);

  useEffect(() => {
    setSelectedMap({});
    setCustomMap({});
  }, [question.requestId]);

  const toggleOption = (qId: string, label: string, multiSelect: boolean) => {
    setSelectedMap((prev) => {
      const current = prev[qId] || [];
      if (multiSelect) {
        return {
          ...prev,
          [qId]: current.includes(label)
            ? current.filter((item) => item !== label)
            : [...current, label],
        };
      }
      return {
        ...prev,
        [qId]: current.includes(label) ? [] : [label],
      };
    });
  };

  const answers: TukaQuestionAnswer[] = question.questions.map((item) => ({
    questionId: item.id,
    question: item.question,
    selected: selectedMap[item.id] || [],
    customText: (customMap[item.id] || "").trim() || undefined,
  })).filter((answer) => answer.selected.length > 0 || answer.customText);
  const hasAnyAnswer = answers.length > 0;

  const handleSubmit = () => {
    if (submitting || !hasAnyAnswer) return;
    onSubmit(answers);
  };

  return (
    <section
      data-testid="agent.askUser.card"
      aria-label="AI 需要你的确认"
      className="mx-auto mb-3 w-full max-w-[820px] overflow-hidden rounded-2xl border border-[#5b49ce]/45 bg-white shadow-md"
    >
      <div className="flex items-center gap-2 border-b border-slate-100 bg-[#f7f5ff] px-4 py-2.5">
        <QuestionMarkCircleIcon
          className="h-4 w-4 shrink-0 text-[#5b49ce]"
          aria-hidden="true"
        />
        <span className="text-xs font-semibold text-[#5b49ce]">
          AI 需要你的确认
        </span>
      </div>

      <div className="max-h-[42vh] space-y-4 overflow-y-auto px-4 py-3.5">
        {question.questions.map((item, qIdx) => {
          const picked = selectedMap[item.id] || [];
          const customValue = customMap[item.id] || "";
          return (
            <div key={item.id} className="space-y-2">
              <div className="flex flex-wrap items-center gap-2">
                {item.header && (
                  <span className="rounded-md bg-[#f3f1ff] px-2 py-0.5 text-[11px] font-semibold text-[#5b49ce]">
                    {item.header}
                  </span>
                )}
                {item.multiSelect && (
                  <span className="rounded-md bg-slate-100 px-1.5 py-0.5 text-[10px] font-medium text-slate-500">
                    可多选
                  </span>
                )}
              </div>
              <p className="text-sm font-medium text-slate-900">
                {item.question}
              </p>

              {item.options.length > 0 && (
                <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                  {item.options.map((opt, optIdx) => {
                    const isSelected = picked.includes(opt.label);
                    return (
                      <button
                        key={`${item.id}-${opt.label}`}
                        type="button"
                        disabled={submitting}
                        data-testid={`agent.askUser.option.${qIdx}.${optIdx}`}
                        onClick={() =>
                          toggleOption(item.id, opt.label, item.multiSelect)
                        }
                        className={`flex items-start justify-between gap-2 rounded-xl border px-3 py-2.5 text-left transition-all disabled:opacity-60 ${
                          isSelected
                            ? "border-[#5b49ce] bg-[#f7f5ff] ring-1 ring-[#5b49ce]/25"
                            : "border-slate-200 bg-slate-50/60 hover:border-slate-300 hover:bg-white"
                        }`}
                      >
                        <span className="min-w-0 flex-1">
                          <span
                            className={`block text-xs font-semibold ${
                              isSelected ? "text-[#5b49ce]" : "text-slate-800"
                            }`}
                          >
                            {opt.label}
                          </span>
                          {opt.description && (
                            <span className="mt-0.5 block text-[11px] leading-4 text-slate-500">
                              {opt.description}
                            </span>
                          )}
                        </span>
                        {isSelected && (
                          <span className="mt-0.5 grid h-4 w-4 shrink-0 place-items-center rounded-full bg-[#5b49ce] text-white">
                            <CheckIcon className="h-3 w-3 stroke-[2.5]" />
                          </span>
                        )}
                      </button>
                    );
                  })}
                </div>
              )}

              <input
                type="text"
                ref={(input) => {
                  customInputs.current[qIdx] = input;
                }}
                value={customValue}
                disabled={submitting}
                data-testid={`agent.askUser.custom.${qIdx}`}
                onChange={(e) =>
                  setCustomMap((prev) => ({ ...prev, [item.id]: e.target.value }))
                }
                onKeyDown={(e) => {
                  if (e.nativeEvent.isComposing || e.keyCode === 229) return;
                  if (e.key !== "Enter" || e.shiftKey) return;
                  e.preventDefault();
                  if (question.questions.length === 1 || answers.length === question.questions.length) {
                    handleSubmit();
                  } else if (qIdx + 1 < question.questions.length) {
                    customInputs.current[qIdx + 1]?.focus();
                  }
                }}
                placeholder={item.placeholder || "补充说明或输入自定义回答（可选）"}
                className="w-full rounded-xl border border-slate-200 bg-white px-3 py-2 text-xs text-slate-800 outline-none transition-all focus:border-[#5b49ce] focus:ring-3 focus:ring-[#5b49ce]/15 disabled:opacity-60"
              />
            </div>
          );
        })}

        {error && (
          <p className="text-xs text-rose-600" role="alert">
            {error}
          </p>
        )}
      </div>

      <div className="flex items-center justify-end gap-2 border-t border-slate-100 bg-slate-50/70 px-4 py-2.5">
        <button
          type="button"
          disabled={submitting}
          data-testid="agent.askUser.dismiss"
          onClick={onDismiss}
          className="rounded-xl border border-slate-200 bg-white px-3.5 py-1.5 text-xs font-medium text-slate-600 transition-colors hover:bg-slate-100 disabled:opacity-60"
        >
          跳过
        </button>
        <button
          type="button"
          disabled={submitting || !hasAnyAnswer}
          data-testid="agent.askUser.submit"
          onClick={handleSubmit}
          className="rounded-xl bg-[#5b49ce] px-4 py-1.5 text-xs font-semibold text-white shadow-xs transition-colors hover:bg-[#4c3bb8] disabled:cursor-not-allowed disabled:opacity-50"
        >
          {submitting ? "提交中…" : "提交回答"}
        </button>
      </div>
    </section>
  );
}
