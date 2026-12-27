package api

import (
	"context"
	"errors"
	"net/http"
	"time"

	"github.com/arloor/tuka/daemon/internal/contextcompact"
	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/sessionrun"
	"google.golang.org/adk/v2/platform"
	"google.golang.org/adk/v2/session"
)

// ManualCompactionController validates and executes user-initiated context
// compaction on an idle session.
type ManualCompactionController interface {
	HasCompactableHistory(session.Session) bool
	Prepare(ctx context.Context, sess session.Session) (contextcompact.ManualCompactionPlan, error)
	Execute(ctx context.Context, plan contextcompact.ManualCompactionPlan) contextcompact.ManualCompactionResult
}

func manualCompactionEventView(
	attemptID, eventID, status, summaryText string,
	budgetBefore, budgetAfter, eventCount int,
) EventView {
	viewID := attemptID
	if status == contracts.CompactionStatusCompleted && eventID != "" {
		viewID = eventID
	}
	details := map[string]any{
		"trigger": contracts.CompactionTriggerManual,
	}
	if budgetBefore > 0 {
		details["budgetBefore"] = budgetBefore
	}
	if budgetAfter > 0 {
		details["budgetAfter"] = budgetAfter
	}
	if eventCount > 0 {
		details["eventCount"] = eventCount
	}
	return EventView{
		ID:           viewID,
		ResponseID:   attemptID,
		InvocationID: attemptID,
		Author:       "system",
		Partial:      status == contracts.CompactionStatusCompacting,
		Timestamp:    time.Now().UTC().Format(time.RFC3339Nano),
		Parts: []EventPart{{
			Type:   "compaction",
			CallID: attemptID,
			Status: status,
			Text:   summaryText,
			Result: details,
		}},
	}
}

func (s *Server) compactSession(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok {
		return
	}
	sessionID := request.PathValue("sessionID")
	if !safeIdentity.MatchString(sessionID) {
		writeError(w, http.StatusNotFound, "not_found", "会话不存在")
		return
	}
	if s.cfg.ManualCompaction == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "当前服务未启用上下文压缩")
		return
	}
	var cmd sessionrun.Command
	var rec sessionrun.Receipt
	if request.ContentLength != 0 && s.runsEnabled() {
		if decodeJSON(request.Body, 4096, &cmd) != nil {
			runError(w, sessionrun.Conflict("invalid_argument"))
			return
		}
		cmd.Namespace = "client"
		cmd.Action = "manual_compaction"
		k := s.runKey(userID, sessionID)
		var first bool
		var e error
		rec, _, first, e = s.cfg.SessionRuns.Reserve(request.Context(), k, cmd)
		if e != nil {
			runError(w, e)
			return
		}
		if !first {
			if rec.State == "started" {
				writeJSON(w, 202, map[string]any{"ok": true, "sessionId": sessionID, "runId": rec.Run, "status": contracts.CompactionStatusCompacting})
			} else {
				runError(w, sessionrun.Conflict(rec.State))
			}
			return
		}
		defer func() {
			state := "rejected"
			if rec.Run != "" {
				state = "started"
			}
			if e := s.cfg.SessionRuns.Resolve(context.Background(), k, cmd, rec, state); e != nil {
				s.cfg.Logger.Error("compact receipt", "error", e)
			}
		}()
	}
	if blocked, err := s.cfg.Questions.Blocked(request.Context(), userID, sessionID); err != nil || blocked || s.cfg.Questions != nil && s.cfg.Questions.PendingForSession(userID, sessionID) != nil {
		writeError(w, http.StatusConflict, "session_busy", "当前会话正在等待你的确认，请先处理后再压缩上下文")
		return
	}

	releaseTurn, acquired := s.turns.tryAcquire(userID, sessionID)
	if !acquired {
		writeError(w, http.StatusConflict, "session_busy", "会话正在运行中，请等待当前任务结束后再压缩上下文")
		return
	}

	stored, lookupErr := s.storedSession(request.Context(), userID, sessionID)
	if lookupErr != nil {
		releaseTurn()
		s.writeSessionLookupError(w, "compact session lookup", lookupErr)
		return
	}
	sideChatParentID := ""
	if sc := extractSideChatInfo(stored); sc != nil {
		sideChatParentID = sc.ParentSessionID
	}

	plan, prepErr := s.cfg.ManualCompaction.Prepare(request.Context(), stored)
	if prepErr != nil {
		releaseTurn()
		switch {
		case errors.Is(prepErr, contextcompact.ErrNothingToCompact):
			writeError(w, http.StatusConflict, "nothing_to_compact", "当前会话暂无可压缩的新对话内容")
		case errors.Is(prepErr, contextcompact.ErrPendingInteractiveRequest):
			writeError(w, http.StatusConflict, "session_busy", "当前会话存在待确认的操作，请先处理后再压缩上下文")
		case errors.Is(prepErr, contextcompact.ErrCompactionUnavailable):
			writeError(w, http.StatusBadRequest, "compaction_unavailable", "当前会话的模型未启用上下文压缩")
		default:
			s.internalError(w, "prepare manual compaction", prepErr)
		}
		return
	}

	releaseSlot, admitted := s.admit.acquireHTTP(w)
	if !admitted {
		releaseTurn()
		return
	}
	runCtx, cancel := context.WithTimeout(s.cfg.DaemonContext, contextcompact.DefaultTimeout)
	releaseRun := func() {}
	if guard, ok := s.cfg.Sessions.(interface {
		AcquireRun(string, string, string, context.CancelFunc) (func(), bool)
	}); ok {
		release, ok := guard.AcquireRun(s.cfg.AppName, userID, sessionID, cancel)
		if !ok {
			cancel()
			releaseSlot()
			releaseTurn()
			writeError(w, http.StatusConflict, "session_busy", "会话正在运行中，请等待当前任务结束后再压缩上下文")
			return
		}
		releaseRun = release
	}

	if blocked, err := s.cfg.Questions.Blocked(runCtx, userID, sessionID); err != nil || blocked {
		releaseRun()
		cancel()
		releaseSlot()
		releaseTurn()
		writeError(w, 409, "session_busy", "请先处理当前提问")
		return
	}
	var attempt sessionrun.Attempt
	if c := s.cfg.SessionRuns; c != nil {
		var err error
		attempt, err = c.Claim(runCtx, s.runKey(userID, sessionID), "manual_compaction", cmd)
		if err == nil {
			s.cfg.SessionRuns.Handles.Store(attempt.ID, cancel)
			err = c.Start(runCtx, attempt)
			if err != nil {
				s.finishAttempt(attempt, "cancelled", "")
			}
		}
		if err != nil {
			releaseRun()
			cancel()
			releaseSlot()
			releaseTurn()
			runError(w, err)
			return
		}
		rec.Run = attempt.ID
		s.runChanged(attempt.Key)
	}
	unregister, appendEvent := s.runs.registerStream(userID, sessionID, &activeRun{id: attempt.ID, cancel: cancel, disallowSteer: true})
	attemptID := "compaction:manual:" + platform.NewUUID(runCtx)
	appendEvent(manualCompactionEventView(
		attemptID,
		"",
		contracts.CompactionStatusCompacting,
		"",
		plan.BudgetBefore,
		0,
		plan.EventCount,
	))

	if s.cfg.Events != nil {
		startPayload := map[string]any{
			"sessionId": sessionID,
			"source":    "manual_compaction", "runId": attempt.ID,
		}
		if sideChatParentID != "" {
			startPayload["parentSessionId"] = sideChatParentID
		}
		s.runMetadata(startPayload, attempt)
		s.cfg.Events.PublishForUser(userID, "run_started", startPayload)
	}

	go func() {
		runFinishStatus := "completed"
		var runFinishErr *ErrorView
		res := s.cfg.ManualCompaction.Execute(runCtx, plan)
		switch {
		case res.Compacted:
			appendEvent(manualCompactionEventView(attemptID, res.EventID, contracts.CompactionStatusCompleted,
				res.SummaryText, res.BudgetBefore, res.BudgetAfter, res.EventCount))
		case errors.Is(runCtx.Err(), context.Canceled) || errors.Is(res.Err, context.Canceled):
			runFinishStatus = "cancelled"
		default:
			var view ErrorView
			switch {
			case errors.Is(res.Err, contextcompact.ErrNoCompactionSavings):
				view = ErrorView{Code: "no_compaction_savings", Message: "摘要未减少上下文用量，已保留原始对话"}
			case res.Declined:
				view = ErrorView{Code: "nothing_to_compact", Message: "当前会话暂无可压缩的新对话内容"}
			case res.Raced:
				view = ErrorView{Code: "session_busy", Message: "压缩过程中会话状态发生变化，已取消本次压缩", Retryable: true}
			default:
				view = classifyError(res.Err)
				if view.Code == string(contracts.ErrInternal) {
					view.Message = "手动压缩上下文失败，请稍后重试"
				}
			}
			runFinishStatus = "error"
			runFinishErr = &view
			s.runs.setLastError(userID, sessionID, view)
			appendEvent(manualCompactionEventView(attemptID, "", contracts.CompactionStatusFailed,
				"", res.BudgetBefore, 0, res.EventCount))
		}

		// Release all locks before notifying clients so queued messages or
		// session reloads never race with this compaction run.
		unregister()
		releaseSlot()
		releaseRun()
		releaseTurn()
		cancel()
		if attempt.ID != "" {
			code := ""
			outcome := runFinishStatus
			if runFinishErr != nil {
				code = runFinishErr.Code
				if code == "nothing_to_compact" || code == "no_compaction_savings" {
					outcome = "completed"
				}
			}
			if !s.finishAttempt(attempt, outcome, code) {
				return
			}
		}
		if s.cfg.Events != nil {
			if res.Compacted {
				updatedPayload := map[string]any{
					"sessionId":    sessionID,
					"reason":       "manual_compaction",
					"budgetBefore": res.BudgetBefore,
					"budgetAfter":  res.BudgetAfter,
				}
				if sideChatParentID != "" {
					updatedPayload["parentSessionId"] = sideChatParentID
				}
				s.cfg.Events.PublishForUser(userID, "session_updated", updatedPayload)
			}
			payload := map[string]any{
				"sessionId": sessionID,
				"source":    "manual_compaction", "runId": attempt.ID,
				"status": runFinishStatus,
			}
			if sideChatParentID != "" {
				payload["parentSessionId"] = sideChatParentID
			}
			if runFinishErr != nil {
				payload["error"] = runFinishErr
			}
			s.runMetadata(payload, attempt)
			s.cfg.Events.PublishForUser(userID, "run_finished", payload)
		}
	}()

	writeJSON(w, http.StatusAccepted, map[string]any{
		"runId": attempt.ID, "ok": true,
		"sessionId":    sessionID,
		"status":       contracts.CompactionStatusCompacting,
		"budgetBefore": plan.BudgetBefore,
		"eventCount":   plan.EventCount,
	})
}
