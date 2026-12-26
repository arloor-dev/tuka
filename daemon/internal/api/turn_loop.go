package api

import (
	"context"
	"errors"
	"iter"
	"strings"
	"time"

	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/work"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/platform"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

// A desktop turn owns steering across all its ADK invocations. The caller
// checkpoints questions synchronously while consuming events.
type desktopTurn struct {
	server            *Server
	userID, sessionID string
	plan              bool
	projection        *projector
	files             work.Files
	stream            *sseStreamWriter // nil when continuing a durable question

	awaitingAnswer bool
	paused         bool
}

func (t *desktopTurn) publish(view EventView) {
	t.server.runs.appendEvent(t.userID, t.sessionID, view)
	if t.stream != nil && !t.stream.isGone() {
		_ = t.stream.writeEvent("event", view)
	}
}

func (t *desktopTurn) project(e *session.Event, open map[string]EventView) {
	if e == nil || isInternalEvent(e) {
		return
	}
	view := t.projection.project(e)
	projectWork(t.files, e, &view)
	if len(view.Parts) == 0 && view.Error == nil && view.Usage == nil && !view.Reset {
		return
	}
	key := view.ResponseID
	if key == "" {
		key = view.InvocationID + "|" + view.Author
	}
	if view.Partial && !view.Reset {
		open[key] = view
	} else {
		delete(open, key)
	}
	t.publish(view)
}

// Finish and question creation both compete with steerRun's enqueue. An
// already accepted steer wins; otherwise reject new steers before any question
// can become visible. Do not hold the registry lock across storage or hooks.
func (t *desktopTurn) closeSteering() (*activeRun, error) {
	s := t.server
	s.runs.mu.Lock()
	run := s.runs.runs[t.userID+"\x00"+t.sessionID]
	if run == nil || run.steerClosed {
		s.runs.mu.Unlock()
		return nil, hitl.ErrAlreadyPending
	}
	if len(s.cfg.Steer.Pending(t.userID, t.sessionID)) != 0 {
		// steerRun may still be notifying subscribers after enqueue. Make
		// the cancellation visible before the tool returns its error.
		interrupt := run.turnCancel
		s.runs.mu.Unlock()
		if interrupt != nil {
			interrupt(hitl.ErrSteerInterrupted)
		}
		return nil, hitl.ErrSteerInterrupted
	}
	run.steerClosed = true
	s.runs.mu.Unlock()
	return run, nil
}

func (t *desktopTurn) reserveQuestion() (func(), error) {
	run, err := t.closeSteering()
	if err != nil {
		return nil, err
	}
	return func() {
		t.server.runs.mu.Lock()
		run.steerClosed = false
		t.server.runs.mu.Unlock()
	}, nil
}

func (t *desktopTurn) events(ctx context.Context, rr *runner.Runner, input *genai.Content, options ...runner.RunOption) iter.Seq2[*session.Event, error] {
	return func(yield func(*session.Event, error) bool) {
		s, user, sid := t.server, t.userID, t.sessionID
		ctx = hitl.WithQuestionReservation(ctx, t.reserveQuestion)
		cfg := agent.RunConfig{StreamingMode: agent.StreamingModeSSE, MaxLLMCalls: defaultMainTurnMaxLLMCalls}
		for {
			// A confirmation is a protocol message, never a Plan command or
			// part of a retry. Steers stay queued until the answer is durable.
			confirmation := hitl.IsControlInput(input)
			content := input
			if t.plan && !confirmation && !work.IsPlanMessage(input.Parts[0].Text) {
				content = genai.NewContentFromText(planCommandPrefix, genai.RoleUser)
				content.Parts = append(content.Parts, input.Parts...)
			}
			turnCtx, cancel := context.WithCancelCause(hitl.WithTurnInterruptSteer(ctx))
			if !t.awaitingAnswer {
				s.runs.setTurnCancel(user, sid, cancel)
			}
			open := make(map[string]EventView)
			sawEvent := false
			var runErr error
			for e, err := range rr.Run(turnCtx, user, sid, content, cfg, options...) {
				if err != nil {
					if ctx.Err() != nil || !errors.Is(context.Cause(turnCtx), hitl.ErrSteerInterrupted) {
						runErr = err
					}
					break
				}
				if e == nil {
					continue
				}
				sawEvent = true
				waiting := t.awaitingAnswer
				if !yield(e, nil) {
					s.runs.setTurnCancel(user, sid, nil)
					cancel(nil)
					return
				}
				delivered := waiting && !t.awaitingAnswer
				if delivered {
					// Register first, then check messages accepted before registration.
					s.runs.setTurnCancel(user, sid, cancel)
				}
				userInput := !waiting && e.Author == "user" && !e.Partial
				if (delivered || userInput) && len(s.cfg.Steer.Pending(user, sid)) > 0 {
					cancel(hitl.ErrSteerInterrupted)
				}
				t.project(e, open)
			}
			s.runs.setTurnCancel(user, sid, nil)
			interrupted := errors.Is(context.Cause(turnCtx), hitl.ErrSteerInterrupted)
			cancel(nil)
			if runErr != nil {
				yield(nil, runErr)
				return
			}
			if t.paused || t.awaitingAnswer || ctx.Err() != nil || s.cfg.Steer == nil {
				return
			}
			if interrupted {
				for _, v := range open {
					t.publish(EventView{
						ID: "reset-" + platform.NewUUID(ctx), ResponseID: v.ResponseID,
						InvocationID: v.InvocationID, Author: v.Author, Partial: true, Reset: true,
						Timestamp: time.Now().UTC().Format(time.RFC3339Nano), Parts: []EventPart{},
					})
				}
				closed := s.closeSteerInterruptedToolCalls(ctx, user, sid, hitl.TakeTurnToolResults(turnCtx))
				t.project(closed, open)
			}
			if _, err := t.closeSteering(); err != hitl.ErrSteerInterrupted {
				return
			}
			messages := s.cfg.Steer.Drain(user, sid, "main")
			if len(messages) == 0 {
				return
			}
			texts := make([]string, 0, len(messages))
			for _, msg := range messages {
				texts = append(texts, msg.Text)
			}
			text := strings.Join(texts, "\n\n")
			if interrupted && !sawEvent && !confirmation {
				// Keep the original input (including attachments and run options)
				// if another steer interrupted ADK before it could persist it.
				parts := append([]*genai.Part(nil), input.Parts...)
				input = &genai.Content{Role: genai.RoleUser, Parts: append(parts, genai.NewPartFromText(text))}
				continue
			}
			input = genai.NewContentFromText(text, genai.RoleUser)
			options = []runner.RunOption{runner.WithYieldUserMessage()}
			if t.plan {
				options = append(options, runner.WithStateDelta(map[string]any{work.TurnModeKey: "plan"}))
			}
		}
	}
}
