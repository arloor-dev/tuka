// Package asynctask owns bounded, process-local background execution. Only the
// chat runner can export notices into ADK history, never a worker goroutine.
package asynctask

import (
	"context"
	"encoding/json"
	"errors"
	"maps"
	"slices"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/google/uuid"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/session"
)

type Owner struct{ App, User, Session, Agent, Branch, IsolationScope string }
type Origin struct {
	Provider, Model, Thinking string
	LocalAdmin, LocalMCP      bool
	Roots                     []string
	Remote                    bool
	Lease                     string          `json:"-"`
	Revoked                   <-chan struct{} `json:"-"`
}
type View struct {
	Usage           *contracts.SubagentUsage `json:"usage,omitempty"`
	ScreenshotCount int                      `json:"screenshotCount,omitempty"`
	ID              string                   `json:"taskId"`
	SessionID       string                   `json:"sessionId"`
	InvocationID    string                   `json:"invocationId"`
	CallID          string                   `json:"callId"`
	Tool            string                   `json:"tool"`
	Status          string                   `json:"status"`
	Revision        int64                    `json:"revision"`
	Started         int64                    `json:"startedAt"`
	Finished        int64                    `json:"finishedAt,omitempty"`
	Stdout          int64                    `json:"stdoutBytes"`
	Stderr          int64                    `json:"stderrBytes"`
	Action           string                   `json:"action,omitempty"`
	Command          string                   `json:"command,omitempty"`
	WorkingDirectory string                   `json:"workingDirectory,omitempty"`
	Step             int                      `json:"step,omitempty"`
	Hits            []Hit                    `json:"matches,omitempty"`
	Exit            *int                     `json:"exitCode,omitempty"`
	Summary         string                   `json:"summary,omitempty"`
	StopReason      string                   `json:"stopReason,omitempty"`
	Expired         bool                     `json:"outputExpired,omitempty"`
}
type Result struct {
	Status, Summary, StopReason string
	Exit                        *int
	Export, Public              map[string]any
}
type Notice struct {
	ID       string `json:"id"`
	Kind     string `json:"kind"`
	Match    *Hit   `json:"match,omitempty"`
	Prepared string `json:"prepared,omitempty"`
	AckEvent string `json:"ackEvent,omitempty"`
	Delivery string `json:"delivery,omitempty"`
	Ack      bool   `json:"acked,omitempty"`
}
type record struct {
	Shots []shot
	View
	Owner                                                   Owner
	Origin                                                  Origin
	Lineage, RunID, UserEvent, Anchor, Receipt, Fingerprint string
	Background, Passive                                     bool
	Notices                                                 []Notice
	Export                                                  map[string]any
	Saved                                                   [2]Buffer
	Checkpoint                                              string
	Wakes                                                   int
}
type task struct {
	shotSeq int
	waitingInline bool // original caller has not taken its result yet
	record
	err     error
	capture *Capture
	cancel  context.CancelFunc
	done    chan struct{}
	wakeAt  time.Time
}

var ErrMissing = errors.New("task not found")
var ErrDenied = errors.New("background tool not available for this client, mode or agent")
var ErrOutputExpired = errors.New("output_expired")

type Run struct {
	M                   *Manager
	Owner               Owner
	ID                  string
	Origin              Origin
	UserEvent           string
	Enabled, Plan, Auto bool
	Wakes               int
	sent                bool
	history             historyIndex
}
type runKey struct{}

func WithRun(ctx context.Context, r *Run) context.Context { return context.WithValue(ctx, runKey{}, r) }
func Current(ctx context.Context) *Run                    { r, _ := ctx.Value(runKey{}).(*Run); return r }
func (m *Manager) Bind(ctx context.Context, owner Owner, origin Origin, enabled, plan bool) (context.Context, *Run) {
	r := &Run{M: m, Owner: owner, Origin: origin, ID: uuid.NewString(), Enabled: enabled, Plan: plan}
	return WithRun(ctx, r), r
}
func (r *Run) Allows(ic agent.InvocationContext) bool {
	if r == nil || ic == nil || ic.Agent() == nil || ic.Session() == nil {
		return false
	}
	s := ic.Session()
	return r.Owner == (Owner{s.AppName(), s.UserID(), s.ID(), ic.Agent().Name(), ic.Branch(), ic.IsolationScope()})
}
func Caller(c agent.Context, write bool) (*Run, error) {
	r := Current(c)
	if r == nil || !r.Enabled || write && r.Plan || !r.Allows(c.WithICDelta(nil)) {
		return nil, ErrDenied
	}
	return r, nil
}
func LatestInput(s session.Session) string {
	e := s.Events()
	for i := e.Len() - 1; i >= 0; i-- {
		v := e.At(i)
		if userInput(v) {
			return v.ID
		}
	}
	return ""
}
func anchor(c agent.Context, name string) (string, string) {
	s := c.WithICDelta(nil).Session()
	events := s.Events()
	for i := events.Len() - 1; i >= 0 && i >= events.Len()-16; i-- {
		e := events.At(i)
		if e == nil || e.Partial || e.Content == nil || e.InvocationID != c.InvocationID() || e.Author != c.AgentName() || e.Branch != "" || e.IsolationScope != "" {
			continue
		}
		found := false
		for _, p := range e.Content.Parts {
			if p != nil && p.FunctionCall != nil && p.FunctionCall.ID == c.FunctionCallID() {
				if found || p.FunctionCall.Name != name {
					return "", ""
				}
				found = true
			}
		}
		if found {
			return e.ID, LatestInput(s)
		}
	}
	return "", ""
}
func IsReceipt(result map[string]any) bool {
	return result["notification"] == "automatic" && result["task_id"] != nil
}
func (t *task) receipt() map[string]any {
	status := t.Status
	if status == "reserved" {
		status = "queued"
	}
	return map[string]any{"task_id": t.ID, "status": status, "notification": "automatic", "revision": t.Revision, "stdout_cursor": t.Stdout, "stderr_cursor": t.Stderr, "matches": slices.Clone(t.Hits)}
}
func (t *task) notice(kind string, hit *Hit) {
	t.Notices = append(t.Notices, Notice{ID: uuid.NewString(), Kind: kind, Match: hit})
	t.wakeAt = time.Now().Add(time.Second)
}
func (t *task) active() bool { return t.Finished == 0 }
func (t *task) public() View { v := t.View; v.Hits = append([]Hit(nil), v.Hits...); return v }
func (t *task) update()      { t.Revision++ }
func (t *task) output(stream string, cursor *int64, limit int) (map[string]any, error) {
	out := map[string]any{"task": t.public()}
	if t.Expired {
		return out, ErrOutputExpired
	}
	if t.Tool != "shell" {
		if cursor != nil || stream != "" && stream != "stdout" || limit != 0 {
			return nil, errors.New("stream options are only available for shell")
		}
		result := maps.Clone(t.Export)
		if result == nil {
			result = map[string]any{}
		}
		if t.Usage != nil {
			result["usage"] = *t.Usage
		}
		if len(t.Shots) > 0 {
			refs := make([]string, 0, len(t.Shots))
			for _, s := range t.Shots {
				refs = append(refs, t.shotRef(s))
			}
			result["screenshots"] = refs
		}
		out["result"] = result
		return out, nil
	}
	i := 0
	if stream == "stderr" {
		i = 1
	} else if stream != "stdout" && stream != "" {
		return nil, errors.New("invalid stream")
	}
	b := t.Saved[i]
	if t.capture != nil {
		t.capture.mu.Lock()
		defer t.capture.mu.Unlock()
		b = t.capture.streams[i]
	}
	chunk, err := b.read(cursor, limit, !t.active())
	if err != nil {
		return nil, err
	}
	raw, _ := json.Marshal(chunk)
	_ = json.Unmarshal(raw, &out)
	return out, nil
}
