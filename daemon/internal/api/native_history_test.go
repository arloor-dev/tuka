package api

import (
	"context"
	"encoding/json"
	"fmt"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/contextcompact"
	"github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"github.com/arloor/tuka/daemon/internal/model/contextusage"
	"github.com/arloor/tuka/daemon/internal/model/provider/openairesponses"
	"github.com/arloor/tuka/daemon/internal/runtime"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	"google.golang.org/adk/v2/tuka/compactionbridge"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

// Both native clients run the same legacy-SSE sequence. Validate what the
// model actually receives after a model switch, checkpoint and rollback.
func TestHarnessNativeHistoryFixture(t *testing.T) {
	dir := os.Getenv("TUKA_HISTORY_FIXTURE_DIR")
	if dir == "" {
		t.Skip("requires isolated native history clients")
	}
	ctx, cancel := context.WithTimeout(t.Context(), 10*time.Minute)
	defer cancel()
	svc, err := runtime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "native.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer svc.Close()
	var calls, summaries atomic.Int32
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/models" {
			fmt.Fprint(w, `{"models":[{"slug":"gpt-5.4","context_window":64000},{"slug":"gpt-6.2","context_length":32000}]}`)
			return
		}
		var wire struct {
			Model     string
			Reasoning struct{ Effort string }
			Input     json.RawMessage
		}
		if r.Method != "POST" || r.URL.Path != "/responses" || json.NewDecoder(r.Body).Decode(&wire) != nil {
			http.Error(w, "unexpected endpoint", 400)
			return
		}
		n := calls.Add(1)
		step := (n - 1) % 4
		input := string(wire.Input)
		check := func(marker string) bool { return strings.Contains(input, marker) }
		item := []struct{ prompt, answer, model, effort string }{
			{"fixture first", "fixture original reply", "gpt-5.4", "high"},
			{"fixture changed", "fixture alternate reply", "gpt-6.2", "low"},
			{"fixture following", "fixture checkpoint reply", "gpt-6.2", "low"},
			{"fixture retry", "fixture rollback reply", "gpt-5.4", "high"},
		}[step]
		if !check(item.prompt) || wire.Model != item.model || wire.Reasoning.Effort != item.effort ||
			check("fixture original reply") != (step == 1 || step == 3) ||
			check("fixture stored checkpoint") != (step == 2) || check("fixture alternate reply") || check("fixture checkpoint reply") {
			t.Errorf("history wire step %d: model=%s effort=%s prompt=%v original=%v checkpoint=%v alternate=%v", n, wire.Model, wire.Reasoning.Effort, check(item.prompt), check("fixture original reply"), check("fixture stored checkpoint"), check("fixture alternate reply"))
			http.Error(w, "mismatched history", 400)
			return
		}
		w.Header().Set("Content-Type", "text/event-stream")
		id := fmt.Sprintf("response-%d", n)
		emitResponsesEvent(t, w, "response.created", map[string]any{"response": map[string]any{"id": id, "model": wire.Model, "status": "in_progress"}})
		emitResponsesEvent(t, w, "response.output_text.delta", map[string]any{"item_id": "msg", "output_index": 0, "delta": item.answer})
		emitResponsesEvent(t, w, "response.completed", map[string]any{"response": map[string]any{"id": id, "model": wire.Model, "status": "completed", "output": []any{map[string]any{"id": "msg", "type": "message", "role": "assistant", "status": "completed", "content": []any{map[string]any{"type": "output_text", "text": item.answer}}}}}})
	}))
	defer upstream.Close()
	backend, err := openairesponses.New(openairesponses.Config{BaseURL: upstream.URL, Model: "gpt-5.4", APIKey: func(context.Context) (string, error) { return "offline", nil }})
	if err != nil {
		t.Fatal(err)
	}
	bridge := &adkbridge.Bridge{Backend: backend, DefaultModel: "gpt-5.4", Thinking: model.ThinkingRequest{Level: model.ThinkingHigh}, ContextEstimator: &contextusage.Estimator{}}
	a, err := llmagent.New(llmagent.Config{Name: "history_fixture", Model: bridge})
	if err != nil {
		t.Fatal(err)
	}
	summary := stubManualSummarizer{fn: func(ctx context.Context, events []*session.Event) (compaction.SummarizeResult, error) {
		summaries.Add(1)
		if len(events) != 4 {
			return compaction.SummarizeResult{}, fmt.Errorf("expected two turns, got %d events", len(events))
		}
		return compaction.SummarizeResult{Content: genai.NewContentFromText("fixture stored checkpoint", genai.RoleUser)}, nil
	}}
	run, err := runner.New(runner.Config{AppName: "tuka", Agent: a, SessionService: svc.Sessions,
		Compaction: compactionbridge.RunnerConfig(&compaction.Config{TokenThreshold: 32000, Summarizer: summary})})
	if err != nil {
		t.Fatal(err)
	}
	compactor := contextcompact.NewManualCompactor(contextcompact.ManualCompactorConfig{Sessions: svc.Sessions, ResolveModel: func(context.Context, session.Session) (contextcompact.IdleModelTarget, bool) {
		return contextcompact.IdleModelTarget{Provider: "openai", Summarizer: summary, Estimate: func(_ context.Context, events []*session.Event) (int, error) {
			if len(events) == 1 && events[0].Actions.Compaction != nil {
				return 50, nil
			}
			return 2000, nil
		}}, true
	}})
	s, err := NewServer(Config{AppName: "tuka", InternalAPIKey: strings.Repeat("q", 32), DefaultUserID: "local", Sessions: svc.Sessions, DefaultModel: "openai", DaemonContext: ctx, WorkspaceDir: t.TempDir(), Runtimes: map[string]ModelRuntime{"openai": {Runner: run, MainLLM: bridge}}, ManualCompaction: compactor})
	if err != nil {
		t.Fatal(err)
	}
	mux := http.NewServeMux()
	for _, path := range []string{"GET /api/chat/capabilities", "GET /api/chat/models", "GET /api/chat/sessions/{id}", "POST /api/chat/run_sse", "POST /api/chat/sessions/{id}/compact", "POST /api/chat/sessions/{id}/rollback"} {
		mux.Handle(path, s)
	}
	srv := httptest.NewServer(mux)
	defer srv.Close()
	defer srv.CloseClientConnections()
	port := srv.Listener.Addr().(*net.TCPAddr).Port
	if err := os.WriteFile(filepath.Join(dir, "port"), []byte(fmt.Sprint(port)), 0600); err != nil {
		t.Fatal(err)
	}
	for {
		select {
		case <-ctx.Done():
			t.Fatal(ctx.Err())
		case <-time.After(100 * time.Millisecond):
			if _, err := os.Stat(filepath.Join(dir, "done")); err == nil {
				if calls.Load() != 8 || summaries.Load() != 2 {
					t.Fatalf("calls=%d summaries=%d", calls.Load(), summaries.Load())
				}
				return
			}
		}
	}
}
