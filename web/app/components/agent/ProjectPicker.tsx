import { useEffect, useRef, useState } from "react";
import {
  CheckIcon,
  ChevronDownIcon,
  FolderIcon,
} from "@heroicons/react/24/outline";

import {
  DEFAULT_PROJECT_LABEL,
  projectDisplayName,
  projectRootHint,
  type TukaProject,
} from "~/components/agent/agent-view";

export function AgentProjectPicker({
  projects,
  selectedProjectId,
  fallbackName = "",
  locked,
  offline = false,
  variant = "compact",
  onSelect,
}: {
  projects: TukaProject[];
  selectedProjectId: string;
  fallbackName?: string;
  locked: boolean;
  offline?: boolean;
  variant?: "compact" | "hero";
  onSelect: (projectId: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const [notice, setNotice] = useState<{ count: number; text: string }>({
    count: 0,
    text: "",
  });
  const rootRef = useRef<HTMLDivElement | null>(null);
  const label = projectDisplayName(projects, selectedProjectId, fallbackName);
  const selected = projects.find((project) => project.id === selectedProjectId);
  const selectedHint = selected ? projectRootHint(selected) : "";
  const offlineUnavailable = offline && projects.length === 0;
  const hint = offlineUnavailable
    ? "当前节点离线，重连或切换节点后可拉取项目列表"
    : selectedProjectId && selected
      ? selectedHint === selected.name
        ? ""
        : selectedHint
      : "使用当前 Tuka 实例的默认目录";

  useEffect(() => {
    if (locked || offlineUnavailable) setOpen(false);
  }, [locked, offlineUnavailable]);

  useEffect(() => {
    if (!open) return;
    const handlePointerDown = (event: PointerEvent) => {
      if (rootRef.current && !rootRef.current.contains(event.target as Node)) {
        setOpen(false);
      }
    };
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setOpen(false);
    };
    document.addEventListener("pointerdown", handlePointerDown);
    document.addEventListener("keydown", handleKeyDown);
    return () => {
      document.removeEventListener("pointerdown", handlePointerDown);
      document.removeEventListener("keydown", handleKeyDown);
    };
  }, [open]);

  const options: Array<{
    id: string;
    name: string;
    hint: string;
  }> = [
    {
      id: "",
      name: DEFAULT_PROJECT_LABEL,
      hint: "使用当前 Tuka 实例的默认目录",
    },
    ...projects.map((project) => ({
      id: project.id,
      name: project.name,
      hint: projectRootHint(project) === project.name ? "" : projectRootHint(project),
    })),
  ];

  return (
    <div
      ref={rootRef}
      className={`agent-project-picker is-${variant} ${
        locked ? "is-locked" : ""
      } ${open ? "is-open" : ""}`}
    >
      {variant === "hero" && (
        <div className="agent-project-hero-copy">
          <span className="agent-project-kicker">项目工作区</span>
          <strong>在哪个项目里开始？</strong>
          <p>对话会绑定到所选项目的代码目录，开始后不能再切换。</p>
        </div>
      )}
      <button
        type="button"
        className="agent-project-trigger"
        onClick={() => {
          if (locked) {
            setNotice((current) => ({
              count: current.count + 1,
              text: "已有对话不能切换项目",
            }));
            return;
          }
          if (offlineUnavailable) {
            setNotice((current) => ({
              count: current.count + 1,
              text: "当前节点离线，暂无法获取项目列表",
            }));
            return;
          }
          setOpen((current) => !current);
        }}
        aria-haspopup={locked || offlineUnavailable ? undefined : "listbox"}
        aria-expanded={open}
        aria-label={locked ? `当前项目：${label}` : "选择项目"}
        title={
          locked
            ? "已有对话不能切换项目"
            : offlineUnavailable
              ? "当前节点离线，暂无法获取项目列表"
              : "选择本次对话所属项目"
        }
        data-testid="agent.project.picker"
      >
        <span className="agent-project-icon" aria-hidden="true">
          <FolderIcon />
        </span>
        <span className="agent-project-copy">
          <span className="agent-project-name">{label}</span>
          {variant === "hero" && hint ? (
            <span className="agent-project-hint">{hint}</span>
          ) : null}
        </span>
        {!locked && <ChevronDownIcon aria-hidden="true" />}
      </button>
      {notice.count > 0 && (
        <span
          key={notice.count}
          className="agent-project-lock-notice"
          role="status"
        >
          {notice.text}
        </span>
      )}
      {open && !locked && (
        <div
          className="agent-project-menu"
          role="listbox"
          aria-label="选择项目"
        >
          <div className="agent-project-menu-label">目标工作区项目</div>
          {options.map((option) => {
            const isSelected = option.id === selectedProjectId;
            return (
              <button
                key={option.id || "default"}
                type="button"
                role="option"
                aria-selected={isSelected}
                className={`agent-project-option ${
                  isSelected ? "is-selected" : ""
                }`}
                onClick={() => {
                  onSelect(option.id);
                  setOpen(false);
                }}
                data-testid={
                  option.id
                    ? `agent.project.option.${option.id}`
                    : "agent.project.option.default"
                }
              >
                <span className="agent-project-icon" aria-hidden="true">
                  <FolderIcon />
                </span>
                <span className="agent-project-option-text">
                  <span className="agent-project-option-name">
                    {option.name}
                  </span>
                  {option.hint ? (
                    <span className="agent-project-option-hint">
                      {option.hint}
                    </span>
                  ) : null}
                </span>
                {isSelected && <CheckIcon aria-hidden="true" />}
              </button>
            );
          })}
          <p className="agent-project-menu-footnote">
            项目目录请在桌面端创建与管理
          </p>
        </div>
      )}
    </div>
  );
}
