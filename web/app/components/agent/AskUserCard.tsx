import { useEffect, useRef, useState } from "react";
import { CheckIcon, QuestionMarkCircleIcon } from "@heroicons/react/24/outline";

import {
  toolExecutionHasError,
  toolExecutionIsInterrupted,
} from "~/components/agent/agent-timeline";
import {
  asRecord,
  firstString,
  type ToolExecution,
} from "~/components/agent/agent-view";
import type {
  TukaPendingQuestion,
  TukaQuestionAnswer,
} from "~/lib/tuka-client";

export interface AnsweredAskUserItem {
  id: string;
  question: string;
  selected: string[];
  customText: string;
}

export interface AnsweredAskUserView {
  items: AnsweredAskUserItem[];
}

export function parseAnsweredAskUser(
  execution: ToolExecution
): AnsweredAskUserView | null {
  const toolName = (execution.call?.name || execution.result?.name || "").trim();
  if (toolName !== "ask_user") return null;
  if (!execution.result) return null;
  if (toolExecutionHasError(execution) || toolExecutionIsInterrupted(execution)) {
    return null;
  }

  const resultObj = asRecord(execution.result.result);
  const status = (firstString(resultObj, ["status"]) || "").toLowerCase();
  const rawAnswers = Array.isArray(resultObj?.answers) ? resultObj.answers : [];
  if (status !== "answered" && !(status === "" && rawAnswers.length > 0)) {
    return null;
  }

  const normalizedAnswers = rawAnswers
    .map((entry) => {
      const record = asRecord(entry);
      if (!record) return null;
      const selected = Array.isArray(record.selected)
        ? record.selected
            .filter((item): item is string => typeof item === "string")
            .map((item) => item.trim())
            .filter(Boolean)
        : [];
      return {
        questionId: firstString(record, ["question_id", "questionId"]) || "",
        question: firstString(record, ["question"]) || "",
        selected,
        customText: firstString(record, ["custom_text", "customText"]) || "",
      };
    })
    .filter((item): item is NonNullable<typeof item> => item !== null);

  const argsObj = asRecord(execution.call?.args);
  const rawQuestions = Array.isArray(argsObj?.questions) ? argsObj.questions : [];
  const items: AnsweredAskUserItem[] = [];

  if (rawQuestions.length > 0) {
    const claimedAnswers = new Set<number>();
    rawQuestions.forEach((raw, idx) => {
      const record = asRecord(raw);
      const qId = firstString(record, ["id"]) || `q${idx + 1}`;
      const qText = firstString(record, ["question"]) || "";
      let matchedIndex = normalizedAnswers.findIndex(
        (ans, ansIdx) => !claimedAnswers.has(ansIdx) && ans.questionId === qId
      );
      if (matchedIndex < 0 && qText) {
        matchedIndex = normalizedAnswers.findIndex(
          (ans, ansIdx) => !claimedAnswers.has(ansIdx) && ans.question === qText
        );
      }
      if (
        matchedIndex < 0 &&
        idx < normalizedAnswers.length &&
        !claimedAnswers.has(idx) &&
        !normalizedAnswers[idx].questionId
      ) {
        matchedIndex = idx;
      }
      const matched =
        matchedIndex >= 0 ? normalizedAnswers[matchedIndex] : undefined;
      if (matchedIndex >= 0) {
        claimedAnswers.add(matchedIndex);
      }
      const question = qText || matched?.question || `问题 ${idx + 1}`;
      items.push({
        id: qId,
        question,
        selected: matched?.selected ?? [],
        customText: matched?.customText ?? "",
      });
    });
  } else {
    normalizedAnswers.forEach((ans, idx) => {
      items.push({
        id: ans.questionId || `q${idx + 1}`,
        question: ans.question || `问题 ${idx + 1}`,
        selected: ans.selected,
        customText: ans.customText,
      });
    });
  }

  return items.length > 0 ? { items } : null;
}

export function AskUserAnsweredCard({
  view,
}: {
  view: AnsweredAskUserView;
}) {
  return (
    <section
      className="agent-ask-user-answered"
      data-testid="agent.askUser.answeredCard"
      aria-label={`问答记录，共 ${view.items.length} 个问题`}
    >
      <header className="agent-ask-user-answered-header">
        <svg
          className="agent-ask-user-answered-icon"
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.8"
          strokeLinecap="round"
          strokeLinejoin="round"
          aria-hidden="true"
        >
          <path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z" />
          <path d="M9.6 9.3a2.4 2.4 0 0 1 4.6.8c0 1.6-2.2 2-2.2 3.1" />
          <circle cx="12" cy="16" r="0.6" fill="currentColor" stroke="none" />
        </svg>
        <span>{view.items.length} 个问题</span>
      </header>
      <div className="agent-ask-user-answered-list">
        {view.items.map((item) => {
          const selectedText = item.selected.join(" · ");
          const hasCustom = Boolean(item.customText);
          const hasAnswer = Boolean(selectedText || hasCustom);
          return (
            <div key={item.id} className="agent-ask-user-answered-item">
              <p className="agent-ask-user-answered-question">{item.question}</p>
              {hasAnswer ? (
                <div className="agent-ask-user-answered-answer">
                  {selectedText && <p>{selectedText}</p>}
                  {hasCustom && (
                    <p>
                      {item.customText}
                      <span className="agent-ask-user-answered-manual">
                        （手填）
                      </span>
                    </p>
                  )}
                </div>
              ) : (
                <p className="agent-ask-user-answered-empty">未作答</p>
              )}
            </div>
          );
        })}
      </div>
    </section>
  );
}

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
