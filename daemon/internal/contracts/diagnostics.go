package contracts

const ProtocolAnomaliesMetadataKey = "tuke.protocol.anomalies"

// ResponseIDMetadataKey carries the provider response identity from the model
// bridge through ADK partial and canonical events.
const ResponseIDMetadataKey = "response_id"

// StreamResetMetadataKey marks a partial ADK response as a tombstone for the
// current streamed preview. It is never persisted by SessionService, but it is
// projected into the active run buffer so reconnecting clients can replay the
// same partial -> reset -> retry sequence.
const StreamResetMetadataKey = "tuke.stream.reset"

// HostedToolStatusMetadataKey carries a display-only hosted-tool lifecycle
// update through ADK. These updates are partial previews: SessionService does
// not persist them, while the active run buffer can replay them after a client
// reconnects.
const HostedToolStatusMetadataKey = "tuke.hosted_tool.status"

// HostedToolStatusesMetadataKey carries ordered display-only hosted-tool
// lifecycle records persisted on canonical model responses, each anchored to
// the Content.Parts index (`part_index`) at which it first occurred.
const HostedToolStatusesMetadataKey = "tuke.hosted_tool.statuses"

// PromptCacheDiagnosticsMetadataKey carries provider-reported prompt cache
// diagnostics (such as OpenAI Responses prompt_cache_diagnostics) on canonical
// model responses when diagnostics are requested and returned.
const PromptCacheDiagnosticsMetadataKey = "tuke.prompt_cache.diagnostics"

// CompactionStatusMetadataKey carries a display-only local context compaction
// lifecycle update ("compacting" -> "completed" / "failed") through ADK
// partial events. SessionService does not persist these partial previews;
// persisted ADK compaction events (Actions.Compaction) provide the durable
// completed record on session reload.
const CompactionStatusMetadataKey = "tuke.compaction.status"

// CompactionRecordMetadataKey carries durable metadata (trigger, estimated
// token budgets before/after compaction, and compacted event count) on
// persisted ADK compaction events (Actions.Compaction).
const CompactionRecordMetadataKey = "tuke.compaction.record"

const (
	CompactionStatusCompacting = "compacting"
	CompactionStatusCompleted  = "completed"
	CompactionStatusFailed     = "failed"

	CompactionTriggerThreshold = "threshold"
	CompactionTriggerIdle      = "idle"
)

// LLMCallDiagnostics carries non-fatal provider protocol anomalies observed
// while decoding one model call. Keys are stable, low-cardinality anomaly
// codes suitable for logs, spans, and metrics.
type LLMCallDiagnostics struct {
	ProtocolAnomalies map[string]int64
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
