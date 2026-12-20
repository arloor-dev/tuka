package api

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

func TestIsCompactionEvent(t *testing.T) {
	if isCompactionEvent(nil) {
		t.Fatal("nil event should not be a compaction event")
	}
	plain := session.NewEvent(t.Context(), "turn")
	if isCompactionEvent(plain) {
		t.Fatal("plain event should not be a compaction event")
	}
	compacted := session.NewEvent(t.Context(), "compact")
	compacted.Actions.Compaction = &session.EventCompaction{
		StartTimestamp:   time.Unix(1, 0).UTC(),
		EndTimestamp:     time.Unix(2, 0).UTC(),
		CompactedContent: genai.NewContentFromText("earlier turns", genai.RoleModel),
	}
	if !isCompactionEvent(compacted) {
		t.Fatal("event with Actions.Compaction should be detected")
	}
}

func TestProjectStoredCompactionAndDeduplicateRepair(t *testing.T) {
	p := newProjector()
	first := session.NewEvent(t.Context(), "compact-1")
	first.ID = "ev-compact-1"
	first.Author = "user"
	first.Actions.Compaction = &session.EventCompaction{
		StartTimestamp:   time.Unix(10, 0).UTC(),
		EndTimestamp:     time.Unix(20, 0).UTC(),
		CompactedContent: genai.NewContentFromText("## Handoff\nKept facts", genai.RoleModel),
	}
	view := p.project(first)
	if view.Author != "system" || view.ID != "ev-compact-1" || view.Partial {
		t.Fatalf("unexpected compaction view header: %+v", view)
	}
	if view.Usage != nil {
		t.Fatalf("expected nil usage on compaction view, got %+v", view.Usage)
	}
	if len(view.Parts) != 1 || view.Parts[0].Type != "compaction" || view.Parts[0].Status != contracts.CompactionStatusCompleted || view.Parts[0].Text != "## Handoff\nKept facts" {
		t.Fatalf("unexpected compaction parts: %+v", view.Parts)
	}

	// ADK's RepairAfterAppend writes a second compaction record with the same range.
	repair := session.NewEvent(t.Context(), "compact-2")
	repair.ID = "ev-compact-2"
	repair.Author = "user"
	repair.Actions.Compaction = &session.EventCompaction{
		StartTimestamp:   time.Unix(10, 0).UTC(),
		EndTimestamp:     time.Unix(20, 0).UTC(),
		CompactedContent: genai.NewContentFromText("## Handoff\nKept facts", genai.RoleModel),
	}
	if dup := p.project(repair); len(dup.Parts) != 0 {
		t.Fatalf("expected duplicate repair compaction event to be skipped, got %+v", dup)
	}
}

func TestProjectStoredIdleCompactionMetadata(t *testing.T) {
	p := newProjector()
	ev := session.NewEvent(t.Context(), "idle-compact-1")
	ev.ID = "ev-idle-1"
	ev.Author = "user"
	ev.Actions.Compaction = &session.EventCompaction{
		StartTimestamp:   time.Unix(100, 0).UTC(),
		EndTimestamp:     time.Unix(200, 0).UTC(),
		CompactedContent: genai.NewContentFromText("## Handoff\nIdle summary", genai.RoleModel),
	}
	ev.CustomMetadata = map[string]any{
		contracts.CompactionRecordMetadataKey: map[string]any{
			"trigger":       contracts.CompactionTriggerIdle,
			"budget_before": 248500,
			"budget_after":  14500,
			"event_count":   18,
		},
	}
	view := p.project(ev)
	if view.Author != "system" || view.Partial || len(view.Parts) != 1 {
		t.Fatalf("unexpected idle compaction view: %+v", view)
	}
	details, ok := view.Parts[0].Result.(map[string]any)
	if !ok {
		t.Fatalf("expected result map on idle compaction part, got %#v", view.Parts[0].Result)
	}
	if details["trigger"] != contracts.CompactionTriggerIdle ||
		details["budgetBefore"] != 248500 ||
		details["budgetAfter"] != 14500 ||
		details["eventCount"] != 18 {
		t.Fatalf("unexpected idle compaction details: %#v", details)
	}
}

func TestProjectLiveCompactionLifecycle(t *testing.T) {
	p := newProjector()
	start := session.NewEvent(t.Context(), "inv-1")
	start.ID = "shared-adk-id"
	start.Author = "tuka"
	start.Partial = true
	start.LLMResponse = model.LLMResponse{
		CustomMetadata: map[string]any{
			contracts.CompactionStatusMetadataKey: map[string]any{
				"id":            "compaction:inv-1:1",
				"status":        contracts.CompactionStatusCompacting,
				"budget_before": 162000,
				"threshold":     160000,
				"event_count":   14,
			},
		},
	}
	startView := p.project(start)
	if startView.Author != "system" || !startView.Partial || startView.ID != "compaction:inv-1:1" || startView.ResponseID != "compaction:inv-1:1" {
		t.Fatalf("unexpected live compacting view: %+v", startView)
	}
	if len(startView.Parts) != 1 || startView.Parts[0].Type != "compaction" || startView.Parts[0].Status != contracts.CompactionStatusCompacting {
		t.Fatalf("unexpected live compacting parts: %+v", startView.Parts)
	}

	done := session.NewEvent(t.Context(), "inv-1")
	done.ID = "shared-adk-id"
	done.Author = "tuka"
	done.Partial = true
	done.LLMResponse = model.LLMResponse{
		CustomMetadata: map[string]any{
			contracts.CompactionStatusMetadataKey: map[string]any{
				"id":            "compaction:inv-1:1",
				"status":        contracts.CompactionStatusCompleted,
				"event_id":      "persisted-compact-id",
				"text":          "summary text",
				"budget_before": 162000,
				"budget_after":  24000,
				"threshold":     160000,
				"event_count":   14,
			},
		},
	}
	doneView := p.project(done)
	if doneView.Author != "system" || doneView.Partial || doneView.ID != "persisted-compact-id" || doneView.ResponseID != "compaction:inv-1:1" {
		t.Fatalf("unexpected live completed view: %+v", doneView)
	}
	if len(doneView.Parts) != 1 || doneView.Parts[0].Status != contracts.CompactionStatusCompleted || doneView.Parts[0].Text != "summary text" {
		t.Fatalf("unexpected live completed parts: %+v", doneView.Parts)
	}
	details, ok := doneView.Parts[0].Result.(map[string]any)
	if !ok || details["budgetBefore"] != 162000 || details["budgetAfter"] != 24000 || details["eventCount"] != 14 {
		t.Fatalf("unexpected live compaction details: %#v", doneView.Parts[0].Result)
	}

	// Subsequent model event in the same invocation still gets sequence 0.
	answer := session.NewEvent(t.Context(), "inv-1")
	answer.ID = "shared-adk-id"
	answer.Author = "tuka"
	answer.LLMResponse = model.LLMResponse{
		Content: genai.NewContentFromText("hello", genai.RoleModel),
	}
	answerView := p.project(answer)
	if answerView.ResponseID != "inv-1|||tuka:0" {
		t.Fatalf("expected unaffected assistant responseId sequence, got %q", answerView.ResponseID)
	}
}

func TestProjectTimingUsageMetadata(t *testing.T) {
	p := newProjector()
	ev := session.NewEvent(context.Background(), "inv-timing")
	ev.Author = "tuka"
	ev.LLMResponse = model.LLMResponse{
		Content: genai.NewContentFromText("done", genai.RoleModel),
		UsageMetadata: &genai.GenerateContentResponseUsageMetadata{
			PromptTokenCount:        100,
			CandidatesTokenCount:    20,
			ThoughtsTokenCount:      60,
			CachedContentTokenCount: 80,
			TotalTokenCount:         180,
		},
		CustomMetadata: map[string]any{
			contracts.UsageDurationMsMetadataKey:      int64(1900),
			contracts.UsageTTFTMsMetadataKey:          int64(900),
			contracts.UsageDecodeMsMetadataKey:        int64(1000),
			contracts.UsageDecodeTokensMetadataKey:    int64(80),
			contracts.UsageDecodeEstimatedMetadataKey: true,
		},
	}

	view := p.project(ev)
	if view.Usage == nil {
		t.Fatal("expected projected usage")
	}
	if view.Usage.DurationMs != 1900 || view.Usage.TTFTMs != 900 || view.Usage.DecodeMs != 1000 || view.Usage.DecodeTokens != 80 || !view.Usage.DecodeEstimated {
		t.Fatalf("unexpected projected timing usage: %+v", view.Usage)
	}
}

func TestRunEventsIncludesLiveMetricsWhileRunning(t *testing.T) {
	service := session.InMemoryService()
	if _, err := service.Create(context.Background(), &session.CreateRequest{
		AppName: "tuke", UserID: "owner", SessionID: "live-tps-sess",
	}); err != nil {
		t.Fatal(err)
	}
	server := serverWithAgent(t, blockingAgent(t, "tuka", nil, nil, func(func(*session.Event, error) bool, agent.InvocationContext) {}), service)
	_, release := server.ObserveExternalRun("owner", "live-tps-sess", func() {})
	defer release()

	server.runs.setLiveMetrics("owner", "live-tps-sess", contracts.LiveLLMMetrics{
		Phase: "text", Estimated: true, OutputTokens: 84, DecodeTPS: 84, TTFTMs: 900, DecodeMs: 1000,
	})

	req := httptest.NewRequest(http.MethodGet, "/api/chat/sessions/live-tps-sess/run_events", nil)
	setTestIdentity(req, "owner")
	rec := httptest.NewRecorder()
	server.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("status=%d body=%s", rec.Code, rec.Body.String())
	}
	var payload struct {
		Running     bool                      `json:"running"`
		LiveMetrics *contracts.LiveLLMMetrics `json:"liveMetrics"`
	}
	if err := json.Unmarshal(rec.Body.Bytes(), &payload); err != nil {
		t.Fatal(err)
	}
	if !payload.Running || payload.LiveMetrics == nil {
		t.Fatalf("expected running=true and liveMetrics, got %+v", payload)
	}
	if payload.LiveMetrics.DecodeTPS != 84.0 || payload.LiveMetrics.TTFTMs != 900 || payload.LiveMetrics.Phase != "text" {
		t.Fatalf("unexpected liveMetrics: %+v", payload.LiveMetrics)
	}
}
