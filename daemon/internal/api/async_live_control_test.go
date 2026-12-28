package api

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/asynctask"
	"github.com/arloor/tuka/daemon/internal/browseragent"
	"github.com/arloor/tuka/daemon/internal/computeragent"
	"github.com/arloor/tuka/daemon/internal/controlrun"
	pm "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	rt "github.com/arloor/tuka/daemon/internal/runtime"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

// Only the model is scripted. Observe the controller's actual response before
// cancelling, rather than inferring execution from a queued progress event.
type liveControlBackend struct {
	metadataLoopBackend
	name           string
	args           map[string]any
	observed       chan bool
	requestTimeout bool
}

func (b *liveControlBackend) Stream(ctx context.Context, req pm.Request) (pm.EventStream, error) {
	stream, err := b.metadataLoopBackend.Stream(ctx, req)
	if err != nil {
		return nil, err
	}
	if b.calls == 2 && b.observed != nil {
		ok := false
		for _, msg := range req.Messages {
			if msg.Role == "tool" && strings.Contains(msg.Content, "TukaAsyncNativeMarker") {
				ok = true
			}
		}
		b.observed <- ok
		if b.requestTimeout {
			return nil, context.DeadlineExceeded
		}
		<-ctx.Done()
		return nil, ctx.Err()
	}
	return func(yield func(pm.StreamEvent, error) bool) {
		for e, err := range stream {
			if e.ToolCall != nil {
				e.ToolCall.Name = b.name
				e.ToolCall.Arguments, _ = json.Marshal(b.args)
			}
			if !yield(e, err) {
				return
			}
		}
	}, nil
}
func TestAsyncLiveControl(t *testing.T) {
	if os.Getenv("TUKA_ASYNC_LIVE_CONTROL") != "1" {
		t.Skip("requires a local isolated GUI fixture")
	}
	for _, scenario := range []string{"browser_agent/handover", "computer_agent/cancel", "browser_agent/timeout", "computer_agent/timeout"} {
		name, outcome, _ := strings.Cut(scenario, "/")
		t.Run(scenario, func(t *testing.T) {
			ctx, cancel := context.WithTimeout(t.Context(), 60*time.Second)
			defer cancel()
			svc, err := rt.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "fixture.db"))
			if err != nil {
				t.Fatal(err)
			}
			defer svc.Close()
			controls := controlrun.New()
			child := &liveControlBackend{metadataLoopBackend: metadataLoopBackend{rounds: 1}, observed: make(chan bool, 1)}
			llm := &adkbridge.Bridge{Backend: child, DefaultModel: "fixture"}
			args := map[string]any{"task": "Read the isolated fixture title", "background": true}
			child.requestTimeout = outcome == "timeout"
			var ctl tool.Tool
			if name == "browser_agent" {
				srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
					w.Header().Set("Content-Type", "text/html")
					w.Write([]byte("<title>TukaAsyncNativeMarker</title>fixture"))
				}))
				defer srv.Close()
				profile := t.TempDir()
				if err = os.Mkdir(filepath.Join(profile, "Default"), 0700); err != nil {
					t.Fatal(err)
				}
				mgr := browseragent.NewManager(browseragent.ManagerConfig{UserDataDir: profile, DataDir: t.TempDir()})
				defer mgr.Close(context.Background())
				args["url"] = srv.URL
				args["profile"] = "Default"
				args["headed"] = false
				args["close_after"] = true
				child.name = "agent_browser"
				child.args = map[string]any{"args": []string{"open", srv.URL}}
				ctl, err = browseragent.NewTool(browseragent.ToolConfig{SessionService: svc.Sessions, Model: llm, Manager: mgr, RunLogDir: t.TempDir(), ControlRuns: controls})
			} else {
				if runtime.GOOS != "darwin" {
					t.Skip("native window fixture requires macOS")
				}
				windowDir := t.TempDir()
				binary := filepath.Join(windowDir, "TukaAsyncWindow")
				idPath := filepath.Join(windowDir, "window-id")
				if output, err := exec.CommandContext(ctx, "swiftc", "testdata/async-window.swift", "-o", binary).CombinedOutput(); err != nil {
					t.Fatalf("compile fixture: %v %s", err, output)
				}
				proc := exec.CommandContext(ctx, binary, idPath)
				if err := proc.Start(); err != nil {
					t.Fatal(err)
				}
				defer func() { proc.Process.Kill(); proc.Wait() }()
				var wid string
				for wid == "" {
					b, _ := os.ReadFile(idPath)
					wid = string(b)
					if wid != "" {
						break
					}
					select {
					case <-ctx.Done():
						t.Fatal("fixture window did not appear")
					case <-time.After(50 * time.Millisecond):
					}
				}

				args["title"] = "TukaAsyncNativeMarker"
				child.name = "computer_ctl"
				child.args = map[string]any{"args": []string{"snapshot", "--window", wid}}
				mgr := computeragent.NewManager(computeragent.ManagerConfig{ControlBin: os.Getenv("TUKA_FIXTURE_MAC_CTL")})
				ctl, err = computeragent.NewTool(computeragent.ToolConfig{SessionService: svc.Sessions, Model: llm, Manager: mgr, RunLogDir: t.TempDir(), ControlRuns: controls})
			}
			if err != nil {
				t.Fatal(err)
			}
			root, err := agentapp.New(agentapp.Config{Model: &adkbridge.Bridge{Backend: &liveControlBackend{metadataLoopBackend: metadataLoopBackend{rounds: 1}, name: name, args: args}, DefaultModel: "fixture"}, Tools: []tool.Tool{ctl}})
			if err != nil {
				t.Fatal(err)
			}
			r, err := runner.New(runner.Config{AppName: "fixture", Agent: root, SessionService: svc.Sessions, AutoCreateSession: true})
			if err != nil {
				t.Fatal(err)
			}
			m := asynctask.New(svc.DB(), svc.Sessions, nil)
			if err = m.Recover(ctx); err != nil {
				t.Fatal(err)
			}
			defer m.Close(ctx)
			o := asynctask.Owner{App: "fixture", User: "local", Session: "chat", Agent: root.Name()}
			ctx, ar := m.Bind(ctx, o, asynctask.Origin{}, true, false)
			for _, err := range r.Run(ctx, "local", "chat", genai.NewContentFromText("fixture", genai.RoleUser), agent.RunConfig{}) {
				if err != nil {
					t.Fatal(err)
				}
			}
			v := m.Snapshot(o)
			if len(v) != 1 {
				t.Fatalf("no async receipt: %+v", v)
			}
			id := v[0].ID
			select {
			case ok := <-child.observed:
				if !ok {
					m.Cancel(o, id)
					t.Fatal("missing fixture marker in controller result")
				}
			case <-ctx.Done():
				t.Fatalf("controller did not respond: %+v", m.Snapshot(o))
			}
			status, reason := "cancelled", "human_takeover"
			switch outcome {
			case "handover":
				controls.HandoverBrowser()
			case "cancel":
				reason = ""
				if _, err = m.Cancel(o, id); err != nil {
					t.Fatal(err)
				}
			case "timeout":
				// A single provider request failed after a successful action.
				status, reason = "partial", "model_error"
			}
			_, err = ar.Wait(ctx, []string{id}, true, 18*time.Second)
			v = m.Snapshot(o)
			if err != nil || v[0].Status != status || child.calls != 2 || reason != "" && v[0].StopReason != reason {
				t.Fatalf("unexpected cleanup: %v %+v, calls=%d", err, v, child.calls)
			}
		})
	}
}
