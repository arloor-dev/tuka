package contracts

import (
	"encoding/json"
	"math"
)

const (
	UsageInputUncachedTokensMetadataKey  = "tuka.usage.input_uncached_tokens"
	UsageCacheWriteTokensMetadataKey     = "tuka.usage.cache_write_tokens"
	EstimatedInputTokensMetadataKey      = "tuka.context.estimated_input_tokens"
	ContextBudgetMarginTokensMetadataKey = "tuka.context.budget_margin_tokens"
	ContextWindowTokensMetadataKey       = "tuka.context.provider_window_tokens"
)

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

// SubagentUsage aggregates completed LLM call token usage for one subagent run,
// matching the main-agent desktop usage metrics and hosted-tool cache-rate estimation.
type SubagentUsage struct {
	InputTokens          int64 `json:"inputTokens"`
	OutputTokens         int64 `json:"outputTokens"`
	ThinkingTokens       int64 `json:"thinkingTokens,omitempty"`
	CachedTokens         int64 `json:"cachedTokens,omitempty"`
	TotalTokens          int64 `json:"totalTokens"`
	CacheHitInputTokens  int64 `json:"cacheHitInputTokens,omitempty"`
	CacheHitCachedTokens int64 `json:"cacheHitCachedTokens,omitempty"`
	CacheHitEstimated    bool  `json:"cacheHitEstimated,omitempty"`
}

// SubagentCompaction captures cumulative local context compaction state for one
// subagent run so both live SSE and persisted/background UI projections agree.
type SubagentCompaction struct {
	Count        int    `json:"count"`
	Status       string `json:"status,omitempty"`
	BudgetBefore int    `json:"budgetBefore,omitempty"`
	BudgetAfter  int    `json:"budgetAfter,omitempty"`
	Threshold    int    `json:"threshold,omitempty"`
	EventCount   int    `json:"eventCount,omitempty"`
	Error        string `json:"error,omitempty"`
}

// SubagentStepRecord captures one executed subagent CLI step so desktop/web/mobile
// clients can render both live and historical step timelines, including screenshots.
type SubagentStepRecord struct {
	Step           int    `json:"step"`
	Action         string `json:"action"`
	ScreenshotPath string `json:"screenshot_path,omitempty"`
}
