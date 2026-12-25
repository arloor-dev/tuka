package contextcompact

import (
	"context"
	"encoding/json"
	"fmt"
	"slices"
	"strings"
	"time"

	"github.com/arloor/tuka/daemon/internal/asynctask"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	"google.golang.org/adk/v2/tuka/compactionbridge"
	"google.golang.org/genai"
)

func (s *Summarizer) summarizeCacheSafeFork(ctx context.Context, events []*session.Event) (result compaction.SummarizeResult, err error) {
	if len(events) == 0 {
		return compaction.SummarizeResult{}, nil
	}
	start := time.Now()
	prefix, hasPrefix := compactionbridge.PrefixFromContext(ctx)
	var contents []*genai.Content
	forkedContents := false
	if hasPrefix && len(prefix.Contents) > 0 {
		contents = slices.Clone(prefix.Contents)
		forkedContents = true
	} else {
		contents = eventsToContents(events)
		if s.GetGoogleLLMVariant() != genai.BackendUnspecified {
			textifyUnsignedToolExchanges(contents)
		}
	}
	contents = asynctask.VisibleContents(ctx, contents)
	if len(contents) == 0 {
		return compaction.SummarizeResult{}, nil
	}
	contents = append(contents, genai.NewContentFromText(s.promptTemplate, genai.RoleUser))

	if s.logger != nil {
		defer func() {
			attrs := []any{"compaction_mode", string(s.mode),
				"events", len(events),
				"contents", len(contents) - 1,
				"fork_prefix", hasPrefix,
				"fork_contents", forkedContents,
				"duration", time.Since(start),
			}
			if err != nil {
				s.logger.Warn("context compaction failed", append(attrs, "error", err)...)
				return
			}
			s.logger.Info("context compaction summary generated", attrs...)
		}()
	}

	timeoutCtx, cancel := context.WithTimeout(ctx, s.timeout)
	defer cancel()
	ctx = preserveCacheIdentity(timeoutCtx, ctx)

	cfg := &genai.GenerateContentConfig{}
	if hasPrefix {
		cfg.SystemInstruction = prefix.SystemInstruction
		cfg.Tools = prefix.Tools
		// Hosted tools may be present even when the ADK function list is empty.
		cfg.ToolConfig = &genai.ToolConfig{
			FunctionCallingConfig: &genai.FunctionCallingConfig{
				Mode: genai.FunctionCallingConfigModeNone,
			},
		}
	}
	if estimator, ok := s.model.(interface {
		SummaryLimit(context.Context, int64) int64
	}); ok {
		if available := estimator.SummaryLimit(ctx, 0); available > 0 {
			if output := min(int64(8192), available/8); output > 0 {
				cfg.MaxOutputTokens = int32(output)
			}
		}
	}

	request := &model.LLMRequest{
		Model:    s.model.Name(),
		Config:   cfg,
		Contents: contents,
	}
	for response, err := range s.model.GenerateContent(ctx, request, false) {
		if err != nil {
			return compaction.SummarizeResult{}, fmt.Errorf("compaction model call: %w", err)
		}
		if response == nil || response.Partial {
			continue
		}
		result.Usage = response.UsageMetadata
		if reason := response.FinishReason; reason != "" && reason != genai.FinishReasonStop {
			return result, fmt.Errorf("compaction summary is incomplete (finish reason %q)", reason)
		}
		if parts := proseParts(response.Content); hasProse(parts) {
			summary := strings.TrimSpace(strings.Join(parts, "\n"))
			// RoleUser applies only to the summarizer result. ADK v2.8 stores
			// the summary as RoleModel. If replay ends on that summary,
			// ContentsRequestProcessor appends a synthetic user turn.
			result.Content = genai.NewContentFromText(continuationHeader+summary, genai.RoleUser)
			return result, nil
		}
	}
	return result, fmt.Errorf("compaction model returned no non-thought summary text")
}

func eventsToContents(events []*session.Event) []*genai.Content {
	contents := make([]*genai.Content, 0, len(events))
	for _, ev := range events {
		if ev == nil || ev.Partial {
			continue
		}
		if seed := ev.Actions.Compaction; seed != nil {
			content := seed.CompactedContent
			if content == nil || !hasProse(proseParts(content)) {
				content = ev.Content
			}
			if content != nil && len(content.Parts) > 0 {
				contents = append(contents, content)
			}
			continue
		}
		if ev.Content != nil && len(ev.Content.Parts) > 0 {
			contents = append(contents, ev.Content)
		}
	}
	return contents
}

// textifyUnsignedToolExchanges keeps tool data from stripped snapshots in the
// prompt without replaying unsigned calls as Gemini protocol parts.
func textifyUnsignedToolExchanges(contents []*genai.Content) {
	type toolKey struct {
		id, name string
	}
	pending := make(map[toolKey][]bool)
	for i, content := range contents {
		for j, part := range content.Parts {
			if part == nil {
				continue
			}
			var kind, name string
			var payload map[string]any
			switch {
			case part.FunctionCall != nil:
				call := part.FunctionCall
				key := toolKey{id: call.ID}
				if key.id == "" {
					key.name = call.Name
				}
				unsigned := len(part.ThoughtSignature) == 0
				pending[key] = append(pending[key], unsigned)
				if !unsigned {
					continue
				}
				kind, name, payload = "tool_call", call.Name, call.Args
			case part.FunctionResponse != nil:
				response := part.FunctionResponse
				key := toolKey{id: response.ID}
				if key.id == "" {
					key.name = response.Name
				}
				calls := pending[key]
				if len(calls) == 0 {
					continue
				}
				pending[key] = calls[1:]
				if !calls[0] {
					continue
				}
				kind, name, payload = "tool_result", response.Name, response.Response
			default:
				continue
			}
			if contents[i] == content {
				copy := *content
				copy.Parts = slices.Clone(content.Parts)
				contents[i] = &copy
			}
			data, err := json.Marshal(payload)
			if err != nil {
				data = []byte(fmt.Sprint(payload))
			}
			contents[i].Parts[j] = genai.NewPartFromText(fmt.Sprintf("[%s %s] %s", kind, name, data))
		}
	}
}

type cacheIdentityContext interface {
	Session() session.Session
	Agent() agent.Agent
}

type cacheIdentityWrapper struct {
	context.Context
	identity cacheIdentityContext
}

func (w cacheIdentityWrapper) Session() session.Session { return w.identity.Session() }
func (w cacheIdentityWrapper) Agent() agent.Agent       { return w.identity.Agent() }

func preserveCacheIdentity(derived, parent context.Context) context.Context {
	if id, ok := parent.(cacheIdentityContext); ok {
		return cacheIdentityWrapper{Context: derived, identity: id}
	}
	return derived
}
