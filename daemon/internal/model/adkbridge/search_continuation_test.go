package adkbridge

import (
	"encoding/json"
	"fmt"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/hitl"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/contextusage"
	"github.com/arloor/tuka/daemon/internal/telemetry"
	"go.opentelemetry.io/otel/sdk/trace/tracetest"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	"google.golang.org/adk/v2/tuka/compactionbridge"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

type searchBackend struct{ recordingBackend }

func (*searchBackend) ID() string { return "responses-0123456789abcdef0123456789abcdef" }

func TestSearchContinuationCompactionAndSteering(t *testing.T) {
	provider := compactionTracer()
	recorder := tracetest.NewSpanRecorder()
	provider.RegisterSpanProcessor(recorder)
	t.Cleanup(func() { provider.UnregisterSpanProcessor(recorder) })
	ctx := t.Context()
	backend := &searchBackend{}
	broker := hitl.NewSteerBroker()
	summarizer := &steeringSummarizer{broker: broker}
	b := &Bridge{
		Backend: backend, Role: "main", DefaultModel: "fixture-model", Steering: broker,
		CompactionThreshold: 3000, ContextEstimator: &contextusage.Estimator{},
		Enricher: telemetry.NewLLMSpanEnricher("fixture"),
	}
	root, err := agentapp.New(agentapp.Config{Name: "chat", Model: b, ModelContinuation: true, Instruction: "stable", BeforeModelCallbacks: []llmagent.BeforeModelCallback{
		func(_ agent.Context, _ *model.LLMRequest) (*model.LLMResponse, error) {
			text := "answer"
			done := tukamodel.StreamEvent{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}}
			if len(backend.requests) == 0 {
				text = "progress"
				done.SearchSources = tukamodel.SearchSources{{URL: "https://example.org"}}
				done.SearchContinuation = json.RawMessage(`[{"url":"https://example.org","summary":"` + strings.Repeat(" material", 10000) + ` sentinel"}]`)
			}
			backend.events = []tukamodel.StreamEvent{{Type: tukamodel.EventTextStart}, {Type: tukamodel.EventTextDelta, Delta: text}, done}
			return nil, nil
		},
	}})
	if err != nil {
		t.Fatal(err)
	}
	store := session.InMemoryService()
	created, err := store.Create(ctx, &session.CreateRequest{AppName: "test", UserID: "user", SessionID: "session"})
	if err != nil {
		t.Fatal(err)
	}
	for i, author := range []string{"user", "chat"} {
		e := session.NewEvent(ctx, "old")
		e.Author = author
		e.Timestamp = time.Unix(int64(i+1), 0)
		e.Content = genai.NewContentFromText("old turn", []genai.Role{genai.RoleUser, genai.RoleModel}[i])
		if err := store.AppendEvent(ctx, created.Session, e); err != nil {
			t.Fatal(err)
		}
	}
	r, err := runner.New(runner.Config{Agent: root, SessionService: store, AppName: "test", Compaction: compactionbridge.RunnerConfig(&compaction.Config{TokenThreshold: b.CompactionThreshold, Summarizer: summarizer})})
	if err != nil {
		t.Fatal(err)
	}
	for _, err := range r.Run(ctx, "user", "session", genai.NewContentFromText("search", genai.RoleUser), agent.RunConfig{MaxLLMCalls: 2}) {
		if err != nil {
			t.Fatal(err)
		}
	}
	if len(backend.requests) != 2 || summarizer.calls != 1 {
		t.Fatalf("requests=%d compactions=%d", len(backend.requests), summarizer.calls)
	}
	var modelSpans int
	for _, span := range recorder.Ended() {
		if strings.HasPrefix(span.Name(), "generate_content ") {
			modelSpans++
		}
		if strings.Contains(fmt.Sprint(span.Attributes(), span.Events()), "sentinel") {
			t.Fatal("summary leaked into traces")
		}
	}
	if modelSpans != 2 {
		t.Fatalf("expected one span per model step, got %d", modelSpans)
	}
	data, _ := json.Marshal(backend.request.Messages)
	wire := string(data)
	if strings.Count(wire, "sentinel") != 1 || strings.Count(wire, "https://example.org") != 1 || strings.Contains(wire, compactionbridge.ContinuationPrompt) || !strings.Contains(wire, "compacted history") || !strings.Contains(backend.request.Messages[len(backend.request.Messages)-1].Content, "steering during summary") {
		t.Fatal("reassembled request lost or duplicated the search payload or steering")
	}
}
