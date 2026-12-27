package adkbridge

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
	"google.golang.org/adk/v2/memory"
	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/genai"
)

func cacheTestRequest() tukamodel.Request {
	return tukamodel.Request{Model: "fixture-model", Messages: []tukamodel.Message{
		{Role: "system", Content: strings.Repeat("s", 1024)},
		{Role: "system", Content: "system tail"},
		{Role: "user", Content: "question"},
		{Role: "assistant", Content: "answer"},
		{Role: "user", Content: "follow-up with ephemeral context"},
	}}
}

func TestCacheGuardHistoryAndSystem(t *testing.T) {
	now := time.Now()
	req := cacheTestRequest()
	var guard promptCacheGuard
	baseline := guard.checkBefore("key", req, "", false, "")
	guard.recordAfter("key", baseline, contracts.TokenUsage{}, false, nil, now)

	grown := cacheTestRequest()
	grown.Messages[4].Content = "persisted follow-up"
	grown.Messages = append(grown.Messages,
		tukamodel.Message{Role: "assistant", Content: "new answer"},
		tukamodel.Message{Role: "user", Content: "next question with ephemeral context"})
	for _, messages := range [][]tukamodel.Message{grown.Messages, grown.Messages[:4]} {
		grown.Messages = messages
		if check := guard.checkBefore("key", grown, "", false, ""); !check.localPrefixStable || len(check.anomalies) != 0 {
			t.Fatalf("stable history flagged: %+v", check.anomalies)
		}
	}

	mutated := cacheTestRequest()
	mutated.Messages[1].Content += " changed"
	mutated.Messages[3].Content += " changed"
	check := guard.checkBefore("key", mutated, "", false, "")
	if len(check.anomalies) != 2 {
		t.Fatalf("anomalies = %+v", check.anomalies)
	}
	system, history := check.anomalies[0], check.anomalies[1]
	if system.Code != contracts.CacheAnomalySystemMutated || system.PrevSystemBytes != 1035 ||
		system.CurrSystemBytes != 1043 || system.SystemDiffOffset != 1024 || system.MutatedHistoryIndex != -1 {
		t.Fatalf("system anomaly = %+v", system)
	}
	if history.Code != contracts.CacheAnomalyHistoryPrefixMutated || history.MutatedHistoryIndex != 1 || history.SystemDiffOffset != -1 {
		t.Fatalf("history anomaly = %+v", history)
	}
	if check := guard.checkBefore("key", mutated, "", true, "checkpoint"); len(check.anomalies) != 0 {
		t.Fatalf("compaction flagged: %+v", check.anomalies)
	} else {
		guard.recordAfter("key", check, contracts.TokenUsage{}, false, nil, now)
	}
	if check := guard.checkBefore("key", mutated, "", false, "checkpoint"); !check.localPrefixStable || len(check.anomalies) != 0 {
		t.Fatalf("compaction failed to establish baseline: %+v", check.anomalies)
	}
	mutated.Messages[2].Content = "unexpected rewrite"
	if got := guard.checkBefore("key", mutated, "", false, "checkpoint").anomalies; len(got) != 1 || got[0].Code != contracts.CacheAnomalyHistoryPrefixMutated {
		t.Fatalf("same checkpoint masked a real history change: %+v", got)
	}
	mutated.Model = "new-model"
	mutated.Messages[1].Content = "different system"
	if check := guard.checkBefore("key", mutated, "", false, "checkpoint"); check.modelStable || len(check.anomalies) != 0 {
		t.Fatalf("model switch flagged: %+v", check.anomalies)
	}
}

func TestCacheGuardRollbackBeforeFirstCompaction(t *testing.T) {
	var guard promptCacheGuard
	now := time.Now()
	compacted := cacheTestRequest()
	compacted.Messages[2].Content = "compaction summary"
	before := guard.checkBefore("key", compacted, "", false, "checkpoint")
	guard.recordAfter("key", before, contracts.TokenUsage{}, false, nil, now)

	original := cacheTestRequest()
	rollback := guard.checkBefore("key", original, "", false, "")
	if !rollback.compacted || len(rollback.anomalies) != 0 {
		t.Fatalf("rollback did not reset the baseline: %+v", rollback.anomalies)
	}
	guard.recordAfter("key", rollback, contracts.TokenUsage{}, false, nil, now)
	if next := guard.checkBefore("key", original, "", false, ""); !next.localPrefixStable || len(next.anomalies) != 0 {
		t.Fatalf("restored history not stable: %+v", next.anomalies)
	}
	original.Messages[2].Content = "unexpected rewrite"
	if got := guard.checkBefore("key", original, "", false, "").anomalies; len(got) != 1 || got[0].Code != contracts.CacheAnomalyHistoryPrefixMutated {
		t.Fatalf("real history change after rollback: %+v", got)
	}
}

func TestCacheGuardMissingKey(t *testing.T) {
	var guard promptCacheGuard
	req := cacheTestRequest()
	if got := guard.checkBefore("", req, "", false, "").anomalies; len(got) != 1 || got[0].Code != contracts.CacheAnomalyMissingKey {
		t.Fatalf("anomalies = %+v", got)
	}
	req.Messages = req.Messages[:3]
	if got := guard.checkBefore("", req, "", false, "").anomalies; len(got) != 0 {
		t.Fatalf("single turn flagged: %+v", got)
	}
	req.Messages = append(req.Messages, tukamodel.Message{Role: "user"}, tukamodel.Message{Role: "user"})
	if got := guard.checkBefore("", req, "", false, "").anomalies; len(got) != 0 {
		t.Fatalf("history without assistant flagged: %+v", got)
	}
}

func TestCacheGuardToolsAndScopes(t *testing.T) {
	now := time.Now()
	req := cacheTestRequest()
	req.HostedTools = []tukamodel.HostedToolDefinition{{Type: tukamodel.HostedToolWebSearch}}
	req.Tools = []tukamodel.ToolDefinition{
		{Name: "z-remove"}, {Name: "a-remove"}, {Name: "first"},
		{Name: "second", Parameters: []byte(`{"type":"object"}`)},
	}
	mutated := cacheTestRequest()
	mutated.HostedTools = []tukamodel.HostedToolDefinition{{Type: tukamodel.HostedToolWebSearch, EnableImageSearch: true}}
	mutated.Tools = []tukamodel.ToolDefinition{
		{Name: "second", Parameters: []byte(`{"type":"object","additionalProperties":false}`), Strict: true},
		{Name: "first"}, {Name: "z-add"}, {Name: "a-add"},
	}
	var guard promptCacheGuard
	base := guard.checkBefore("key", req, "", false, "")
	guard.recordAfter("key", base, contracts.TokenUsage{}, false, nil, now)
	got := guard.checkBefore("key", mutated, "", false, "").anomalies
	if len(got) != 1 || got[0].Code != contracts.CacheAnomalyToolsMutated || !got[0].ToolsReordered ||
		!slices.Equal(got[0].AddedTools, []string{"a-add", "z-add"}) ||
		!slices.Equal(got[0].RemovedTools, []string{"a-remove", "z-remove"}) ||
		!slices.Equal(got[0].SchemaChangedTools, []string{"second", "web_search"}) {
		t.Fatalf("tool anomaly = %+v", got)
	}
	for _, name := range []string{"plan", "keep", ""} {
		scope := promptCacheToolScope(WithPromptCacheToolScope(t.Context(), name))
		check := guard.checkBefore("key", mutated, scope, false, "")
		if check.toolScopeStable || len(check.anomalies) != 0 {
			t.Fatalf("tool transition to %q flagged: %+v", scope, check.anomalies)
		}
		guard.recordAfter("key", check, contracts.TokenUsage{}, false, nil, now)
		same := guard.checkBefore("key", req, scope, false, "")
		if len(same.anomalies) != 1 || same.anomalies[0].Code != contracts.CacheAnomalyToolsMutated ||
			same.anomalies[0].ToolScope != scope || same.anomalies[0].PrevToolScope != scope {
			t.Fatalf("tool change within %q: %+v", scope, same.anomalies)
		}
		req, mutated = mutated, req
	}
}

func TestCacheGuardUnexpectedMiss(t *testing.T) {
	for _, tc := range []struct {
		name                                                          string
		elapsed                                                       time.Duration
		prevInput, input, read                                        int64
		usageSeen, mutated, compacted, scopeChange, modelChange, want bool
	}{
		{name: "recent stable", elapsed: 2 * time.Minute, prevInput: 4096, input: 4096, usageSeen: true, want: true},
		{name: "expired", elapsed: 2*time.Minute + 1, prevInput: 4096, input: 4096, usageSeen: true},
		{name: "clock moved back", elapsed: -1, prevInput: 4096, input: 4096, usageSeen: true},
		{name: "previous input too small", prevInput: 4095, input: 4096, usageSeen: true},
		{name: "current input too small", prevInput: 4096, input: 4095, usageSeen: true},
		{name: "partial cache hit", prevInput: 4096, input: 4096, read: 1, usageSeen: true},
		{name: "usage missing", prevInput: 4096, input: 4096},
		{name: "local mutation", prevInput: 4096, input: 4096, usageSeen: true, mutated: true},
		{name: "compacted", prevInput: 4096, input: 4096, usageSeen: true, compacted: true},
		{name: "tool scope changed", prevInput: 4096, input: 4096, usageSeen: true, scopeChange: true},
		{name: "model changed", prevInput: 4096, input: 4096, usageSeen: true, modelChange: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			var guard promptCacheGuard
			now := time.Now()
			req := cacheTestRequest()
			first := guard.checkBefore("key", req, "", false, "")
			if got := guard.recordAfter("key", first, contracts.TokenUsage{InputTokens: tc.prevInput}, true, nil, now); got != nil {
				t.Fatalf("first call flagged: %+v", got)
			}

			req.Messages[4].Content = "different ephemeral context"
			if tc.mutated {
				req.Messages[2].Content = "mutated history"
			}
			if tc.modelChange {
				req.Model = "new-model"
			}
			var scope string
			if tc.scopeChange {
				scope = "plan"
			}
			current := now.Add(tc.elapsed)
			check := guard.checkBefore("key", req, scope, tc.compacted, "")
			got := guard.recordAfter("key", check, contracts.TokenUsage{InputTokens: tc.input, CacheReadTokens: tc.read}, tc.usageSeen, nil, current)
			if (got != nil) != tc.want {
				t.Fatalf("unexpected miss = %+v, want detected %t", got, tc.want)
			}
			if got != nil && (got.Code != contracts.CacheAnomalyUnexpectedMiss || got.PrevInputTokens != tc.prevInput ||
				got.InputTokens != tc.input || got.CacheReadTokens != tc.read || got.Elapsed != tc.elapsed) {
				t.Fatalf("unexpected miss fields = %+v", got)
			}
		})
	}
}

func TestCacheGuardPreservesBaselineOnFailure(t *testing.T) {
	var guard promptCacheGuard
	now := time.Now()
	req := cacheTestRequest()
	check := guard.checkBefore("key", req, "", false, "")
	guard.recordAfter("key", check, contracts.TokenUsage{InputTokens: 5000}, true, nil, now)

	bad := cacheTestRequest()
	bad.Messages[2].Content = "failed request"
	checked := guard.checkBefore("key", bad, "", false, "")
	if got := guard.recordAfter("key", checked, contracts.TokenUsage{InputTokens: 100}, true, errors.New("failed"), now.Add(time.Minute)); got != nil {
		t.Fatalf("failed request flagged as a miss: %+v", got)
	}
	if got := guard.checkBefore("key", req, "", false, ""); !got.localPrefixStable || got.prevInputTokens != 5000 || got.prevAt != now {
		t.Fatalf("baseline overwritten: %+v", got)
	}
}

func TestCacheGuardLRUConcurrent(t *testing.T) {
	var guard promptCacheGuard
	now := time.Now()
	req := cacheTestRequest()
	for i := range cacheGuardCapacity {
		key := fmt.Sprint(i)
		guard.recordAfter(key, guard.checkBefore(key, req, "", false, ""), contracts.TokenUsage{}, false, nil, now)
	}
	if !guard.checkBefore("0", req, "", false, "").hasPrev {
		t.Fatal("key 0 missing before eviction")
	}
	guard.recordAfter("overflow", guard.checkBefore("overflow", req, "", false, ""), contracts.TokenUsage{}, false, nil, now)
	if guard.checkBefore("1", req, "", false, "").hasPrev || !guard.checkBefore("0", req, "", false, "").hasPrev {
		t.Fatal("LRU did not evict the least recently accessed key")
	}
	var workers sync.WaitGroup
	for worker := range 8 {
		workers.Go(func() {
			for i := range cacheGuardCapacity {
				key := fmt.Sprint(worker + i)
				check := guard.checkBefore(key, req, "", false, "")
				guard.recordAfter(key, check, contracts.TokenUsage{}, false, nil, now)
			}
		})
	}
	workers.Wait()
	if len(guard.entries) != cacheGuardCapacity || guard.lru.Len() != cacheGuardCapacity {
		t.Fatalf("LRU size = %d, index size = %d", guard.lru.Len(), len(guard.entries))
	}
}

func TestBridgeCacheAnomaliesReachObserverAndProtectBaseline(t *testing.T) {
	const secret = "private-system-content"
	backend := &recordingBackend{}
	observer := &recordingObserver{}
	var anomalies []PromptCacheAnomaly
	var logs bytes.Buffer
	now := time.Now()
	bridge := &Bridge{
		Backend: backend, DefaultModel: "fixture-model", Observer: observer,
		Logger:         slog.New(slog.NewJSONHandler(&logs, nil)),
		Now:            func() time.Time { return now },
		OnCacheAnomaly: func(a PromptCacheAnomaly) { anomalies = append(anomalies, a) },
	}
	ctx := WithPromptCacheKey(t.Context(), "explicit-cache-key")
	for _, step := range []struct {
		system   string
		complete bool
	}{
		{"stable system", true},
		{secret, false},
		{"stable system", true},
	} {
		backend.events = []tukamodel.StreamEvent{
			{Type: tukamodel.EventResponseStart},
			{Type: tukamodel.EventUsage, Usage: &contracts.TokenUsage{InputTokens: 5000}},
		}
		if step.complete {
			backend.events = append(backend.events, tukamodel.StreamEvent{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}})
		}
		request := &adkmodel.LLMRequest{
			Config:   &genai.GenerateContentConfig{SystemInstruction: genai.NewContentFromText(step.system, genai.RoleUser)},
			Contents: []*genai.Content{genai.NewContentFromText("question", genai.RoleUser)},
		}
		var lastResp *adkmodel.LLMResponse
		for resp, err := range bridge.GenerateContent(ctx, request, false) {
			if err != nil && step.complete {
				t.Fatal(err)
			}
			if resp != nil && !resp.Partial {
				lastResp = resp
			}
		}
		if step.complete && step.system == "stable system" && now.Sub(now) == 0 && len(anomalies) == 2 {
			records, ok := lastResp.CustomMetadata[contracts.PromptCacheAnomaliesMetadataKey].([]contracts.PromptCacheAnomalyRecord)
			if !ok || len(records) != 1 || records[0].Code != contracts.CacheAnomalyUnexpectedMiss || !strings.Contains(records[0].Summary, "缓存 0 命中") {
				t.Fatalf("expected unexpected_cache_miss metadata on final response, got %#v", lastResp.CustomMetadata)
			}
		}
		now = now.Add(time.Second)
	}
	if len(observer.calls) != 3 || observer.calls[1].err == nil ||
		observer.calls[1].diagnostics.CacheAnomalies[contracts.CacheAnomalySystemMutated] != 1 ||
		observer.calls[2].err != nil || observer.calls[2].diagnostics.CacheAnomalies[contracts.CacheAnomalyUnexpectedMiss] != 1 ||
		len(anomalies) != 2 || anomalies[0].Code != contracts.CacheAnomalySystemMutated ||
		anomalies[1].Code != contracts.CacheAnomalyUnexpectedMiss {
		t.Fatalf("observer calls = %+v, hook anomalies = %+v", observer.calls, anomalies)
	}
	if logged := logs.String(); !strings.Contains(logged, "prompt_cache_anomaly") || strings.Contains(logged, secret) ||
		strings.Contains(logged, "explicit-cache-key") || strings.Contains(fmt.Sprint(anomalies), secret) {
		t.Fatal("expected cache warnings and diagnostics with no prompt text or raw key in logs")
	}
}

func TestCanonicalToolJSONPreservesCachePrefixAcrossReload(t *testing.T) {
	// Simulates ADK load_memory returning []memory.Entry structs in-memory during
	// invocation 1, then SQLite reloading the same event as map[string]any on invocation 2.
	inMemoryResp := &genai.Content{
		Role: genai.RoleUser,
		Parts: []*genai.Part{{
			FunctionResponse: &genai.FunctionResponse{
				ID:   "call-1",
				Name: "load_memory",
				Response: map[string]any{
					"memories": []memory.Entry{{
						ID:        "notes/release.md",
						Content:   genai.NewContentFromText("release guide", genai.RoleUser),
						Author:    "tuka_general_agent",
						Timestamp: time.Date(2026, 12, 11, 6, 28, 13, 0, time.UTC),
						CustomMetadata: map[string]any{
							"revision": "rev-1",
							"path":     "notes/release.md",
						},
					}},
				},
			},
		}},
	}

	persisted, err := json.Marshal(inMemoryResp)
	if err != nil {
		t.Fatal(err)
	}
	var reloadedResp genai.Content
	if err := json.Unmarshal(persisted, &reloadedResp); err != nil {
		t.Fatal(err)
	}

	callContent := &genai.Content{
		Role: genai.RoleModel,
		Parts: []*genai.Part{{
			FunctionCall: &genai.FunctionCall{
				ID:   "call-1",
				Name: "load_memory",
				Args: map[string]any{"query": "release"},
			},
		}},
	}
	firstReq := &adkmodel.LLMRequest{
		Config: &genai.GenerateContentConfig{
			SystemInstruction: genai.NewContentFromText("system", genai.RoleUser),
		},
		Contents: []*genai.Content{
			genai.NewContentFromText("initial question", genai.RoleUser),
			callContent,
			inMemoryResp,
		},
	}
	secondReq := &adkmodel.LLMRequest{
		Config: &genai.GenerateContentConfig{
			SystemInstruction: genai.NewContentFromText("system", genai.RoleUser),
		},
		Contents: []*genai.Content{
			genai.NewContentFromText("initial question", genai.RoleUser),
			callContent,
			&reloadedResp,
			genai.NewContentFromText("follow-up after reload", genai.RoleUser),
		},
	}

	var anomalies []PromptCacheAnomaly
	backend := &recordingBackend{events: []tukamodel.StreamEvent{
		{Type: tukamodel.EventResponseStart},
		{Type: tukamodel.EventUsage, Usage: &contracts.TokenUsage{InputTokens: 5000, CacheReadTokens: 4000}},
		{Type: tukamodel.EventResponseDone, Finish: &tukamodel.Finish{Reason: "stop"}},
	}}
	bridge := &Bridge{
		Backend:        backend,
		DefaultModel:   "fixture-model",
		OnCacheAnomaly: func(a PromptCacheAnomaly) { anomalies = append(anomalies, a) },
	}
	ctx := WithPromptCacheKey(t.Context(), "reload-cache-key")

	for _, err := range bridge.GenerateContent(ctx, firstReq, false) {
		if err != nil {
			t.Fatal(err)
		}
	}
	firstToolMsg := backend.request.Messages[3].Content

	for _, err := range bridge.GenerateContent(ctx, secondReq, false) {
		if err != nil {
			t.Fatal(err)
		}
	}
	secondToolMsg := backend.request.Messages[3].Content

	if firstToolMsg != secondToolMsg {
		t.Fatalf("tool response JSON drifted across SQLite reload:\nin-memory: %s\nreloaded:  %s", firstToolMsg, secondToolMsg)
	}
	if len(anomalies) != 0 {
		t.Fatalf("expected no cache anomalies after SQLite reload, got %+v", anomalies)
	}
}

func TestCacheGuardStalled(t *testing.T) {
	for _, tc := range []struct {
		name       string
		inputs     []int64
		read       int64
		changeTail bool
		want       int
	}{
		{"diverging tail", []int64{86360, 107600, 113088, 119504, 126325}, 86040, true, 2},
		{"small initial gap", []int64{106414, 107568, 114052, 120308, 126425}, 106050, false, 3},
		{"ordinary alignment", []int64{5100, 5150, 5200, 5300}, 5000, true, -1},
		{"single large tool response", []int64{5100, 5200, 30000}, 5000, false, -1},
		{"input shrank", []int64{20000, 21000, 12000, 13000}, 5000, true, -1},
	} {
		t.Run(tc.name, func(t *testing.T) {
			var guard promptCacheGuard
			now := time.Now()
			req := cacheTestRequest()
			for i, input := range tc.inputs {
				if i > 0 {
					if tc.changeTail {
						req.Messages[len(req.Messages)-1].Content = "persisted result"
					}
					req.Messages = append(req.Messages, tukamodel.Message{Role: "assistant", Content: "next step"}, tukamodel.Message{Role: "user", Content: "sensitive ephemeral note"})
				}
				check := guard.checkBefore("key", req, "", false, "")
				if len(check.anomalies) != 0 {
					t.Fatalf("unexpected prefix warning: %+v", check.anomalies)
				}
				got := guard.recordAfter("key", check, contracts.TokenUsage{InputTokens: input, CacheReadTokens: tc.read}, true, nil, now.Add(time.Duration(i)*time.Second))
				if i != tc.want {
					if got != nil {
						t.Fatalf("call %d: unexpected warning %+v", i, got)
					}
					continue
				}
				if got == nil || got.Code != contracts.CacheAnomalyStalled || got.TailDiverged != tc.changeTail ||
					got.PrevInputTokens != tc.inputs[i-1] || got.CacheReadTokens != tc.read ||
					strings.Contains(got.Summary(), "末条") != tc.changeTail || strings.Contains(got.Summary(), "sensitive") {
					t.Fatalf("call %d: wrong stall warning %+v", i, got)
				}
			}
		})
	}
}

func TestCacheGuardStallReset(t *testing.T) {
	for _, reset := range []string{"compaction", "expired", "usage missing", "read advanced", "model", "tool scope", "history"} {
		t.Run(reset, func(t *testing.T) {
			var guard promptCacheGuard
			now := time.Now()
			req := cacheTestRequest()
			var scope string
			for i := range 4 {
				usage := contracts.TokenUsage{InputTokens: 10000 + int64(i)*1000, CacheReadTokens: 5000}
				if i == 2 {
					switch reset {
					case "expired":
						now = now.Add(3 * time.Minute)
					case "read advanced":
						usage.CacheReadTokens++
					case "model":
						req.Model = "different"
					case "tool scope":
						scope = "new"
					case "history":
						req.Messages[2].Content = "edited"
					}
				}
				check := guard.checkBefore("key", req, scope, i == 2 && reset == "compaction", "")
				if got := guard.recordAfter("key", check, usage, i != 2 || reset != "usage missing", nil, now); got != nil {
					t.Fatalf("unexpected stall %d: %+v", i, got)
				}
			}
		})
	}
}
