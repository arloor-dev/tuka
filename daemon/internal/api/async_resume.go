package api

import (
	"cmp"
	"context"
	"errors"
	"slices"
	"sync"
	"time"

	"github.com/arloor/tuka/daemon/internal/asynctask"
	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/mcpclient"
	"github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"github.com/arloor/tuka/daemon/internal/workspace"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/runner"
)

type autoRun struct {
	cancel context.CancelFunc
	done   chan struct{}
}

const interruptedToolCleanupTimeout = 10 * time.Second

// Block new wakes until the foreground turn releases its reservation. Only
// preempt automatic runs; another foreground request still conflicts immediately.
func (s *Server) acquireForeground(ctx context.Context, user, id string) (func(), bool) {
	if ctx.Err() != nil {
		return nil, false
	}
	if s.cfg.Async == nil {
		return s.turns.tryAcquire(user, id)
	}
	o := s.asyncOwner(user, id)
	s.autoMu.Lock()
	if s.inputs == nil {
		s.inputs = map[asynctask.Owner]int{}
	}
	s.inputs[o]++
	run := s.automatic[o]
	s.autoMu.Unlock()
	leave := func() {
		s.autoMu.Lock()
		defer s.autoMu.Unlock()
		s.inputs[o]--
		if s.inputs[o] == 0 {
			delete(s.inputs, o)
		}
	}
	if run != nil {
		run.cancel()
		// Allow the runner to drain in addition to the detached cleanup write.
		wait, cancel := context.WithTimeout(ctx, interruptedToolCleanupTimeout+5*time.Second)
		defer cancel()
		select {
		case <-run.done:
		case <-wait.Done():
			leave()
			return nil, false
		}
	}
	if ctx.Err() == nil {
		if release, ok := s.turns.tryAcquire(user, id); ok {
			return func() { release(); leave() }, true
		}
	}
	leave()
	return nil, false
}
func (s *Server) dispatchAsync(ctx context.Context) {
	tick := time.NewTicker(500 * time.Millisecond)
	defer tick.Stop()
	var wg sync.WaitGroup
	defer wg.Wait()
	for {
		select {
		case <-ctx.Done():
			return
		case <-tick.C:
		}
		for _, w := range s.cfg.Async.Due() {
			o := w.Owner
			s.autoMu.Lock()
			if s.inputs[o] != 0 || s.automatic[o] != nil {
				s.autoMu.Unlock()
				continue
			}
			if s.automatic == nil {
				s.automatic = map[asynctask.Owner]*autoRun{}
			}
			runCtx, cancel := context.WithTimeout(ctx, 10*time.Minute)
			run := &autoRun{cancel, make(chan struct{})}
			s.automatic[o] = run
			s.autoMu.Unlock()
			wg.Go(func() {
				defer func() { cancel(); s.autoMu.Lock(); delete(s.automatic, o); close(run.done); s.autoMu.Unlock() }()
				s.resumeAsync(runCtx, cancel, w)
			})
		}
	}
}
func (s *Server) resumeAsync(ctx context.Context, cancel context.CancelFunc, w asynctask.Wake) {
	m := s.cfg.Async
	o := w.Owner
	user, id := o.User, o.Session
	origin := w.Origin
	passive := func() { m.Passive(o, w.UserEvent) }
	release, ok := s.turns.tryAcquire(user, id)
	if !ok {
		return
	}
	defer release()
	guard, ok := s.cfg.Sessions.(interface {
		AcquireRun(string, string, string, context.CancelFunc) (func(), bool)
	})
	if !ok {
		passive()
		return
	}
	unlock, ok := guard.AcquireRun(o.App, user, id, cancel)
	if !ok {
		return
	}
	unlock = sync.OnceFunc(unlock)
	defer unlock()
	if blocked, err := s.cfg.Questions.Blocked(ctx, user, id); err != nil || blocked {
		return
	}
	if b := s.cfg.Questions; b != nil && b.Store != nil {
		qs, err := b.Store.Records(ctx, user, id)
		if err != nil {
			return
		}
		for _, q := range qs {
			if q.Phase == hitl.NeedsReview {
				passive()
				return
			}
		}
	}
	stored, err := s.storedSession(ctx, user, id)
	if ctx.Err() != nil {
		return
	}
	if err != nil || asynctask.LatestInput(stored) != w.UserEvent || sessioncatalog.ReducedToolSource(stored) != "" || m.Archived(ctx, o) {
		passive()
		return
	}
	live := s.runtime()
	mr, ok := live.Runtimes[origin.Provider]
	if !ok || mr.Runner == nil || SessionProvider(stored, live.DefaultModel) != origin.Provider {
		passive()
		return
	}
	roots := workspace.SessionRoots(stored.State(), live.WorkspaceDir)
	if !slices.Equal(roots, origin.Roots) {
		passive()
		return
	}
	if len(roots) > 0 {
		resolved, err := workspace.ResolveRoots(roots, s.cfg.WorkspaceLoader.Denied)
		if err != nil || len(resolved.Missing) > 0 {
			passive()
			return
		}
	}
	if origin.Remote {
		if origin.Revoked == nil {
			passive()
			return
		}
		select {
		case <-origin.Revoked:
			passive()
			return
		default:
		}
		go func() {
			select {
			case <-ctx.Done():
			case <-origin.Revoked:
				cancel()
			}
		}()
	}
	ctx = WithAuthScope(ctx, ScopeRemoteClient)
	if origin.LocalAdmin && !s.cfg.Headless && user == s.cfg.DefaultUserID {
		ctx = WithAuthScope(ctx, ScopeLocalAdmin)
	}
	if origin.LocalMCP && !s.cfg.Headless && user == s.cfg.DefaultUserID && s.cfg.MCP != nil {
		ctx = mcpclient.WithChat(ctx, user, id)
	}
	ctx = hitl.WithMode(ctx, hitl.ModeInteractive)
	ctx = hitl.WithOrigin(ctx, hitl.Origin{Channel: "desktop", Provider: origin.Provider, Model: origin.Model, Thinking: origin.Thinking, LocalAdmin: origin.LocalAdmin, LocalMCP: origin.LocalMCP, Async: true, Remote: origin.Remote, AsyncLease: origin.Lease})
	ctx = s.workFiles(ctx, user, id).Begin(ctx, stored)
	if llm := mr.MainLLM; llm != nil {
		choice := ChatModel{ID: origin.Model, ThinkingLevel: model.ThinkingLevel(origin.Thinking)}
		current := SessionChatModel(stored)
		if current.ID == "" {
			current = bridgeChatDefaults(llm)
		}
		if current != choice || choice != bridgeChatDefaults(llm) && !choice.valid(ctx, llm) {
			passive()
			return
		}
		ctx = llm.WithTurnModel(ctx, choice.ID, choice.ThinkingLevel)
		if llm.ResolveBudget != nil {
			ctx = llm.WithTurnBudget(ctx, llm.ResolveBudget(ctx, choice.ID))
		}
	}
	slot, _, ok := s.admit.tryAcquire(time.Now())
	if !ok {
		return
	}
	defer slot()
	if ctx.Err() != nil || !m.Claim(w) {
		return
	}
	ctx, r := m.Bind(ctx, o, origin, true, false)
	r.Auto = true
	r.UserEvent = w.UserEvent
	r.Wakes = w.Wakes + 1
	observe, unregister := s.ObserveExternalRun(user, id, cancel)
	started := time.Now()
	logger := s.cfg.Logger.With("session_id", id, "run_id", r.ID, "provider", origin.Provider, "wake", r.Wakes)
	logger.InfoContext(ctx, "async_resume_started")
	notify := func(name, status string, failure *ErrorView) {
		if s.cfg.Events != nil {
			payload := map[string]any{"sessionId": id, "source": "async_task", "runId": r.ID, "status": status}
			if failure != nil {
				payload["error"] = failure
			}
			if side := extractSideChatInfo(stored); side != nil {
				payload["parentSessionId"] = side.ParentSessionID
			}
			s.cfg.Events.PublishForUser(user, name, payload)
		}
	}
	notify("run_started", "running", nil)
	status := "completed"
	var failure *ErrorView
	const maxCalls = min(32, defaultMainTurnMaxLLMCalls)
	for e, err := range mr.Runner.Run(ctx, user, id, nil, agent.RunConfig{StreamingMode: agent.StreamingModeSSE, MaxLLMCalls: maxCalls}, runner.WithYieldUserMessage()) {
		if errors.Is(err, asynctask.ErrNoPendingNotice) {
			status = "cancelled"
			continue
		}
		// Drain the iterator even after failure, retaining the first error.
		if failure == nil {
			if err != nil {
				view := classifyRunError(err, maxCalls)
				failure = &view
			} else if e != nil && (e.ErrorCode != "" || e.ErrorMessage != "") {
				code := cmp.Or(contracts.ErrorCode(e.ErrorCode), contracts.ErrInternal)
				view := classifyError(contracts.E(code, e.ErrorMessage, nil))
				view.Message = cmp.Or(e.ErrorMessage, view.Message)
				failure = &view
			} else if parked, parkErr := s.cfg.Questions.Park(ctx, user, id, e); parkErr != nil {
				view := classifyError(parkErr)
				failure = &view
			} else if parked {
				status = hitl.WaitingForUser
			}
		}
		observe(e)
	}
	if ctx.Err() == context.DeadlineExceeded {
		view := classifyError(ctx.Err())
		failure = &view
	}
	if ctx.Err() == context.Canceled || failure != nil && failure.Code == string(contracts.ErrCancelled) {
		status = "cancelled"
		failure = nil
	} else if failure != nil {
		status = "error"
		s.runs.setLastError(user, id, *failure)
	}
	if failure != nil || status == "cancelled" {
		passive()
		s.closeInterruptedToolCalls(ctx, user, id)
	}
	r.Finish(ctx.Err() != nil)
	unregister()
	// Make lastRunError readable immediately on receipt of run_finished.
	// A pending answer must not resume before the pause has been published.
	if status != hitl.WaitingForUser {
		unlock()
	}
	logger = logger.With("status", status, "elapsed_ms", time.Since(started).Milliseconds())
	if failure != nil {
		logger.ErrorContext(ctx, "async_resume_finished", "error_code", failure.Code, "retryable", failure.Retryable, "message", failure.Message)
	} else {
		logger.InfoContext(ctx, "async_resume_finished")
	}
	notify("run_finished", status, failure)
}
