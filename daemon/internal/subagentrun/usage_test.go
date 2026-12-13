package subagentrun

import (
	"testing"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"google.golang.org/genai"
)

func TestRunRecordUsageMatchesMainAgentCacheEstimation(t *testing.T) {
	run, err := New(t.TempDir(), "u1", "s1")
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	defer func() { _ = run.Close() }()

	var snapshots []UsageSummary
	run.SetOnUsage(func(u UsageSummary) {
		snapshots = append(snapshots, u)
	})

	run.RecordUsage(
		&genai.GenerateContentResponseUsageMetadata{
			PromptTokenCount:        50_000,
			CandidatesTokenCount:    200,
			ThoughtsTokenCount:      100,
			CachedContentTokenCount: 8_000,
			TotalTokenCount:         50_200,
		},
		map[string]any{
			contracts.HostedToolStatusesMetadataKey:   []map[string]any{{"name": "web_search", "status": "completed"}},
			contracts.EstimatedInputTokensMetadataKey: int64(5_000),
		},
	)
	run.RecordUsage(
		&genai.GenerateContentResponseUsageMetadata{
			PromptTokenCount:        15_000,
			CandidatesTokenCount:    300,
			ThoughtsTokenCount:      50,
			CachedContentTokenCount: 4_000,
		},
		nil,
	)

	if len(snapshots) != 2 {
		t.Fatalf("onUsage callbacks = %d, want 2", len(snapshots))
	}
	got := run.Usage()
	if got == nil {
		t.Fatal("Usage() = nil, want summary")
	}
	if got.InputTokens != 65_000 || got.OutputTokens != 500 || got.ThinkingTokens != 150 || got.CachedTokens != 12_000 || got.TotalTokens != 65_500 {
		t.Fatalf("unexpected totals: %+v", *got)
	}
	if got.CacheHitInputTokens != 20_000 || got.CacheHitCachedTokens != 9_000 || !got.CacheHitEstimated {
		t.Fatalf("unexpected cache hit metrics: %+v", *got)
	}
}
