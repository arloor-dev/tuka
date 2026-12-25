package contracts

const ProtocolAnomaliesMetadataKey = "tuka.protocol.anomalies"

// ResponseIDMetadataKey carries the provider response identity from the model
// bridge through ADK partial and canonical events.
const ResponseIDMetadataKey = "response_id"

// StreamResetMetadataKey marks a partial ADK response as a tombstone for the
// current streamed preview. It is never persisted by SessionService, but it is
// projected into the active run buffer so reconnecting clients can replay the
// same partial -> reset -> retry sequence.
const StreamResetMetadataKey = "tuka.stream.reset"

// HostedToolStatusMetadataKey carries a display-only hosted-tool lifecycle
// update through ADK. These updates are partial previews: SessionService does
// not persist them, while the active run buffer can replay them after a client
// reconnects.
const HostedToolStatusMetadataKey = "tuka.hosted_tool.status"

// HostedToolStatusesMetadataKey carries ordered display-only hosted-tool
// lifecycle records persisted on canonical model responses, each anchored to
// the Content.Parts index (`part_index`) at which it first occurred.
const HostedToolStatusesMetadataKey = "tuka.hosted_tool.statuses"

// PromptCacheDiagnosticsMetadataKey carries provider-reported prompt cache
// diagnostics (such as OpenAI Responses prompt_cache_diagnostics) on canonical
// model responses when diagnostics are requested and returned.
const PromptCacheDiagnosticsMetadataKey = "tuka.prompt_cache.diagnostics"

// PromptCacheAnomaliesMetadataKey carries lightweight client-detected prompt
// cache prefix-pollution or unexpected-miss alerts on canonical model responses
// so UIs can surface cache regressions immediately without exposing prompt text.
const PromptCacheAnomaliesMetadataKey = "tuka.prompt_cache.anomalies"

// PromptCacheAnomalyRecord is a privacy-safe UI/persistence projection of a
// single runtime prompt cache anomaly.
type PromptCacheAnomalyRecord struct {
	Code    string `json:"code"`
	Summary string `json:"summary"`
}

// CompatibilityNoticesMetadataKey carries non-fatal provider compatibility
// notices (such as automatic optional parameter downgrades on third-party
// gateways) on canonical model responses so UIs can inform the user.
const CompatibilityNoticesMetadataKey = "tuka.compatibility.notices"

// CompatibilityNoticeRecord is a privacy-safe UI/persistence projection of a
// single runtime provider compatibility notice.
type CompatibilityNoticeRecord struct {
	Code    string `json:"code"`
	Summary string `json:"summary"`
}

const (
	CompatibilityNoticeGatewayParamsDowngraded = "gateway_params_downgraded"
)

// CompactionStatusMetadataKey carries a display-only local context compaction
// lifecycle update ("compacting" -> "completed" / "failed") through ADK
// partial events. SessionService does not persist these partial previews;
// persisted ADK compaction events (Actions.Compaction) provide the durable
// completed record on session reload.
const CompactionStatusMetadataKey = "tuka.compaction.status"

// CompactionRecordMetadataKey carries durable metadata (trigger, estimated
// token budgets before/after compaction, and compacted event count) on
// persisted ADK compaction events (Actions.Compaction).
const CompactionRecordMetadataKey = "tuka.compaction.record"

const (
	CompactionStatusCompacting = "compacting"
	CompactionStatusCompleted  = "completed"
	CompactionStatusFailed     = "failed"

	CompactionTriggerThreshold = "threshold"
	CompactionTriggerIdle      = "idle"
	CompactionTriggerManual    = "manual"
)

const (
	CacheAnomalyMissingKey           = "missing_cache_key"
	CacheAnomalyToolsMutated         = "tools_mutated"
	CacheAnomalySystemMutated        = "system_mutated"
	CacheAnomalyHistoryPrefixMutated = "history_prefix_mutated"
	CacheAnomalyUnexpectedMiss       = "unexpected_cache_miss"
	CacheAnomalyStalled              = "cache_read_stalled"
)

// LLMCallDiagnostics carries non-fatal protocol and prompt cache anomalies
// observed during one model call. Keys are stable, low-cardinality anomaly
// codes suitable for logs, spans, and metrics.
type LLMCallDiagnostics struct {
	ProtocolAnomalies map[string]int64
	CacheAnomalies    map[string]int64
}

func (d *LLMCallDiagnostics) AddProtocolAnomaly(code string) {
	if d == nil || code == "" {
		return
	}
	if d.ProtocolAnomalies == nil {
		d.ProtocolAnomalies = make(map[string]int64)
	}
	d.ProtocolAnomalies[code]++
}

func (d *LLMCallDiagnostics) AddCacheAnomaly(code string) {
	if d == nil || code == "" {
		return
	}
	if d.CacheAnomalies == nil {
		d.CacheAnomalies = make(map[string]int64)
	}
	d.CacheAnomalies[code]++
}
