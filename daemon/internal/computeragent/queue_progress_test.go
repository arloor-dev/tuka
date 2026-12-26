package computeragent

import (
	"context"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/controlrun"
	"google.golang.org/adk/v2/agent"
)

type queueToolContext struct {
	agent.ContextMock
	ctx context.Context
}

func (c *queueToolContext) Deadline() (time.Time, bool) { return c.ctx.Deadline() }
func (c *queueToolContext) Done() <-chan struct{}       { return c.ctx.Done() }
func (c *queueToolContext) Err() error                  { return c.ctx.Err() }
func (c *queueToolContext) Value(key any) any           { return c.ctx.Value(key) }
func (c *queueToolContext) InvocationID() string        { return "invocation" }
func (c *queueToolContext) FunctionCallID() string      { return "call" }
func (c *queueToolContext) WithDelta(delta *agent.CommonContextDelta) agent.Context {
	return &queueToolContext{ctx: *delta.InvocationContextDelta.Context}
}

func TestQueueProgressBeforeFirstStep(t *testing.T) {
	for _, tc := range []struct{ blocker, target, queued string }{
		{"computer_agent", "Finder", "排队中 · 等待上一个桌面操控任务完成"},
		{"browser_agent", "Microsoft Edge", "排队中 · 等待浏览器任务完成"},
	} {
		t.Run(tc.blocker, func(t *testing.T) {
			ctx, cancel := context.WithTimeout(t.Context(), time.Second)
			defer cancel()
			runs := controlrun.New()
			holder, err := runs.Begin(ctx, "user", "holder", tc.blocker, "")
			if err != nil {
				t.Fatal(err)
			}
			defer holder.Finish(nil)

			var actions []string
			service := subagentService{
				controlRuns: runs,
				timeout:     time.Second,
				onProgress: func(_, sessionID, invocationID, callID string, step int, action string) {
					if sessionID != "default" || invocationID != "invocation" || callID != "call" || step != 0 {
						t.Errorf("unexpected progress identity: %q/%q/%q step %d", sessionID, invocationID, callID, step)
					}
					actions = append(actions, action)
					if action == tc.queued {
						holder.Finish(nil)
					}
				},
			}
			toolCtx := &queueToolContext{ctx: ctx}
			bin := filepath.Join(t.TempDir(), "win-ctl.exe")
			if err := os.WriteFile(bin, nil, 0o700); err != nil {
				t.Fatal(err)
			}
			service.manager = NewManager(ManagerConfig{goos: "windows", ControlBin: bin, disableOverlay: true})
			// Using a file as the journal directory stops before any CLI or model call.
			service.runLogDir = bin
			_, err = service.Run(toolCtx, ComputerAgentInput{Task: "test", App: tc.target})
			if err == nil || !strings.Contains(err.Error(), "create computer run journal") {
				t.Fatalf("expected the journal setup error, got %v", err)
			}
			if want := []string{tc.queued, "正在准备"}; !slices.Equal(actions, want) {
				t.Fatalf("progress = %q, want %q", actions, want)
			}
		})
	}
}
