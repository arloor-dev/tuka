package api

import (
	"bytes"
	"context"
	"fmt"
	"log/slog"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"github.com/arloor/tuka/daemon/internal/model/contextusage"
	"github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/subagentrun"
	"github.com/arloor/tuka/daemon/internal/usermemory"
	"github.com/arloor/tuka/daemon/internal/workspace"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/plugin"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/adk/v2/tuka/compactionbridge"
	"google.golang.org/genai"
)

// Script just the provider. The runner, tool loop, history selection, race
// check and summary append all use the production bridge and SQLite service.
type metadataLoopBackend struct {
	model.LLMBackend
	rounds int
	calls  int
	last   model.Request
}

func (*metadataLoopBackend) ID() string { return "fixture" }
func (b *metadataLoopBackend) Stream(_ context.Context, req model.Request) (model.EventStream, error) {
	b.calls++
	b.last = req
	return func(yield func(model.StreamEvent, error) bool) {
		if b.calls <= b.rounds {
			if yield(model.StreamEvent{Type: model.EventToolCallEnd, ToolCall: &model.ToolCall{
				ID: fmt.Sprintf("call-%d", b.calls), Name: "inspect", Arguments: []byte(`{}`)}}, nil) {
				yield(model.StreamEvent{Type: model.EventResponseDone, Finish: &model.Finish{Reason: "tool_call"}}, nil)
			}
			return
		}
		if yield(model.StreamEvent{Type: model.EventTextStart}, nil) && yield(model.StreamEvent{Type: model.EventTextDelta, Delta: "done"}, nil) {
			yield(model.StreamEvent{Type: model.EventResponseDone, Finish: &model.Finish{Reason: "stop"}}, nil)
		}
	}, nil
}

func TestInlineCompactionDuringMetadataWrites(t *testing.T) {
	for _, mode := range []string{"title before summary", "title during summary", "subagent link", "real concurrent message"} {
		t.Run(mode, func(t *testing.T) {
			ctx := t.Context()
			dir := t.TempDir()
			svc, err := runtime.NewPersistentServices(ctx, filepath.Join(dir, "tuka.db"))
			if err != nil {
				t.Fatal(err)
			}
			defer svc.Close()
			_, err = svc.Sessions.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "owner", SessionID: "chat", State: map[string]any{"title": "initial"}})
			if err != nil {
				t.Fatal(err)
			}
			server := &Server{cfg: Config{AppName: "app", Sessions: svc.Sessions}}
			backend := &metadataLoopBackend{rounds: 1}
			if mode == "real concurrent message" {
				backend.rounds = 6
			}
			var logs bytes.Buffer
			main := &adkbridge.Bridge{
				Backend: backend, DefaultModel: "fixture", ContextEstimator: &contextusage.Estimator{},
				CompactionThreshold: 1500, CacheSafeForkCompaction: true,
				Logger: slog.New(slog.NewTextHandler(&logs, nil)),
			}
			inspect, err := functiontool.New(functiontool.Config{Name: "inspect", Description: "Inspect a fixture"}, func(tc agent.Context, _ struct{}) (map[string]any, error) {
				switch mode {
				case "title before summary":
					if ok, err := server.persistGeneratedTitle(tc, "owner", "chat", "initial", "generated"); err != nil || !ok {
						return nil, fmt.Errorf("title before summary: %t, %v", ok, err)
					}
				case "subagent link":
					child, err := subagentrun.New(dir, "owner", "chat")
					if err != nil {
						return nil, err
					}
					defer child.Close()
					if err := child.Bind(tc, svc.Sessions, "child", nil); err != nil {
						return nil, err
					}
				}
				return map[string]any{"result": strings.Repeat("large tool output ", 1500)}, nil
			})
			if err != nil {
				t.Fatal(err)
			}
			root, err := llmagent.New(llmagent.Config{Name: "main", Model: main, Tools: []tool.Tool{inspect}})
			if err != nil {
				t.Fatal(err)
			}
			ws, err := (workspace.Loader{Fallback: dir}).Plugin(svc.Sessions)
			if err != nil {
				t.Fatal(err)
			}
			memory, err := usermemory.New(usermemory.Config{
				Directory: filepath.Join(dir, "memory"), AppName: "app", AgentName: "main",
				Sessions: svc.Sessions, Model: &titleFixtureModel{},
			})
			if err != nil {
				t.Fatal(err)
			}
			defer memory.Close()
			mem, err := memory.Plugin()
			if err != nil {
				t.Fatal(err)
			}
			summaries := 0
			get := &session.GetRequest{AppName: "app", UserID: "owner", SessionID: "chat"}
			sum := stubManualSummarizer{fn: func(ctx context.Context, events []*session.Event) (compaction.SummarizeResult, error) {
				summaries++
				if !slices.ContainsFunc(events, workspace.IsSnapshot) || !slices.ContainsFunc(events, usermemory.IsSnapshot) {
					return compaction.SummarizeResult{}, fmt.Errorf("missing workspace or memory snapshot")
				}
				if mode == "real concurrent message" && summaries == 4 && !slices.ContainsFunc(events, func(ev *session.Event) bool { return ev.InvocationID == "concurrent" }) {
					return compaction.SummarizeResult{}, fmt.Errorf("concurrent input missing on retry")
				}
				if summaries == 1 {
					switch mode {
					case "title during summary":
						if ok, err := server.persistGeneratedTitle(ctx, "owner", "chat", "initial", "generated"); err != nil || !ok {
							return compaction.SummarizeResult{}, fmt.Errorf("title during summary: %t, %v", ok, err)
						}
					case "real concurrent message":
						// An unseen event at the inclusive end must still invalidate
						// this summary, even though update_time did not advance.
						other, err := svc.Sessions.Get(ctx, get)
						if err != nil {
							return compaction.SummarizeResult{}, err
						}
						msg := session.NewEvent(ctx, "concurrent")
						msg.Author = "user"
						msg.Timestamp = other.Session.LastUpdateTime()
						msg.Content = genai.NewContentFromText("must survive", genai.RoleUser)
						if err := svc.Sessions.AppendEvent(ctx, other.Session, msg); err != nil {
							return compaction.SummarizeResult{}, err
						}
					}
				}
				return compaction.SummarizeResult{Content: genai.NewContentFromText("checkpoint", genai.RoleModel)}, nil
			}}
			run, err := runner.New(runner.Config{AppName: "app", Agent: root, SessionService: svc.Sessions,
				PluginConfig: runner.PluginConfig{Plugins: []*plugin.Plugin{ws, mem}},
				Compaction:   compactionbridge.RunnerConfig(&compaction.Config{TokenThreshold: main.CompactionThreshold, Summarizer: sum})})
			if err != nil {
				t.Fatal(err)
			}
			for _, err := range run.Run(ctx, "owner", "chat", genai.NewContentFromText("inspect", genai.RoleUser), agent.RunConfig{MaxLLMCalls: 8}) {
				if err != nil {
					t.Fatal(err)
				}
			}
			got, err := svc.Sessions.Get(ctx, get)
			if err != nil {
				t.Fatal(err)
			}
			checkpoints := 0
			sawConcurrent := false
			for ev := range got.Session.Events().All() {
				if ev.Actions.Compaction != nil {
					checkpoints++
				}
				if ev.InvocationID == "concurrent" {
					sawConcurrent = true
				}
				if ev.CustomMetadata["subagent_run"] != nil || ev.Actions.StateDelta["title"] != nil {
					t.Fatal("display metadata leaked into parent history")
				}
			}
			if backend.calls != backend.rounds+1 {
				t.Fatalf("model calls=%d", backend.calls)
			}
			if mode == "real concurrent message" {
				if !sawConcurrent || checkpoints != 0 || summaries != 3 || strings.Count(logs.String(), "outcome=discarded") != 3 || !strings.Contains(logs.String(), "retry_limit_reached=true") {
					t.Fatalf("concurrent=%v checkpoints=%d attempts=%d logs=%s", sawConcurrent, checkpoints, summaries, logs.String())
				}
				for _, err := range run.Run(ctx, "owner", "chat", genai.NewContentFromText("continue", genai.RoleUser), agent.RunConfig{}) {
					if err != nil {
						t.Fatal(err)
					}
				}
				if summaries != 4 {
					t.Fatalf("next invocation did not retry: %d", summaries)
				}
			} else {
				if summaries != 1 || checkpoints != 1 {
					t.Fatalf("attempts=%d stored=%d logs=%s", summaries, checkpoints, logs.String())
				}
				if mode == "subagent link" {
					links, err := svc.Catalog.SubagentSessions(ctx, "app", "owner", "chat")
					if err != nil || len(links) != 1 || links[0].ParentCallID != "call-1" {
						t.Fatalf("missing link %+v, %v", links, err)
					}
				} else if sessionTitle(got.Session) != "generated" {
					t.Fatal("title lost after summary")
				}
			}
			var prompt strings.Builder
			for _, msg := range backend.last.Messages {
				prompt.WriteString(msg.Content)
			}
			if !strings.Contains(prompt.String(), "checkpoint") || strings.Contains(prompt.String(), "large tool output") {
				t.Fatal("next model request was not compacted")
			}
		})
	}
}
