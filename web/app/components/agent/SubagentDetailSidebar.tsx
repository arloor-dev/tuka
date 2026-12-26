import { useContext, useEffect, useMemo, useRef, useState } from "react";
import {
  ArrowTopRightOnSquareIcon,
  CheckIcon,
  ClipboardDocumentIcon,
  ComputerDesktopIcon,
  ExclamationTriangleIcon,
  GlobeAltIcon,
  StopIcon,
  XMarkIcon,
} from "@heroicons/react/24/outline";
import {
  StreamingMarkdown,
  TukaAssetContext,
  copyTextToClipboard,
  type ToolExecution,
  type ViewedImage,
} from "~/components/agent/agent-view";
import { TukaAssetImage } from "~/components/agent/TukaAssetImage";
import { tukaFetch } from "~/lib/tuka-client";
import {
  browserDisplayName,
  browserModeDisplayName,
  buildSubagentExecutionView,
  isSubagentScreenshotStep,
  normalizeScreenshotPathKey,
  platformDisplayName,
  type SubagentStep,
} from "~/components/agent/subagent-utils";

function SubagentCopyButton({ text, label = "复制" }: { text: string; label?: string }) {
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<number | null>(null);

  useEffect(
    () => () => {
      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    },
    []
  );

  const handleCopy = async () => {
    const ok = await copyTextToClipboard(text);
    if (!ok) return;
    setCopied(true);
    if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    timerRef.current = window.setTimeout(() => {
      setCopied(false);
      timerRef.current = null;
    }, 1500);
  };

  return (
    <button
      type="button"
      className={`agent-subagent-copy-btn ${copied ? "is-copied" : ""}`}
      onClick={() => void handleCopy()}
      title={copied ? "已复制" : label}
      aria-label={copied ? "已复制" : label}
    >
      {copied ? <CheckIcon aria-hidden="true" /> : <ClipboardDocumentIcon aria-hidden="true" />}
      <span>{copied ? "已复制" : label}</span>
    </button>
  );
}

export function SubagentDetailSidebar({
  execution,
  taskLabels,
  liveSteps,
  sessionRunning,
  onClose,
  onOpenGallery,
}: {
  execution: ToolExecution;
  taskLabels: Record<string, string>;
  liveSteps: Map<number, SubagentStep> | undefined;
  sessionRunning: boolean;
  onClose: () => void;
  onOpenGallery: (images: ViewedImage[], initialIndex: number) => void;
}) {
  const { target, sessionId } = useContext(TukaAssetContext);
  const [stopping, setStopping] = useState(false);
  const [stopError, setStopError] = useState<string | null>(null);
  const view = useMemo(
    () => buildSubagentExecutionView(execution, liveSteps, sessionRunning, taskLabels),
    [execution, liveSteps, sessionRunning, taskLabels]
  );

  useEffect(() => {
    setStopping(false);
    setStopError(null);
  }, [view.activeBackgroundTaskId, view.status]);

  const handleStopBackground = async () => {
    if (!target || !sessionId || !view.activeBackgroundTaskId || stopping) return;
    setStopping(true);
    setStopError(null);
    try {
      const response = await tukaFetch(
        target,
        `sessions/${encodeURIComponent(sessionId)}/async-tasks/${encodeURIComponent(view.activeBackgroundTaskId)}/cancel`,
        { method: "POST" }
      );
      if (!response.ok) {
        setStopping(false);
        setStopError("停止失败，请重试");
      }
    } catch {
      setStopping(false);
      setStopError("停止失败，请重试");
    }
  };

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        onClose();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [onClose]);

  const openShot = (shotPath: string, fallbackAlt: string) => {
    const targetKey = normalizeScreenshotPathKey(shotPath);
    const idx = view.galleryImages.findIndex(
      (img) => normalizeScreenshotPathKey(img.src) === targetKey
    );
    if (idx >= 0) {
      onOpenGallery(view.galleryImages, idx);
    } else {
      onOpenGallery([{ src: shotPath, alt: fallbackAlt }], 0);
    }
  };

  return (
    <>
      <button
        type="button"
        className="agent-subagent-backdrop"
        aria-label="关闭子代理详情"
        onClick={onClose}
      />
      <aside
        className="agent-subagent-sidebar"
        aria-label={`${view.title}详情`}
        data-testid="agent-subagent-sidebar"
      >
        <header className="agent-subagent-sidebar-head">
          <div className="agent-subagent-sidebar-title-group">
            <span className="agent-subagent-icon-badge" aria-hidden="true">
              {view.isComputer ? <ComputerDesktopIcon /> : <GlobeAltIcon />}
            </span>
            <h2>{view.title}</h2>
            <span className={`agent-subagent-pill is-${view.status}`}>
              {view.status === "running" && (
                <span className="agent-live-dot" aria-hidden="true" />
              )}
              {view.status === "completed" && <CheckIcon aria-hidden="true" />}
              {view.status === "interrupted" && <StopIcon aria-hidden="true" />}
              {(view.status === "expired" || view.status === "error" || view.status === "partial") && (
                <ExclamationTriangleIcon aria-hidden="true" />
              )}
              <span>{view.statusLabel}</span>
            </span>
            {view.stepsCount !== null && (
              <span className="agent-subagent-step-chip">{view.stepsCount} 步</span>
            )}
          </div>
          <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
            {view.activeBackgroundTaskId && target && sessionId && (
              <button
                type="button"
                className="agent-subagent-copy-btn"
                disabled={stopping || view.activeBackgroundStatus === "cancelling"}
                onClick={() => void handleStopBackground()}
                title="停止后台子代理"
              >
                <StopIcon aria-hidden="true" />
                <span>
                  {stopping || view.activeBackgroundStatus === "cancelling"
                    ? "停止中…"
                    : "停止"}
                </span>
              </button>
            )}
            <button
              type="button"
              className="agent-subagent-close-btn"
              onClick={onClose}
              aria-label="关闭子代理详情"
              title="关闭（Esc）"
            >
              <XMarkIcon aria-hidden="true" />
            </button>
          </div>
        </header>

        <div className="agent-subagent-sidebar-body">
          {stopError && (
            <section className="agent-subagent-banner is-danger" role="alert">
              <div className="agent-subagent-banner-head">
                <ExclamationTriangleIcon aria-hidden="true" />
                <span>{stopError}</span>
              </div>
            </section>
          )}
          {view.task && (
            <section className="agent-subagent-section">
              <div className="agent-subagent-section-head">
                <span>任务目标</span>
                <SubagentCopyButton text={view.task} label="复制" />
              </div>
              <div className="agent-subagent-section-body agent-subagent-task-text">
                {view.task}
              </div>
            </section>
          )}

          {view.isComputer ? (
            (view.platform || view.targetApp || view.targetTitle || view.windowId !== null) && (
              <section className="agent-subagent-section agent-subagent-env-card">
                <div className="agent-subagent-meta-pills">
                  {view.platform && (
                    <span className="agent-subagent-meta-tag is-primary">
                      {platformDisplayName(view.platform)}
                    </span>
                  )}
                  {view.targetApp && (
                    <span className="agent-subagent-meta-tag">{view.targetApp}</span>
                  )}
                  {view.windowId !== null && (
                    <span className="agent-subagent-meta-tag is-mono">
                      window #{view.windowId}
                    </span>
                  )}
                </div>
                {view.targetTitle && (
                  <p className="agent-subagent-page-title">{view.targetTitle}</p>
                )}
              </section>
            )
          ) : (
            (view.browser ||
              view.profile ||
              view.mode ||
              view.tabGroup ||
              view.pageTitle ||
              view.currentUrl) && (
              <section className="agent-subagent-section agent-subagent-env-card">
                <div className="agent-subagent-meta-pills">
                  {view.browser && (
                    <span className="agent-subagent-meta-tag is-primary">
                      {browserDisplayName(view.browser)}
                    </span>
                  )}
                  {view.profile && (
                    <span className="agent-subagent-meta-tag">{view.profile}</span>
                  )}
                  {view.mode && (
                    <span className="agent-subagent-meta-tag">
                      {browserModeDisplayName(view.mode)}
                    </span>
                  )}
                  {view.tabGroup && (
                    <span className="agent-subagent-meta-tag">
                      标签组: {view.tabGroup}
                    </span>
                  )}
                </div>
                {view.pageTitle && (
                  <p className="agent-subagent-page-title">{view.pageTitle}</p>
                )}
                {view.currentUrl && (
                  <div className="agent-subagent-url-row">
                    <span className="agent-subagent-url-text" title={view.currentUrl}>
                      {view.shortUrl || view.currentUrl}
                    </span>
                    <SubagentCopyButton text={view.currentUrl} label="复制" />
                    {/^https?:\/\//i.test(view.currentUrl) && (
                      <a
                        className="agent-subagent-open-link"
                        href={view.currentUrl}
                        target="_blank"
                        rel="noreferrer noopener"
                        title="在新标签页打开"
                        aria-label="在新标签页打开当前页面"
                      >
                        <ArrowTopRightOnSquareIcon aria-hidden="true" />
                      </a>
                    )}
                  </div>
                )}
              </section>
            )
          )}

          {view.resolvedSteps.length > 0 && (
            <section className="agent-subagent-section">
              <div className="agent-subagent-section-head">
                <span>执行轨迹</span>
                <span className="agent-subagent-count">{view.resolvedSteps.length} 步</span>
              </div>
              <ol className="agent-subagent-steps">
                {view.resolvedSteps.map((step) => {
                  const hasShot =
                    isSubagentScreenshotStep(step.action) && Boolean(step.screenshotPath);
                  const stepLabel = `第 ${String(step.step).padStart(2, "0")} 步 · ${step.action}`;
                  return (
                    <li key={step.step} className="agent-subagent-step-row">
                      <span className="agent-subagent-step-num">
                        {String(step.step).padStart(2, "0")}
                      </span>
                      <div className="agent-subagent-step-content">
                        <div className="agent-subagent-step-action">{step.action}</div>
                        {hasShot && step.screenshotPath && (
                          <button
                            type="button"
                            className="agent-subagent-shot-button"
                            onClick={() => openShot(step.screenshotPath!, stepLabel)}
                            aria-label={`${stepLabel}，点击查看大图`}
                            title="点击查看大图"
                          >
                            <TukaAssetImage
                              className="agent-subagent-shot-img"
                              rawSource={step.screenshotPath}
                              target={target}
                              sessionId={sessionId}
                              thumbnailWidth={640}
                              alt={stepLabel}
                            />
                          </button>
                        )}
                      </div>
                    </li>
                  );
                })}
              </ol>
            </section>
          )}

          {view.errorText ? (
            <section
              className={`agent-subagent-banner ${
                view.status === "interrupted" ? "is-warning" : "is-danger"
              }`}
            >
              <div className="agent-subagent-banner-head">
                {view.status === "interrupted" ? (
                  <StopIcon aria-hidden="true" />
                ) : (
                  <ExclamationTriangleIcon aria-hidden="true" />
                )}
                <span>
                  {view.status === "interrupted"
                    ? "任务已停止（工具返回前被中止，可能已部分执行）"
                    : "子代理执行失败"}
                </span>
              </div>
              <p className="agent-subagent-banner-detail">{view.errorText}</p>
            </section>
          ) : view.summary ? (
            <section className="agent-subagent-section">
              <div className="agent-subagent-section-head">
                <span>执行总结</span>
                <SubagentCopyButton text={view.summary} label="复制" />
              </div>
              <div className="agent-subagent-section-body agent-subagent-summary-md">
                <StreamingMarkdown text={view.summary} streaming={false} />
              </div>
            </section>
          ) : view.status !== "running" ? (
            <div className="agent-subagent-empty-result">
              执行已结束，未收到返回结果。
            </div>
          ) : null}

          {view.remainingScreenshots.length > 0 && (
            <section className="agent-subagent-section">
              <div className="agent-subagent-section-head">
                <span>页面截图（{view.remainingScreenshots.length}）</span>
              </div>
              <div className="agent-subagent-gallery">
                {view.remainingScreenshots.map((shotPath, idx) => {
                  const fileName =
                    shotPath.replace(/\\/g, "/").split("/").pop() ||
                    `页面截图 ${idx + 1}`;
                  return (
                    <button
                      key={`${shotPath}-${idx}`}
                      type="button"
                      className="agent-subagent-shot-button"
                      onClick={() => openShot(shotPath, fileName)}
                      aria-label={`${fileName}，点击查看大图`}
                      title="点击查看大图"
                    >
                      <TukaAssetImage
                        className="agent-subagent-shot-img"
                        rawSource={shotPath}
                        target={target}
                        sessionId={sessionId}
                        thumbnailWidth={640}
                        alt={fileName}
                      />
                    </button>
                  );
                })}
              </div>
            </section>
          )}
        </div>
      </aside>
    </>
  );
}
