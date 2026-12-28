package api

import (
	"context"
	"errors"
	"iter"
	"strings"
	"sync"
	"time"

	"github.com/arloor/tuka/daemon/internal/asynctask"
	"github.com/arloor/tuka/daemon/internal/sessionrun"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/mcpclient"
	"github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"github.com/arloor/tuka/daemon/internal/tools"
	"github.com/arloor/tuka/daemon/internal/workspace"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool/toolconfirmation"
	"google.golang.org/adk/v2/tuka/compactionbridge/continuation"
	"google.golang.org/adk/v2/tuka/compactionbridge/native"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

// RunQuestionContinuations is owned and joined by the daemon, not an answer
// HTTP request. An idle question has no worker, timer, stream or run slot.
func (s *Server) RunQuestionContinuations(ctx context.Context) {
	b := s.cfg.Questions
	if b == nil || b.Store == nil {
		return
	}
	var wg sync.WaitGroup
	defer wg.Wait()
	var busy sync.Map
	workers := make(chan struct{}, max(1, cap(s.admit.slots)))
	for {
		retry := false
		rows, err := b.Store.Records(ctx, "", "")
		if err != nil {
			if ctx.Err() != nil {
				return
			}
			s.cfg.Logger.Error("read durable questions", "error", err)
			retry = true
		}
		for _, r := range rows {
			if r.Phase == hitl.NeedsReview || (r.Ready && r.Phase == hitl.Collecting) {
				continue
			}
			key := r.UserID + "\x00" + r.SessionID
			if _, loaded := busy.LoadOrStore(key, true); loaded {
				continue
			}
			if s.sessionRunning(r.UserID, r.SessionID) {
				busy.Delete(key)
				retry = true
				continue
			}
			select {
			case workers <- struct{}{}:
			default:
				busy.Delete(key)
				continue
			}
			wg.Add(1)
			go func() {
				defer wg.Done()
				again, err := s.continueQuestion(ctx, r)
				if err != nil && ctx.Err() == nil {
					s.cfg.Logger.Warn("reconcile question", "session", r.SessionID, "phase", r.Phase, "error", err)
					again = true
				}
				if again {
					select {
					case <-ctx.Done():
					case <-time.After(time.Second):
					}
				}
				<-workers
				busy.Delete(key)
				s.wakeQuestions()
			}()
		}
		var later <-chan time.Time
		if retry {
			later = time.After(time.Second)
		}
		select {
		case <-ctx.Done():
			return
		case <-s.questionWake:
		case <-later:
		}
	}
}
func (s *Server) wakeQuestions() {
	select {
	case s.questionWake <- struct{}{}:
	default:
	}
}
func (s *Server) continueQuestion(parent context.Context, old hitl.Record) (retry bool, resultErr error) {
	ctx, cancel := context.WithCancel(parent)
	defer cancel()
	guard, ok := s.cfg.Sessions.(interface {
		AcquireRun(string, string, string, context.CancelFunc) (func(), bool)
	})
	if !ok {
		return false, errors.New("resume requires persistent session reservations")
	}
	var attempt sessionrun.Attempt
	var terminal map[string]any
	if c := s.cfg.SessionRuns; c != nil {
		var claimErr error
		attempt, claimErr = c.Claim(ctx, s.runKey(old.UserID, old.SessionID), "resume")
		if claimErr != nil {
			return true, nil
		}
		s.cfg.SessionRuns.Handles.Store(attempt.ID, cancel)
		defer func() {
			status := "completed"
			if resultErr != nil {
				status = "error"
			} else if blocked, _ := s.cfg.Questions.Blocked(context.Background(), old.UserID, old.SessionID); blocked || retry {
				status = hitl.WaitingForUser
			}
			if terminal != nil {
				if reported, ok := terminal["status"].(string); ok && reported != "" {
					status = reported
				}
			}
			if old.Phase == hitl.Stopping && !retry && resultErr == nil {
				status = "cancelled"
			}
			if status == "needs_review" && attempt.Item.ID == "" {
				status = "error"
			}
			if s.finishAttempt(attempt, status, "") && terminal != nil && s.cfg.Events != nil {
				s.runMetadata(terminal, attempt)
				s.cfg.Events.PublishForUser(old.UserID, "run_finished", terminal)
			}
		}()
		if e := c.Start(ctx, attempt); e != nil {
			return true, nil
		}
	}
	release, ok := guard.AcquireRun(s.cfg.AppName, old.UserID, old.SessionID, cancel)
	if !ok {
		return true, nil
	}
	defer release()
	b := s.cfg.Questions
	r, err := b.Store.Lookup(ctx, old.UserID, old.SessionID, old.RequestID)
	if err != nil {
		return false, err
	}
	if r.Phase != old.Phase {
		return false, nil
	}
	stored, err := s.storedSession(ctx, r.UserID, r.SessionID)
	if err != nil {
		return false, err
	}
	ev, err := r.Evidence(stored.Events())
	doneObserve := func() {}
	review := func(reason string) (bool, error) {
		if ctx.Err() != nil {
			return false, ctx.Err()
		}
		if len(ev.Unfinished) > 0 {
			reason += ":" + strings.Join(ev.Unfinished, ", ")
		}
		err := b.Store.Transition(ctx, r, hitl.NeedsReview, reason)
		doneObserve()
		if err == nil && s.cfg.Events != nil {
			r.Reason = reason
			terminal = map[string]any{"sessionId": r.SessionID, "runId": attempt.ID, "status": "needs_review", "requestId": r.RequestID, "reasonCode": reason, "error": ErrorView{Code: "question_needs_review", Message: reviewMessage(r)}}
			if attempt.ID == "" {
				s.cfg.Events.PublishForUser(r.UserID, "run_finished", terminal)
			}
		}
		return false, err
	}
	if err != nil {
		return review("checkpoint_incomplete")
	}
	if r.Phase == hitl.Stopping {
		if ev.ConfirmationID != "" && ev.InputEvent == "" {
			e := session.NewEvent(ctx, r.InvocationID)
			e.Author = "user"
			e.Branch, e.IsolationScope = ev.Branch, ev.IsolationScope
			e.Content = &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{ID: ev.ConfirmationID, Name: toolconfirmation.FunctionCallName, Response: map[string]any{"confirmed": false}}}}}
			if err = s.cfg.Sessions.AppendEvent(ctx, stored, e); err != nil {
				return false, err
			}
		}
		if ev.ResultEvent == "" && ev.ConfirmationID != "" {
			e := session.NewEvent(ctx, r.InvocationID)
			e.Author, e.Branch, e.IsolationScope = ev.Author, ev.Branch, ev.IsolationScope
			e.Content = &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{ID: r.CallID, Name: "ask_user", Response: map[string]any{"status": hitl.StatusCancelled}}}}}
			if err = s.cfg.Sessions.AppendEvent(ctx, stored, e); err != nil {
				return false, err
			}
		}
		return false, b.Store.Transition(ctx, r, hitl.StatusCancelled, "user_cancelled")
	}
	if ev.ConfirmationID == "" || ev.Advanced && ev.ResultEvent == "" {
		return review("checkpoint_incomplete")
	}
	if !r.Ready {
		changed, err := b.Store.Checkpoint(ctx, r, ev.ConfirmationID, ev.ConfirmationEvent)
		if changed && !r.Visible && r.Phase == hitl.Collecting {
			b.NotifyRequested(r.PendingQuestion)
		}
		return false, err
	}
	if r.ConfirmationID != ev.ConfirmationID || r.ConfirmationEvent != ev.ConfirmationEvent {
		return review("checkpoint_changed")
	}
	if r.Phase == hitl.Collecting {
		return false, nil
	}
	// Session ownership and the immutable anchor have been verified. Ask
	// the same recovery policy used by offline replay which effect is safe.
	decision := native.RecoverQuestion(r.CallID, r.Resolution.Status != "", native.Evidence{
		Confirmation: ev.ConfirmationID, Input: ev.InputEvent, Result: ev.ResultEvent,
		Unfinished: len(ev.Unfinished) > 0, Advanced: ev.Advanced, Final: ev.Final,
		UnknownEffect: r.Phase == hitl.Delivered && ev.ResultEvent == "",
	})
	if decision == native.Completed {
		if r.Origin.Channel != "desktop" {
			return review("channel_delivery_unknown")
		}
		return false, b.Store.Transition(ctx, r, hitl.Closed, "")
	}
	if ev.ResultEvent != "" {
		siblings, e := b.Store.Records(ctx, r.UserID, r.SessionID)
		if e != nil {
			return false, e
		}
		for _, other := range siblings {
			if other.RequestID != r.RequestID && other.Ready && other.InvocationID == r.InvocationID && other.CreatedAt > r.CreatedAt {
				return false, b.Store.Transition(ctx, r, hitl.Closed, "next_question")
			}
		}
	}
	switch decision {
	case native.AppendInput:
		// The runner will append the accepted answer once.
	case native.ResumeInput:
		if events := stored.Events(); events.Len() == 0 || events.At(events.Len()-1).ID != ev.InputEvent {
			return review("execution_interrupted")
		}
		ctx = runner.WithPersistedConfirmation(ctx, ev.InputEvent)
	default:
		return review("execution_interrupted")
	}
	live := s.runtime()
	mr, ok := live.Runtimes[r.Origin.Provider]
	if !ok || mr.Runner == nil || SessionProvider(stored, live.DefaultModel) != r.Origin.Provider {
		return review("model_unavailable")
	}
	if roots := workspace.SessionRoots(stored.State(), live.WorkspaceDir); len(roots) > 0 {
		resolved, err := workspace.ResolveRoots(roots, s.cfg.WorkspaceLoader.Denied)
		if err != nil || len(resolved.Missing) > 0 {
			return review("workspace_unavailable")
		}
	}
	if r.Origin.Channel != "desktop" {
		if s.cfg.QuestionChannel == nil || s.cfg.QuestionChannel(ctx, r, nil) != nil {
			return review("channel_unavailable")
		}
	}
	slot, _, ok := s.admit.tryAcquire(time.Now())
	if !ok {
		return true, nil
	}
	defer slot()
	if r.Phase != hitl.Resuming {
		if err = b.Store.Transition(ctx, r, hitl.Resuming, ""); err != nil {
			return false, err
		}
		r.Phase = hitl.Resuming
	}
	ctx = hitl.WithResume(WithAuthScope(ctx, ScopeRemoteClient), r)
	if r.Origin.LocalAdmin && !s.cfg.Headless && r.UserID == s.cfg.DefaultUserID {
		ctx = WithAuthScope(ctx, ScopeLocalAdmin)
	}
	if r.Origin.LocalMCP && !s.cfg.Headless && r.UserID == s.cfg.DefaultUserID && s.cfg.MCP != nil && sessioncatalog.ReducedToolSource(stored) == "" {
		ctx = mcpclient.WithChat(ctx, r.UserID, r.SessionID)
	}
	if sessioncatalog.ReducedToolSource(stored) == "" {
		ctx = s.workFiles(ctx, r.UserID, r.SessionID).Begin(ctx, stored)
	}
	if mr.MainLLM != nil {
		if r.Origin.Model != "" {
			choice := ChatModel{ID: r.Origin.Model, ThinkingLevel: model.ThinkingLevel(r.Origin.Thinking)}
			if choice != bridgeChatDefaults(mr.MainLLM) && !choice.valid(ctx, mr.MainLLM) {
				return review("model_unavailable")
			}
			ctx = mr.MainLLM.WithTurnModel(ctx, choice.ID, choice.ThinkingLevel)
			if mr.MainLLM.ResolveBudget != nil {
				ctx = mr.MainLLM.WithTurnBudget(ctx, mr.MainLLM.ResolveBudget(ctx, choice.ID))
			}
		} else {
			ctx = mr.MainLLM.BindDefault(ctx)
		}
	}
	if m := s.cfg.Async; m != nil && r.Origin.Channel == "desktop" && r.Origin.Async && sessioncatalog.ReducedToolSource(stored) == "" {
		h := r.Origin
		origin := asynctask.Origin{Remote: h.Remote}
		if h.Remote {
			origin.Lease, origin.Revoked = h.AsyncLease, s.asyncRevocation(h.AsyncLease)
		}
		var ar *asynctask.Run
		ctx, ar = m.Bind(ctx, s.asyncOwner(r.UserID, r.SessionID), origin, true, h.Plan)
		defer func() { ar.Finish(ctx.Err() != nil) }()
	}
	var events iter.Seq2[*session.Event, error]
	var observe func(*session.Event)
	var unregister func()
	var turn desktopTurn
	if r.Origin.Channel == "desktop" {
		defer s.cfg.Steer.ClearSession(r.UserID, r.SessionID)
		unregister, _ = s.runs.registerStream(r.UserID, r.SessionID, &activeRun{id: attempt.ID, cancel: cancel})
		turn = desktopTurn{
			server: s, userID: r.UserID, sessionID: r.SessionID, plan: r.Origin.Plan,
			projection: s.projector(), awaitingAnswer: true,
			files: s.workFiles(WithAuthScope(ctx, ScopeRemoteClient), r.UserID, r.SessionID),
		}
		events = turn.events(ctx, mr.Runner, r.Input(), runner.WithYieldUserMessage())
	} else {
		observe, unregister = s.observeExternalRun(r.UserID, r.SessionID, cancel, attempt.ID)
		events = mr.Runner.Run(ctx, r.UserID, r.SessionID, r.Input(), agent.RunConfig{StreamingMode: agent.StreamingModeSSE}, runner.WithYieldUserMessage())
	}
	doneObserve = sync.OnceFunc(unregister)
	defer doneObserve()
	notify := func(name, status string, errView *ErrorView) {
		if s.cfg.Events != nil {
			payload := map[string]any{"sessionId": r.SessionID, "source": r.Origin.Channel, "status": status, "requestId": r.RequestID, "runId": attempt.ID}
			if side := extractSideChatInfo(stored); side != nil {
				payload["parentSessionId"] = side.ParentSessionID
			}
			if errView != nil {
				payload["error"] = errView
			}
			if name == "run_finished" && attempt.ID != "" {
				terminal = payload
				return
			}
			s.runMetadata(payload, attempt)
			s.cfg.Events.PublishForUser(r.UserID, name, payload)
		}
	}
	notify("run_started", "running", nil)
	var answer string
	for e, err := range events {
		if err != nil {
			if ctx.Err() != nil {
				return false, ctx.Err()
			}
			view := classifyError(err)
			s.cfg.Logger.ErrorContext(ctx, "Resumed question run failed",
				"session_id", r.SessionID,
				"request_id", r.RequestID,
				"phase", r.Phase,
				"error_code", view.Code,
				"retryable", view.Retryable,
				"error", err,
			)
			if r.Phase == hitl.Delivered {
				s.closeInterruptedToolCalls(ctx, r.UserID, r.SessionID)
				if transErr := b.Store.Transition(ctx, r, hitl.Closed, "run_failed"); transErr != nil {
					return false, transErr
				}
				if view.Code == string(contracts.ErrCancelled) {
					s.runs.clearLastError(r.UserID, r.SessionID)
					doneObserve()
					notify("run_finished", "cancelled", nil)
				} else {
					s.runs.setLastError(r.UserID, r.SessionID, view)
					doneObserve()
					notify("run_finished", "error", &view)
				}
				return false, nil
			}
			return review("resume_failed")
		}
		if e == nil {
			continue
		}
		p, err := b.Park(ctx, r.UserID, r.SessionID, e)
		if err != nil {
			return false, err
		}
		turn.paused = turn.paused || p
		if observe != nil {
			observe(e)
		}
		if e.Partial || continuation.Pending(e) || e.Content == nil {
			continue
		}
		for _, p := range e.Content.Parts {
			if p != nil && p.FunctionResponse != nil && p.FunctionResponse.ID == r.CallID && p.FunctionResponse.Name == "ask_user" && r.Phase == hitl.Resuming {
				if p.FunctionResponse.Response["status"] != r.Resolution.Status {
					return review("invalid_tool_result")
				}
				if err = b.Store.Transition(ctx, r, hitl.Delivered, ""); err != nil {
					return false, err
				}
				r.Phase = hitl.Delivered
				turn.awaitingAnswer = false
			}
		}
		if text := finalAnswerText(e.Content); e.Content.Role == "model" && text != "" {
			answer = text
		}
	}
	if err = ctx.Err(); err != nil {
		return false, err
	}
	if r.Phase != hitl.Delivered {
		return review("answer_not_delivered")
	}
	if r.Origin.Channel != "desktop" && answer != "" && !turn.paused {
		if err = s.cfg.QuestionChannel(ctx, r, &answer); err != nil {
			return review("channel_delivery_unknown")
		}
	}
	if err = b.Store.Transition(ctx, r, hitl.Closed, ""); err != nil {
		return false, err
	}
	s.runs.clearLastError(r.UserID, r.SessionID)
	doneObserve()
	status := "completed"
	if turn.paused {
		status = hitl.WaitingForUser
	}
	notify("run_finished", status, nil)
	return false, nil
}

func (s *Server) addContinuation(ctx context.Context, payload map[string]any, user, sid string) error {
	b := s.cfg.Questions
	if b == nil {
		return nil
	}
	if b.Store == nil {
		if q := b.PendingForSession(user, sid); q != nil {
			payload["pendingQuestion"] = q
		}
		return nil
	}
	rows, err := b.Store.Records(ctx, user, sid)
	if err != nil {
		return err
	}
	for i := len(rows) - 1; i >= 0; i-- {
		r := rows[i]
		if r.Phase == hitl.Collecting && r.Visible {
			payload["pendingQuestion"] = r.PendingQuestion
		}
		if r.Phase == hitl.NeedsReview {
			view := ErrorView{Code: "question_needs_review", Message: reviewMessage(r)}
			payload["lastRunError"] = view
			payload["error"] = view
		}
		if r.Phase == hitl.Accepted && r.Resolution.Status != "" {
			items, _ := payload["earlyToolResults"].([]EarlyToolResult)
			payload["earlyToolResults"] = append(items, EarlyToolResult{Name: "ask_user", InvocationID: r.InvocationID, CallID: r.CallID, Result: tools.QuestionOutput(r.Resolution)})
		}
		payload["questionContinuation"] = map[string]any{"status": r.Phase, "reasonCode": r.Reason, "requestId": r.RequestID, "question": r.PendingQuestion, "answers": r.Resolution.Answers}
		break
	}
	return nil
}

func reviewMessage(r hitl.Record) string {
	code, unfinished, _ := strings.Cut(r.Reason, ":")
	reason := map[string]string{
		"channel_delivery_unknown": "无法确认结果是否已送达原聊天，不会重复发送。",
		"workspace_unavailable":    "原工作区不可用。",
		"channel_unavailable":      "原聊天连接或权限已变更。",
		"model_unavailable":        "原模型不可用。",
		"checkpoint_incomplete":    "提问时并行执行的操作未能确认完成。",
		"execution_interrupted":    "执行已中断，后续操作可能已生效。",
		"resume_failed":            "恢复执行时发生错误，未能确认答复已送达模型。",
		"answer_not_delivered":     "未能确认答复已送达模型。",
	}[code]
	if reason == "" {
		reason = "无法确认执行进度。"
	}
	if r.Resolution.Status != "" {
		reason = "你的答复已保存。" + reason
	}
	if unfinished != "" {
		reason += "尚无结果的工具：" + unfinished + "。"
	}
	return reason + "请核对后发送新指令继续，不会自动重试。"
}
