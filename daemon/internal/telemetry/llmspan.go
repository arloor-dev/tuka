package telemetry

import (
	"context"
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"sort"
	"sync"

	"go.opentelemetry.io/otel/attribute"
	"go.opentelemetry.io/otel/trace"
	"google.golang.org/adk/v2/model"
	"google.golang.org/genai"

	"github.com/arloor/tuka/daemon/internal/contracts"
)

// LLMSpanEnricher annotates the ADK generate_content span with the
// veadk-aligned gen_ai.* attributes and message events that APMPlus
// renders in the LLM detail view. serverAddress is the provider API base.
type LLMSpanEnricher struct {
	serverAddress string
	promptStates  promptTraceStore
}

const maxPromptTraceStates = 4096

type promptTraceScope struct {
	appName               string
	userID                string
	sessionID             string
	invocationID          string
	agentName             string
	system                string
	modelName             string
	systemInstructionHash [sha256.Size]byte
}

type promptTraceStore struct {
	mu       sync.Mutex
	states   map[promptTraceScope]*promptTraceState
	sequence uint64
}

type promptTraceState struct {
	initialized    bool
	previous       [][sha256.Size]byte
	previousSpanID string
	lastUsed       uint64
}

type promptTraceItem struct {
	role        string
	part        *genai.Part
	fingerprint [sha256.Size]byte
}

type promptInvocationContext interface {
	InvocationID() string
	UserContent() *genai.Content
}

func NewLLMSpanEnricher(serverAddress string) *LLMSpanEnricher {
	return &LLMSpanEnricher{serverAddress: serverAddress}
}

// EnrichLLMRequestSpan sets the request-side attributes, prompt
// attributes, and conversation message events on the current span.
func (e *LLMSpanEnricher) EnrichLLMRequestSpan(ctx context.Context, span trace.Span, request *model.LLMRequest, modelName string, stream bool) {
	if e == nil || !span.IsRecording() || request == nil {
		return
	}
	items := promptTraceItems(request.Contents)
	deltaStart, isDelta, baseSpanID := e.promptDelta(ctx, span, request, modelName, items)
	attrs := []attribute.KeyValue{
		attribute.String("gen_ai.operation.name", "chat"),
		attribute.String("gen_ai.request.model", modelName),
		// Use the requested model as a fallback. The response hook overwrites
		// this with the provider-returned model version when one is available.
		attribute.String("gen_ai.response.model", modelName),
		attribute.String("gen_ai.request.type", "chat"),
		attribute.Bool("gen_ai.is_streaming", stream),
		attribute.Bool("gen_ai.prompt.is_delta", isDelta),
		attribute.Int("gen_ai.prompt.delta_start_index", deltaStart),
	}
	if baseSpanID != "" {
		attrs = append(attrs, attribute.String("gen_ai.prompt.base_span_id", baseSpanID))
	}
	if e.serverAddress != "" {
		attrs = append(attrs, attribute.String("server.address", e.serverAddress))
	}
	if cfg := request.Config; cfg != nil {
		if cfg.MaxOutputTokens > 0 {
			attrs = append(attrs, attribute.Int64("gen_ai.request.max_tokens", int64(cfg.MaxOutputTokens)))
		}
		if cfg.Temperature != nil {
			attrs = append(attrs, attribute.Float64("gen_ai.request.temperature", float64(*cfg.Temperature)))
		}
		if cfg.TopP != nil {
			attrs = append(attrs, attribute.Float64("gen_ai.request.top_p", float64(*cfg.TopP)))
		}
	}
	span.SetAttributes(attrs...)
	if !traceContent() {
		return
	}
	setPromptAttributes(span, items[deltaStart:])
	addMessageEvents(span, request, deltaPromptContents(request.Contents, deltaStart), !isDelta)
}

// promptDelta advances an invocation-scoped prompt baseline. The first model
// call starts at the invocation's UserContent and never depends on a preceding
// trace. Later calls only compare against the preceding request from this same
// invocation.
func (e *LLMSpanEnricher) promptDelta(
	ctx context.Context,
	span trace.Span,
	request *model.LLMRequest,
	modelName string,
	items []promptTraceItem,
) (start int, delta bool, baseSpanID string) {
	invocationID, userItems := promptInvocation(ctx)
	scope, ok := promptTraceScopeFromContext(ctx, request, modelName, invocationID)
	if !ok {
		return 0, false, ""
	}

	store := &e.promptStates
	store.mu.Lock()
	defer store.mu.Unlock()
	if store.states == nil {
		store.states = make(map[promptTraceScope]*promptTraceState)
	}
	state := store.states[scope]
	if state == nil {
		if len(store.states) >= maxPromptTraceStates {
			store.evictOldest()
		}
		state = &promptTraceState{}
		store.states[scope] = state
	}
	store.sequence++
	state.lastUsed = store.sequence
	baseSpanID = state.previousSpanID
	if !state.initialized {
		if currentTurnStart, found := promptSuffixStart(items, userItems); found {
			start = currentTurnStart
		}
	} else if len(items) >= len(state.previous) {
		delta = true
		start = len(state.previous)
		for index, previous := range state.previous {
			if items[index].fingerprint != previous {
				start = 0
				delta = false
				break
			}
		}
	}
	state.initialized = true
	state.previous = make([][sha256.Size]byte, len(items))
	for index, item := range items {
		state.previous[index] = item.fingerprint
	}
	spanContext := span.SpanContext()
	if spanID := spanContext.SpanID(); spanID.IsValid() {
		state.previousSpanID = spanID.String()
	} else {
		state.previousSpanID = ""
	}
	if !delta {
		baseSpanID = ""
	}
	return start, delta, baseSpanID
}

func promptInvocation(ctx context.Context) (string, []promptTraceItem) {
	invocation, ok := ctx.(promptInvocationContext)
	if !ok || invocation.InvocationID() == "" || invocation.UserContent() == nil {
		return "", nil
	}
	return invocation.InvocationID(), promptTraceItems([]*genai.Content{invocation.UserContent()})
}

func promptSuffixStart(items, suffix []promptTraceItem) (int, bool) {
	if len(suffix) == 0 || len(items) < len(suffix) {
		return 0, false
	}
	start := len(items) - len(suffix)
	for index := range suffix {
		if items[start+index].fingerprint != suffix[index].fingerprint {
			return 0, false
		}
	}
	return start, true
}

func promptTraceScopeFromContext(ctx context.Context, request *model.LLMRequest, modelName, invocationID string) (promptTraceScope, bool) {
	info, ok := runInfoFromContext(ctx)
	if !ok || info.AppName == "" || info.UserID == "" || info.SessionID == "" || invocationID == "" {
		return promptTraceScope{}, false
	}
	scope := promptTraceScope{
		appName: info.AppName, userID: info.UserID, sessionID: info.SessionID,
		invocationID: invocationID, agentName: info.AgentName, system: info.System, modelName: modelName,
	}
	if request != nil && request.Config != nil && request.Config.SystemInstruction != nil {
		raw, _ := json.Marshal(request.Config.SystemInstruction)
		scope.systemInstructionHash = sha256.Sum256(raw)
	}
	return scope, true
}

func (s *promptTraceStore) evictOldest() {
	var oldestScope promptTraceScope
	var oldestSequence uint64
	found := false
	for scope, state := range s.states {
		if !found || state.lastUsed < oldestSequence {
			oldestScope = scope
			oldestSequence = state.lastUsed
			found = true
		}
	}
	if found {
		delete(s.states, oldestScope)
	}
}

// EnrichLLMResponseSpan sets the response-side attributes, completion
// attributes, and choice events on the current span.
func (e *LLMSpanEnricher) EnrichLLMResponseSpan(span trace.Span, response *model.LLMResponse) {
	if e == nil || !span.IsRecording() || response == nil {
		return
	}
	attrs := make([]attribute.KeyValue, 0, 6)
	if response.ModelVersion != "" {
		attrs = append(attrs, attribute.String("gen_ai.response.model", response.ModelVersion))
	}
	if response.CustomMetadata != nil {
		if responseID, ok := response.CustomMetadata["response_id"].(string); ok && responseID != "" {
			attrs = append(attrs, attribute.String("gen_ai.response.id", responseID))
		}
		if tokens, ok := contracts.MetadataTokenCount(response.CustomMetadata, contracts.UsageInputUncachedTokensMetadataKey); ok {
			attrs = append(attrs, attribute.Int64("gen_ai.usage.uncached_input_tokens", tokens))
		}
		if tokens, ok := contracts.MetadataTokenCount(response.CustomMetadata, contracts.UsageCacheWriteTokensMetadataKey); ok {
			attrs = append(attrs, attribute.Int64("gen_ai.usage.cache_write_input_tokens", tokens))
		}
		for _, key := range []string{
			contracts.EstimatedInputTokensMetadataKey,
			contracts.ContextBudgetMarginTokensMetadataKey,
			contracts.ContextWindowTokensMetadataKey,
		} {
			if tokens, ok := contracts.MetadataTokenCount(response.CustomMetadata, key); ok {
				attrs = append(attrs, attribute.Int64(key, tokens))
			}
		}
		if anomalies, ok := response.CustomMetadata[contracts.ProtocolAnomaliesMetadataKey].(map[string]int64); ok {
			anomalyTypes := make([]string, 0, len(anomalies))
			var anomalyCount int64
			for anomalyType, count := range anomalies {
				if count > 0 {
					anomalyTypes = append(anomalyTypes, anomalyType)
					anomalyCount += count
				}
			}
			if anomalyCount > 0 {
				sort.Strings(anomalyTypes)
				attrs = append(attrs,
					attribute.Int64("gen_ai.response.protocol_anomaly_count", anomalyCount),
					attribute.StringSlice("gen_ai.response.protocol_anomaly_types", anomalyTypes),
				)
			}
		}
	}
	if usage := response.UsageMetadata; usage != nil {
		// ADK owns input/output, reasoning, cache-read and finish-reason
		// semantic-convention attributes on generate_content spans. Only add the
		// total that ADK does not currently expose; writing compatibility aliases
		// here makes APMPlus display the same usage twice.
		attrs = append(attrs, attribute.Int64("gen_ai.usage.total_tokens", int64(usage.TotalTokenCount)))
	}
	span.SetAttributes(attrs...)
	if !traceContent() || response.Content == nil {
		return
	}
	setCompletionAttributes(span, response.Content)
	addChoiceEvent(span, response.Content)
}

// setPromptAttributes mirrors veadk's llm_gen_ai_prompt: one indexed
// prompt entry per content part.

func setPromptAttributes(span trace.Span, items []promptTraceItem) {
	for index, item := range items {
		prefix := fmt.Sprintf("gen_ai.prompt.%d", index)
		var attrs []attribute.KeyValue
		switch {
		case item.part.FunctionCall != nil:
			attrs = append(attrs, toolCallAttributes(prefix, item.part.FunctionCall)...)
		case item.part.FunctionResponse != nil:
			attrs = append(attrs,
				attribute.String(prefix+".role", item.role),
				attribute.String(prefix+".content", jsonString(item.part.FunctionResponse.Response)),
			)
		case item.part.Text != "":
			attrs = append(attrs,
				attribute.String(prefix+".role", item.role),
				attribute.String(prefix+".content", item.part.Text),
			)
		}
		span.SetAttributes(attrs...)
	}
}

func promptTraceItems(contents []*genai.Content) []promptTraceItem {
	var items []promptTraceItem
	for _, content := range contents {
		if content == nil {
			continue
		}
		for _, part := range content.Parts {
			if part == nil {
				continue
			}
			fingerprint := struct {
				Role    string `json:"role"`
				Kind    string `json:"kind"`
				ID      string `json:"id,omitempty"`
				Name    string `json:"name,omitempty"`
				Payload string `json:"payload,omitempty"`
				Thought bool   `json:"thought,omitempty"`
			}{Role: content.Role}
			switch {
			case part.FunctionCall != nil:
				fingerprint.Kind = "function_call"
				fingerprint.ID = part.FunctionCall.ID
				fingerprint.Name = part.FunctionCall.Name
				fingerprint.Payload = jsonString(part.FunctionCall.Args)
			case part.FunctionResponse != nil:
				fingerprint.Kind = "function_response"
				fingerprint.ID = part.FunctionResponse.ID
				fingerprint.Name = part.FunctionResponse.Name
				fingerprint.Payload = jsonString(part.FunctionResponse.Response)
			case part.Text != "":
				fingerprint.Kind = "text"
				fingerprint.Payload = part.Text
				fingerprint.Thought = part.Thought
			default:
				continue
			}
			raw, _ := json.Marshal(fingerprint)
			items = append(items, promptTraceItem{
				role: content.Role, part: part,
				fingerprint: sha256.Sum256(raw),
			})
		}
	}
	return items
}

// deltaPromptContents projects the flattened delta back into role-grouped
// contents so gen_ai.* message events carry the same increment as attributes.
func deltaPromptContents(contents []*genai.Content, start int) []*genai.Content {
	remaining := start
	var delta []*genai.Content
	for _, content := range contents {
		if content == nil {
			continue
		}
		projected := &genai.Content{Role: content.Role}
		for _, part := range content.Parts {
			if part == nil || !traceablePromptPart(part) {
				continue
			}
			if remaining > 0 {
				remaining--
				continue
			}
			projected.Parts = append(projected.Parts, part)
		}
		if len(projected.Parts) > 0 {
			delta = append(delta, projected)
		}
	}
	return delta
}

func traceablePromptPart(part *genai.Part) bool {
	return part.FunctionCall != nil || part.FunctionResponse != nil || part.Text != ""
}

// setCompletionAttributes mirrors veadk's llm_gen_ai_completion.
func setCompletionAttributes(span trace.Span, content *genai.Content) {
	index := 0
	for _, part := range content.Parts {
		if part == nil {
			continue
		}
		var attrs []attribute.KeyValue
		switch {
		case part.FunctionCall != nil:
			attrs = append(attrs, toolCallAttributes(fmt.Sprintf("gen_ai.completion.%d", index), part.FunctionCall)...)
		case part.Text != "":
			attrs = append(attrs,
				attribute.String(fmt.Sprintf("gen_ai.completion.%d.role", index), content.Role),
				attribute.String(fmt.Sprintf("gen_ai.completion.%d.content", index), part.Text),
			)
		}
		if len(attrs) > 0 {
			span.SetAttributes(attrs...)
			index++
		}
	}
}

func toolCallAttributes(prefix string, call *genai.FunctionCall) []attribute.KeyValue {
	id := call.ID
	if id == "" {
		id = "<unkown_function_call_id>"
	}
	name := call.Name
	if name == "" {
		name = "<unknown_function_name>"
	}
	arguments := jsonString(call.Args)
	if call.Args == nil {
		arguments = "{}"
	}
	return []attribute.KeyValue{
		attribute.String(prefix+".tool_calls.0.id", id),
		attribute.String(prefix+".tool_calls.0.type", "function"),
		attribute.String(prefix+".tool_calls.0.function.name", name),
		attribute.String(prefix+".tool_calls.0.function.arguments", arguments),
	}
}

// addMessageEvents mirrors veadk's llm_gen_ai_messages: one system event,
// then user / tool / assistant events in request order.
func addMessageEvents(span trace.Span, request *model.LLMRequest, contents []*genai.Content, includeSystem bool) {
	if includeSystem && request.Config != nil && request.Config.SystemInstruction != nil {
		text := contentText(request.Config.SystemInstruction)
		if text != "" {
			span.AddEvent("gen_ai.system.message", trace.WithAttributes(
				attribute.String("role", "system"),
				attribute.String("content", text),
			))
		}
	}
	for _, content := range contents {
		if content == nil {
			continue
		}
		switch content.Role {
		case genai.RoleUser, "":
			addUserMessageEvents(span, content)
		case genai.RoleModel:
			addAssistantMessageEvent(span, content)
		}
	}
}

func addUserMessageEvents(span trace.Span, content *genai.Content) {
	attrs := []attribute.KeyValue{attribute.String("role", content.Role)}
	for index, part := range content.Parts {
		if part == nil {
			continue
		}
		if part.FunctionResponse != nil {
			span.AddEvent("gen_ai.tool.message", trace.WithAttributes(
				attribute.String("role", "tool"),
				attribute.String("id", part.FunctionResponse.ID),
				attribute.String("content", jsonString(part.FunctionResponse.Response)),
			))
			continue
		}
		if part.Text != "" {
			if len(content.Parts) == 1 {
				attrs = append(attrs, attribute.String("content", part.Text))
			} else {
				attrs = append(attrs,
					attribute.String(fmt.Sprintf("parts.%d.type", index), "text"),
					attribute.String(fmt.Sprintf("parts.%d.text", index), part.Text),
				)
			}
		}
	}
	if len(attrs) > 1 {
		span.AddEvent("gen_ai.user.message", trace.WithAttributes(attrs...))
	}
}

func addAssistantMessageEvent(span trace.Span, content *genai.Content) {
	attrs := []attribute.KeyValue{attribute.String("role", content.Role)}
	for index, part := range content.Parts {
		if part == nil {
			continue
		}
		if part.Text != "" {
			attrs = append(attrs,
				attribute.String(fmt.Sprintf("parts.%d.type", index), "text"),
				attribute.String(fmt.Sprintf("parts.%d.text", index), part.Text),
			)
		}
		if part.FunctionCall != nil {
			// veadk keys these tool_calls.0.* without a prefix here.
			id := part.FunctionCall.ID
			if id == "" {
				id = "<unkown_function_call_id>"
			}
			name := part.FunctionCall.Name
			if name == "" {
				name = "<unknown_function_name>"
			}
			arguments := jsonString(part.FunctionCall.Args)
			if part.FunctionCall.Args == nil {
				arguments = "{}"
			}
			attrs = append(attrs,
				attribute.String("tool_calls.0.id", id),
				attribute.String("tool_calls.0.type", "function"),
				attribute.String("tool_calls.0.function.name", name),
				attribute.String("tool_calls.0.function.arguments", arguments),
			)
		}
	}
	if len(attrs) > 1 {
		span.AddEvent("gen_ai.assistant.message", trace.WithAttributes(attrs...))
	}
}

// addChoiceEvent mirrors veadk's llm_gen_ai_choice.
func addChoiceEvent(span trace.Span, content *genai.Content) {
	attrs := []attribute.KeyValue{attribute.String("message.role", content.Role)}
	parts := content.Parts
	if len(parts) == 1 && parts[0] != nil {
		part := parts[0]
		if part.Text != "" {
			attrs = append(attrs, attribute.String("message.content", part.Text))
		} else if part.FunctionCall != nil {
			attrs = append(attrs, toolCallAttributes("message", part.FunctionCall)...)
		}
	} else {
		for index, part := range parts {
			if part == nil {
				continue
			}
			if part.Text != "" {
				attrs = append(attrs,
					attribute.String(fmt.Sprintf("message.parts.%d.type", index), "text"),
					attribute.String(fmt.Sprintf("message.parts.%d.text", index), part.Text),
				)
			}
			if part.FunctionCall != nil {
				attrs = append(attrs, toolCallAttributes("message", part.FunctionCall)...)
			}
		}
	}
	if len(attrs) > 1 {
		span.AddEvent("gen_ai.choice", trace.WithAttributes(attrs...))
	}
}

func contentText(content *genai.Content) string {
	text := ""
	for _, part := range content.Parts {
		if part != nil {
			text += part.Text
		}
	}
	return text
}

func jsonString(value any) string {
	raw, err := json.Marshal(value)
	if err != nil {
		return fmt.Sprintf("%v", value)
	}
	return string(raw)
}
