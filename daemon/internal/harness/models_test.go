package harness

import "testing"

func TestNativeCompactionConfigUsesTailRetentionOnly(t *testing.T) {
	retention := 10
	cfg, err := nativeCompactionConfig(ModelConfig{
		EnableLocalCompaction: true,
		MaxInputTokens:        500_000,
		TriggerRatio:          0.80,
		EventRetentionSize:    &retention,
	})
	if err != nil {
		t.Fatal(err)
	}
	if cfg == nil {
		t.Fatal("compaction config is nil")
	}
	if cfg.TokenThreshold != 400_000 {
		t.Fatalf("TokenThreshold = %d, want 400000", cfg.TokenThreshold)
	}
	if cfg.EventRetentionSize != 10 {
		t.Fatalf("EventRetentionSize = %d, want 10", cfg.EventRetentionSize)
	}
	if cfg.CompactionInterval != 0 || cfg.OverlapSize != 0 {
		t.Fatalf("sliding window unexpectedly enabled: interval=%d overlap=%d", cfg.CompactionInterval, cfg.OverlapSize)
	}
	if cfg.Summarizer != nil {
		t.Fatal("Summarizer should be nil so the runner installs the official LLMSummarizer")
	}
}

func TestNativeCompactionConfigDisabled(t *testing.T) {
	cfg, err := nativeCompactionConfig(ModelConfig{MaxInputTokens: 500_000, EnableLocalCompaction: false})
	if err != nil {
		t.Fatal(err)
	}
	if cfg != nil {
		t.Fatalf("disabled compaction = %#v, want nil", cfg)
	}
}

func TestNativeCompactionConfigRejectsZeroRetention(t *testing.T) {
	retention := 0
	if _, err := nativeCompactionConfig(ModelConfig{
		EnableLocalCompaction: true,
		MaxInputTokens:        270_000,
		EventRetentionSize:    &retention,
	}); err == nil {
		t.Fatal("zero EventRetentionSize unexpectedly accepted")
	}
}
