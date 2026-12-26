package subagentrun

import (
	"context"
	"errors"
	"iter"
	"time"

	"github.com/arloor/tuka/daemon/internal/asynctask"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

// Delegation never retains the caller's ADK context. The dispatch runner uses a
// private in-memory session with the original IDs solely to supply ADK services.
type Delegation struct {
	app, user, sid, name, invocation, call string
	bind                                   func(context.Context) context.Context
}

// LiveEvents collects evidence for the async task manager while continuing to
// publish progress, screenshots, usage, and compaction to the original subagent
// card even after background promotion.
type LiveEvents struct {
	Capture      *asynctask.Capture
	OnProgress   func(string, string, string, string, int, string)
	OnScreenshot func(string, string, string, string, int, string, string)
	OnUsage      func(string, string, string, string, UsageSummary)
	OnCompaction func(string, string, string, string, CompactionSummary)
}

func (e LiveEvents) Progress(user, sid, inv, call string, step int, action string) {
	e.Capture.Progress(step, action)
	if e.OnProgress != nil {
		e.OnProgress(user, sid, inv, call, step, action)
	}
}

func (e LiveEvents) Screenshot(user, sid, inv, call string, step int, action, path string) {
	e.Capture.Screenshot(sid, inv, call, step, action, path)
	if e.OnScreenshot != nil {
		e.OnScreenshot(user, sid, inv, call, step, action, path)
	}
}

func (e LiveEvents) Usage(user, sid, inv, call string, usage UsageSummary) {
	e.Capture.Usage(sid, inv, call, usage)
	if e.OnUsage != nil {
		e.OnUsage(user, sid, inv, call, usage)
	}
}

func (e LiveEvents) Compaction(user, sid, inv, call string, info CompactionSummary) {
	e.Capture.Compaction(info)
	if e.OnCompaction != nil {
		e.OnCompaction(user, sid, inv, call, info)
	}
}

func Freeze(c agent.Context, model any) Delegation {
	d := Delegation{app: c.AppName(), user: c.UserID(), sid: c.SessionID(), name: c.AgentName(), invocation: c.InvocationID(), call: c.FunctionCallID()}
	if binder, ok := model.(interface {
		DetachedTurn(context.Context) func(context.Context) context.Context
	}); ok {
		d.bind = binder.DetachedTurn(c)
	}
	return d
}

type delegatedContext struct {
	agent.Context
	invocation string
}

func (c delegatedContext) InvocationID() string { return c.invocation }
func (c delegatedContext) WithDelta(delta *agent.CommonContextDelta) agent.Context {
	return delegatedContext{c.Context.WithDelta(delta), c.invocation}
}
func (d Delegation) Run(ctx context.Context, timeout time.Duration, dispatch func(agent.Context) (asynctask.Result, error)) (asynctask.Result, error) {
	if d.bind != nil {
		ctx = d.bind(ctx)
	}
	// Zero keeps caller cancellation without imposing a delegation deadline.
	if timeout > 0 {
		var cancel context.CancelFunc
		ctx, cancel = context.WithTimeout(ctx, timeout+3*time.Minute)
		defer cancel()
	}
	var out asynctask.Result
	var runErr error
	called := false
	a, err := agent.New(agent.Config{Name: d.name, Run: func(ic agent.InvocationContext) iter.Seq2[*session.Event, error] {
		return func(yield func(*session.Event, error) bool) {
			called = true
			out, runErr = dispatch(delegatedContext{agent.NewToolContext(ic, d.call, nil, nil), d.invocation})
		}
	}})
	if err != nil {
		return out, err
	}
	r, err := runner.New(runner.Config{AppName: d.app, Agent: a, SessionService: session.InMemoryService(), AutoCreateSession: true})
	if err != nil {
		return out, err
	}
	for _, err := range r.Run(ctx, d.user, d.sid, genai.NewContentFromText("dispatch", genai.RoleUser), agent.RunConfig{}) {
		if err != nil {
			return out, err
		}
	}
	if !called {
		return out, errors.New("delegation did not start")
	}
	return out, runErr
}
func Export(value any, summary, reason, child string, steps int, partial bool, err error) (asynctask.Result, error) {
	r := asynctask.Result{Export: asynctask.Encode(value), Summary: summary, StopReason: reason, Public: map[string]any{"summary": summary, "stop_reason": reason, "steps": steps, "partial": partial, "subagent_session_id": child}}
	switch {
	case reason == "cancelled" || reason == "human_takeover" || errors.Is(err, context.Canceled):
		r.Status = "cancelled"
	case reason == "timeout" || errors.Is(err, context.DeadlineExceeded):
		r.Status = "timed_out"
	case partial:
		r.Status = "partial"
	case err != nil:
		r.Status = "failed"
	}
	return r, err
}
