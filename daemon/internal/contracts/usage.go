package contracts

import (
	"encoding/json"
	"math"
)

const (
	UsageInputUncachedTokensMetadataKey  = "tuka.usage.input_uncached_tokens"
	UsageCacheWriteTokensMetadataKey     = "tuka.usage.cache_write_tokens"
	UsageDurationMsMetadataKey           = "tuka.usage.duration_ms"
	UsageTTFTMsMetadataKey               = "tuka.usage.ttft_ms"
	UsageDecodeMsMetadataKey             = "tuka.usage.decode_ms"
	UsageDecodeTokensMetadataKey         = "tuka.usage.decode_tokens"
	UsageDecodeEstimatedMetadataKey      = "tuka.usage.decode_estimated"
	EstimatedInputTokensMetadataKey      = "tuka.context.estimated_input_tokens"
	ContextBudgetMarginTokensMetadataKey = "tuka.context.budget_margin_tokens"
	ContextWindowTokensMetadataKey       = "tuka.context.provider_window_tokens"
)

// LiveLLMMetrics carries ephemeral per-call streaming throughput and latency
// snapshots emitted during an active main-agent run.
type LiveLLMMetrics struct {
	Phase        string  `json:"phase"`
	Estimated    bool    `json:"estimated"`
	OutputTokens int64   `json:"outputTokens,omitempty"`
	DecodeTPS    float64 `json:"decodeTps,omitempty"`
	TTFTMs       int64   `json:"ttftMs,omitempty"`
	DecodeMs     int64   `json:"decodeMs,omitempty"`
}

// TokenUsage is the canonical token accounting reported by a provider.
// InputUncachedTokens is intentionally distinct from CacheWriteTokens: a
// DeepSeek prompt-cache miss means uncached input, not a cache write.
type TokenUsage struct {
	InputTokens         int64 `json:"input_tokens"`
	InputUncachedTokens int64 `json:"input_uncached_tokens,omitempty"`
	OutputTokens        int64 `json:"output_tokens"`
	ReasoningTokens     int64 `json:"reasoning_tokens,omitempty"`
	CacheReadTokens     int64 `json:"cache_read_tokens,omitempty"`
	CacheWriteTokens    int64 `json:"cache_write_tokens,omitempty"`
	TotalTokens         int64 `json:"total_tokens"`
	ProviderBilledUnits int64 `json:"provider_billed_units,omitempty"`
}

func (u TokenUsage) Normalized() TokenUsage {
	if u.TotalTokens == 0 {
		u.TotalTokens = u.InputTokens + u.OutputTokens
	}
	return u
}

func (u *TokenUsage) Add(v TokenUsage) {
	u.InputTokens += v.InputTokens
	u.InputUncachedTokens += v.InputUncachedTokens
	u.OutputTokens += v.OutputTokens
	u.ReasoningTokens += v.ReasoningTokens
	u.CacheReadTokens += v.CacheReadTokens
	u.CacheWriteTokens += v.CacheWriteTokens
	u.ProviderBilledUnits += v.ProviderBilledUnits
	u.TotalTokens = u.InputTokens + u.OutputTokens
}

// MetadataTokenCount reads token counters both before persistence (integer Go
// values) and after JSON-backed session persistence (float64/json.Number).
func MetadataTokenCount(metadata map[string]any, key string) (int64, bool) {
	if metadata == nil {
		return 0, false
	}
	switch value := metadata[key].(type) {
	case int:
		if value < 0 {
			return 0, false
		}
		return int64(value), true
	case int32:
		if value < 0 {
			return 0, false
		}
		return int64(value), true
	case int64:
		if value < 0 {
			return 0, false
		}
		return value, true
	case float64:
		if math.IsNaN(value) || math.IsInf(value, 0) || math.Trunc(value) != value || value < 0 || value >= float64(math.MaxInt64) {
			return 0, false
		}
		return int64(value), true
	case json.Number:
		parsed, err := value.Int64()
		return parsed, err == nil && parsed >= 0
	default:
		return 0, false
	}
}
