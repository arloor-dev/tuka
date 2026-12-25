// Package openaichat implements the OpenAI-compatible Chat Completions wire
// protocol behind the provider-neutral model.LLMBackend contract.
package openaichat

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"mime"
	"net/http"
	"sort"
	"strings"
	"sync"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/protocol/sse"
	"github.com/arloor/tuka/daemon/internal/model/provider/internal/providerhttp"
)

const (
	defaultMaxBody        = int64(16 << 20)
	defaultMaxEventBytes  = 2 << 20
	defaultRequestTimeout = 3 * time.Minute
	errorBodyBytes        = int64(512)
)

var errResponseTooLarge = errors.New("provider response exceeds configured limit")

type Config struct {
	ID              string
	BaseURL         string
	APIKey          func(context.Context) (string, error)
	HTTPClient      *http.Client
	Models          []tukamodel.ModelDescriptor
	MaxBody         int64
	MaxEventBytes   int
	RequestTimeout  time.Duration
	ExtraHeader     http.Header
	RemoteDiscovery bool
}

type Backend struct {
	cfg Config

	discoveryMu sync.RWMutex
	discovered  map[string]tukamodel.Capabilities
}

var _ tukamodel.LLMBackend = (*Backend)(nil)

func New(cfg Config) (*Backend, error) {
	if strings.TrimSpace(cfg.ID) == "" || strings.TrimSpace(cfg.BaseURL) == "" || cfg.APIKey == nil {
		return nil, contracts.E(contracts.ErrInvalidArgument, "provider id, base URL, and API key resolver are required", nil)
	}
	if cfg.HTTPClient == nil {
		cfg.HTTPClient = http.DefaultClient
	}
	client := *cfg.HTTPClient
	// Provider credentials must never follow redirects, even when a caller
	// supplies a client with Go's permissive default redirect policy.
	client.CheckRedirect = func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }
	cfg.HTTPClient = &client
	if cfg.MaxBody <= 0 {
		cfg.MaxBody = defaultMaxBody
	}
	if cfg.MaxEventBytes <= 0 {
		cfg.MaxEventBytes = defaultMaxEventBytes
	}
	if int64(cfg.MaxEventBytes) > cfg.MaxBody {
		cfg.MaxEventBytes = int(cfg.MaxBody)
	}
	if cfg.RequestTimeout <= 0 {
		cfg.RequestTimeout = defaultRequestTimeout
	}
	cfg.ID = strings.TrimSpace(cfg.ID)
	cfg.BaseURL = strings.TrimRight(strings.TrimSpace(cfg.BaseURL), "/")
	return &Backend{cfg: cfg}, nil
}

func (b *Backend) ID() string                  { return b.cfg.ID }
func (b *Backend) Kind() tukamodel.BackendKind { return tukamodel.BackendLLM }

func (b *Backend) requestContext(ctx context.Context) (context.Context, context.CancelFunc) {
	return context.WithTimeout(ctx, b.cfg.RequestTimeout)
}

func (b *Backend) DiscoverModels(ctx context.Context) ([]tukamodel.ModelDescriptor, error) {
	if !b.cfg.RemoteDiscovery {
		return cloneModels(b.cfg.Models, "configured"), nil
	}
	fallback := func(err error) ([]tukamodel.ModelDescriptor, error) {
		return cloneModels(b.cfg.Models, "configured_fallback"), err
	}
	requestCtx, cancel := b.requestContext(ctx)
	defer cancel()
	key, err := b.cfg.APIKey(requestCtx)
	if requestCtx.Err() != nil {
		return fallback(contracts.ContextError("model discovery credential resolution", requestCtx.Err()))
	}
	if err != nil || strings.TrimSpace(key) == "" {
		return fallback(contracts.E(contracts.ErrAuthRequired, "model discovery credential is unavailable", err))
	}
	request, err := http.NewRequestWithContext(requestCtx, http.MethodGet, b.cfg.BaseURL+"/models", nil)
	if err != nil {
		return fallback(contracts.E(contracts.ErrInvalidArgument, "create model discovery request", err))
	}
	request.Header.Set("Authorization", "Bearer "+key)
	request.Header.Set("User-Agent", tukamodel.DefaultUserAgent)
	copyHeaders(request.Header, b.cfg.ExtraHeader)
	response, err := b.cfg.HTTPClient.Do(request)
	if err != nil {
		if requestCtx.Err() != nil {
			return fallback(contracts.ContextError("model discovery", requestCtx.Err()))
		}
		return fallback(contracts.E(contracts.ErrUnavailable, "model discovery request failed", err))
	}
	defer func() { _ = response.Body.Close() }()
	if response.StatusCode < 200 || response.StatusCode >= 300 {
		_, _ = io.Copy(io.Discard, io.LimitReader(response.Body, errorBodyBytes+1))
		code, retryable := classifyProviderStatus(response.StatusCode)
		return fallback(&contracts.Error{
			Code: code, Message: fmt.Sprintf("model discovery returned status %d", response.StatusCode), Retryable: retryable,
		})
	}
	raw, err := io.ReadAll(io.LimitReader(response.Body, b.cfg.MaxBody+1))
	if err != nil {
		return fallback(contracts.E(contracts.ErrProviderProtocol, "read model discovery response", err))
	}
	if int64(len(raw)) > b.cfg.MaxBody {
		return fallback(contracts.E(contracts.ErrOutputLimit, "model discovery response exceeded configured limit", nil))
	}
	var payload struct {
		Data []struct {
			ID string `json:"id"`
		} `json:"data"`
	}
	if err := json.Unmarshal(raw, &payload); err != nil || len(payload.Data) == 0 {
		return fallback(contracts.E(contracts.ErrProviderProtocol, "model discovery returned an invalid or empty catalog", err))
	}

	catalog := make(map[string]tukamodel.ModelDescriptor, len(b.cfg.Models))
	for _, descriptor := range b.cfg.Models {
		catalog[descriptor.ID] = descriptor
	}
	seen := make(map[string]struct{}, len(payload.Data))
	models := make([]tukamodel.ModelDescriptor, 0, len(payload.Data))
	discovered := make(map[string]tukamodel.Capabilities, len(payload.Data))
	for _, remote := range payload.Data {
		id := strings.TrimSpace(remote.ID)
		if id == "" || len(id) > 256 {
			continue
		}
		if _, duplicate := seen[id]; duplicate {
			continue
		}
		seen[id] = struct{}{}
		descriptor, known := catalog[id]
		if known {
			descriptor.Capabilities.ModelDiscovery = "remote_catalog_intersection"
		} else {
			descriptor = tukamodel.ModelDescriptor{
				ID: id,
				Capabilities: tukamodel.Capabilities{
					StrictToolSchema: tukamodel.Unknown,
					Thinking:         tukamodel.Unknown,
					ModelDiscovery:   "remote_unknown_lowest_capability",
				},
			}
		}
		models = append(models, descriptor)
		discovered[id] = descriptor.Capabilities
	}
	if len(models) == 0 {
		return fallback(contracts.E(contracts.ErrProviderProtocol, "model discovery returned no usable model IDs", nil))
	}
	b.discoveryMu.Lock()
	b.discovered = discovered
	b.discoveryMu.Unlock()
	return models, nil
}

func (b *Backend) Capabilities(_ context.Context, model string) (tukamodel.Capabilities, error) {
	for _, candidate := range b.cfg.Models {
		if candidate.ID == model {
			return candidate.Capabilities, nil
		}
	}
	b.discoveryMu.RLock()
	capabilities, ok := b.discovered[model]
	b.discoveryMu.RUnlock()
	if ok {
		return capabilities, nil
	}
	return tukamodel.Capabilities{}, contracts.E(contracts.ErrInvalidArgument, "unknown model", nil)
}

func cloneModels(models []tukamodel.ModelDescriptor, source string) []tukamodel.ModelDescriptor {
	cloned := append([]tukamodel.ModelDescriptor(nil), models...)
	for index := range cloned {
		cloned[index].Capabilities.ThinkingLevels = append(
			[]tukamodel.ThinkingLevel(nil), cloned[index].Capabilities.ThinkingLevels...,
		)
		if source != "" {
			cloned[index].Capabilities.ModelDiscovery = source
		}
	}
	return cloned
}

type chatRequest struct {
	Model             string            `json:"model"`
	Messages          []chatMessage     `json:"messages"`
	Tools             []chatTool        `json:"tools,omitempty"`
	ToolChoice        string            `json:"tool_choice,omitempty"`
	Stream            bool              `json:"stream"`
	StreamOptions     map[string]bool   `json:"stream_options,omitempty"`
	ResponseFormat    map[string]string `json:"response_format,omitempty"`
	MaxTokens         int64             `json:"max_tokens,omitempty"`
	Temperature       *float32          `json:"temperature,omitempty"`
	Thinking          map[string]any    `json:"thinking,omitempty"`
	ReasoningEffort   string            `json:"reasoning_effort,omitempty"`
	ParallelToolCalls bool              `json:"parallel_tool_calls,omitempty"`
}

type chatTool struct {
	Type     string                   `json:"type"`
	Function tukamodel.ToolDefinition `json:"function"`
}

type chatMessage struct {
	Role             string         `json:"role"`
	Content          string         `json:"content,omitempty"`
	ReasoningContent string         `json:"reasoning_content,omitempty"`
	ToolCalls        []chatToolCall `json:"tool_calls,omitempty"`
	ToolCallID       string         `json:"tool_call_id,omitempty"`
	Name             string         `json:"name,omitempty"`
}

type chatToolCall struct {
	ID       string `json:"id"`
	Type     string `json:"type"`
	Function struct {
		Name      string `json:"name"`
		Arguments string `json:"arguments"`
	} `json:"function"`
}

func (b *Backend) Stream(ctx context.Context, req tukamodel.Request) (tukamodel.EventStream, error) {
	if ctx == nil {
		return nil, contracts.E(contracts.ErrInvalidArgument, "nil request context", nil)
	}
	timeout := b.cfg.RequestTimeout
	if req.RequestTimeout > 0 {
		timeout = req.RequestTimeout
	}
	requestCtx, touch, stop := providerhttp.NewIdleContext(ctx, timeout)
	if err := requestCtx.Err(); err != nil {
		stop()
		return nil, contracts.ContextError("provider request", err)
	}
	key, err := b.cfg.APIKey(requestCtx)
	if err != nil {
		if requestCtx.Err() != nil {
			stop()
			return nil, contracts.ContextError("provider credential resolution", requestCtx.Err())
		}
		stop()
		return nil, contracts.E(contracts.ErrAuthRequired, "resolve provider credential", err)
	}
	if strings.TrimSpace(key) == "" {
		stop()
		return nil, contracts.E(contracts.ErrAuthRequired, "provider credential is empty", nil)
	}
	if strings.TrimSpace(req.Model) == "" {
		if len(b.cfg.Models) == 1 {
			req.Model = b.cfg.Models[0].ID
		} else {
			stop()
			return nil, contracts.E(contracts.ErrInvalidArgument, "model is required", nil)
		}
	}

	wire := chatRequest{
		Model:         req.Model,
		Stream:        true,
		StreamOptions: map[string]bool{"include_usage": true},
		MaxTokens:     req.MaxOutputTokens,
		Temperature:   req.Temperature,
	}
	if req.ResponseMIMEType == "application/json" {
		wire.ResponseFormat = map[string]string{"type": "json_object"}
	}
	for _, message := range req.Messages {
		converted := chatMessage{
			Role:             message.Role,
			Content:          message.Content,
			ReasoningContent: message.Thinking,
			ToolCallID:       message.ToolCallID,
			Name:             message.Name,
		}
		for _, call := range message.ToolCalls {
			wireCall := chatToolCall{ID: call.ID, Type: "function"}
			wireCall.Function.Name = call.Name
			wireCall.Function.Arguments = string(call.Arguments)
			converted.ToolCalls = append(converted.ToolCalls, wireCall)
		}
		wire.Messages = append(wire.Messages, converted)
	}
	for _, tool := range req.Tools {
		wire.Tools = append(wire.Tools, chatTool{Type: "function", Function: tool})
	}
	if len(wire.Tools) > 0 {
		wire.ParallelToolCalls = true
		if req.ToolChoice == tukamodel.ToolChoiceNone {
			wire.ToolChoice = "none"
		}
	}
	if req.Thinking.Level != "" {
		level, mapErr := tukamodel.MapThinking(b.cfg.ID, req.Thinking.Level, req.AllowDowngrade)
		if mapErr != nil {
			stop()
			return nil, mapErr
		}
		switch b.cfg.ID {
		case "deepseek":
			if level == "disabled" {
				wire.Thinking = map[string]any{"type": "disabled"}
			} else {
				wire.Thinking = map[string]any{"type": "enabled"}
				wire.ReasoningEffort = level
				// DeepSeek thinking mode ignores sampling parameters and rejects
				// some combinations; omit temperature whenever thinking is on.
				wire.Temperature = nil
			}
		default:
			wire.Thinking = map[string]any{"type": level}
		}
	}

	payload, err := json.Marshal(wire)
	if err != nil {
		stop()
		return nil, contracts.E(contracts.ErrInvalidArgument, "encode provider request", err)
	}
	httpRequest, err := http.NewRequestWithContext(
		requestCtx,
		http.MethodPost,
		b.cfg.BaseURL+"/chat/completions",
		bytes.NewReader(payload),
	)
	if err != nil {
		stop()
		return nil, contracts.E(contracts.ErrInvalidArgument, "create provider request", err)
	}
	httpRequest.Header.Set("Authorization", "Bearer "+key)
	httpRequest.Header.Set("Content-Type", "application/json")
	httpRequest.Header.Set("Accept", "text/event-stream")
	httpRequest.Header.Set("User-Agent", tukamodel.DefaultUserAgent)
	if req.RequestID != "" {
		httpRequest.Header.Set("X-Request-ID", req.RequestID)
	}
	copyHeaders(httpRequest.Header, b.cfg.ExtraHeader)

	response, err := b.cfg.HTTPClient.Do(httpRequest)
	if err != nil {
		contextErr := requestCtx.Err()
		stop()
		if contextErr != nil {
			return nil, contracts.ContextError("provider request", contextErr)
		}
		return nil, &contracts.Error{
			Code: contracts.ErrUnavailable, Message: "provider request failed", Cause: err, Retryable: true,
		}
	}
	if response.StatusCode < 200 || response.StatusCode >= 300 {
		defer func() { _ = response.Body.Close() }()
		raw, _ := io.ReadAll(io.LimitReader(response.Body, errorBodyBytes+1))
		stop()
		code, retryable := classifyProviderStatus(response.StatusCode)
		return nil, &contracts.Error{
			Code:       code,
			Message:    fmt.Sprintf("provider status %d: %s", response.StatusCode, sanitize(raw, key)),
			Retryable:  retryable,
			RetryAfter: providerhttp.ParseRetryAfter(response.Header.Get("Retry-After"), time.Now()),
		}
	}
	if contentType := response.Header.Get("Content-Type"); contentType != "" {
		mediaType, _, parseErr := mime.ParseMediaType(contentType)
		if parseErr != nil || mediaType != "text/event-stream" {
			_ = response.Body.Close()
			stop()
			return nil, contracts.E(contracts.ErrProviderProtocol, "provider did not return an event stream", parseErr)
		}
	}
	touch()
	response.Body = &boundedReadCloser{source: providerhttp.WrapActivityReadCloser(response.Body, touch), remaining: b.cfg.MaxBody}
	return b.decode(requestCtx, stop, response), nil
}

func classifyProviderStatus(status int) (contracts.ErrorCode, bool) {
	switch {
	case status == http.StatusUnauthorized:
		return contracts.ErrAuthRequired, false
	case status == http.StatusForbidden:
		return contracts.ErrPermissionDenied, false
	case status == http.StatusRequestTimeout:
		return contracts.ErrTimeout, true
	case status == http.StatusTooManyRequests:
		return contracts.ErrRateLimited, true
	case status >= 500:
		return contracts.ErrUnavailable, true
	default:
		return contracts.ErrProviderProtocol, false
	}
}

func copyHeaders(destination, source http.Header) {
	for name, values := range source {
		for _, value := range values {
			destination.Add(name, value)
		}
	}
}

func sanitize(raw []byte, secret string) string {
	if int64(len(raw)) > errorBodyBytes {
		raw = raw[:errorBodyBytes]
	}
	text := strings.ToValidUTF8(strings.TrimSpace(string(raw)), "�")
	if secret != "" {
		text = strings.ReplaceAll(text, secret, "[redacted]")
	}
	return text
}

type boundedReadCloser struct {
	source    io.ReadCloser
	remaining int64
}

func (r *boundedReadCloser) Read(p []byte) (int, error) {
	if r.remaining <= 0 {
		var probe [1]byte
		n, err := r.source.Read(probe[:])
		if n > 0 {
			return 0, errResponseTooLarge
		}
		return 0, err
	}
	if int64(len(p)) > r.remaining {
		p = p[:r.remaining]
	}
	n, err := r.source.Read(p)
	r.remaining -= int64(n)
	return n, err
}

func (r *boundedReadCloser) Close() error { return r.source.Close() }

type chunk struct {
	ID      string `json:"id"`
	Choices []struct {
		Delta struct {
			Content          string `json:"content"`
			ReasoningContent string `json:"reasoning_content"`
			ToolCalls        []struct {
				Index    int    `json:"index"`
				ID       string `json:"id"`
				Type     string `json:"type"`
				Function struct {
					Name      string `json:"name"`
					Arguments string `json:"arguments"`
				} `json:"function"`
			} `json:"tool_calls"`
		} `json:"delta"`
		FinishReason string `json:"finish_reason"`
	} `json:"choices"`
	Usage *struct {
		PromptTokens            int64 `json:"prompt_tokens"`
		CompletionTokens        int64 `json:"completion_tokens"`
		TotalTokens             int64 `json:"total_tokens"`
		PromptCacheHitTokens    int64 `json:"prompt_cache_hit_tokens"`
		PromptCacheMissTokens   int64 `json:"prompt_cache_miss_tokens"`
		CompletionTokensDetails struct {
			ReasoningTokens int64 `json:"reasoning_tokens"`
		} `json:"completion_tokens_details"`
	} `json:"usage"`
}

type toolAccumulator struct {
	id   string
	name string
	args strings.Builder
}

func (b *Backend) decode(ctx context.Context, cancel context.CancelFunc, response *http.Response) tukamodel.EventStream {
	return func(yield func(tukamodel.StreamEvent, error) bool) {
		defer cancel()
		started := false
		textStarted := false
		thinkingStarted := false
		finishReason := ""
		finishSeen := false
		tools := make(map[int]*toolAccumulator)

		fail := func(code contracts.ErrorCode, message string, cause error) {
			yield(tukamodel.StreamEvent{}, contracts.E(code, message, cause))
		}
		finalize := func(reason string) bool {
			if thinkingStarted && !yield(tukamodel.StreamEvent{Type: tukamodel.EventThinkingEnd}, nil) {
				return false
			}
			if textStarted && !yield(tukamodel.StreamEvent{Type: tukamodel.EventTextEnd}, nil) {
				return false
			}
			indices := make([]int, 0, len(tools))
			for index := range tools {
				indices = append(indices, index)
			}
			sort.Ints(indices)
			for _, index := range indices {
				accumulator := tools[index]
				arguments := json.RawMessage(accumulator.args.String())
				if accumulator.id == "" || accumulator.name == "" || !json.Valid(arguments) {
					fail(contracts.ErrProviderProtocol, "invalid streamed tool call", nil)
					return false
				}
				call := &tukamodel.ToolCall{ID: accumulator.id, Name: accumulator.name, Arguments: arguments}
				if !yield(tukamodel.StreamEvent{
					Type: tukamodel.EventToolCallEnd, Index: index, ItemID: accumulator.id, ToolCall: call,
				}, nil) {
					return false
				}
			}
			return yield(tukamodel.StreamEvent{
				Type:   tukamodel.EventResponseDone,
				Finish: &tukamodel.Finish{Reason: reason},
			}, nil)
		}

		for event, decodeErr := range sse.Decode(ctx, response.Body, b.cfg.MaxEventBytes) {
			if decodeErr != nil {
				if ctx.Err() != nil {
					contextErr := contracts.ContextError("provider stream", ctx.Err())
					yield(tukamodel.StreamEvent{}, contextErr)
				} else if errors.Is(decodeErr, context.DeadlineExceeded) {
					yield(tukamodel.StreamEvent{}, &contracts.Error{
						Code: contracts.ErrTimeout, Message: "provider event stream timed out", Cause: decodeErr, Retryable: true,
					})
				} else if errors.Is(decodeErr, context.Canceled) {
					yield(tukamodel.StreamEvent{}, contracts.ContextError("provider stream", context.Canceled))
				} else if errors.Is(decodeErr, sse.ErrEventTooLarge) || errors.Is(decodeErr, errResponseTooLarge) {
					fail(contracts.ErrOutputLimit, "provider response exceeded configured limit", decodeErr)
				} else if errors.Is(decodeErr, sse.ErrInvalidUTF8) {
					fail(contracts.ErrProviderProtocol, "decode provider event stream", decodeErr)
				} else {
					yield(tukamodel.StreamEvent{}, &contracts.Error{
						Code: contracts.ErrUnavailable, Message: "provider event stream interrupted", Cause: decodeErr, Retryable: true,
					})
				}
				return
			}
			data := strings.TrimSpace(string(event.Data))
			if data == "[DONE]" {
				if !started {
					fail(contracts.ErrProviderProtocol, "provider ended an empty stream", nil)
					return
				}
				if !finishSeen {
					fail(contracts.ErrProviderProtocol, "provider ended before finish reason", nil)
					return
				}
				finalize(finishReason)
				return
			}
			if data == "" {
				continue
			}

			var payload chunk
			if err := json.Unmarshal(event.Data, &payload); err != nil {
				fail(contracts.ErrProviderProtocol, "decode provider chunk", err)
				return
			}
			if !started {
				started = true
				if !yield(tukamodel.StreamEvent{Type: tukamodel.EventResponseStart, ResponseID: payload.ID}, nil) {
					return
				}
			}
			if payload.Usage != nil {
				usage := contracts.TokenUsage{
					InputTokens:         payload.Usage.PromptTokens,
					InputUncachedTokens: payload.Usage.PromptCacheMissTokens,
					OutputTokens:        payload.Usage.CompletionTokens,
					TotalTokens:         payload.Usage.TotalTokens,
					ReasoningTokens:     payload.Usage.CompletionTokensDetails.ReasoningTokens,
					CacheReadTokens:     payload.Usage.PromptCacheHitTokens,
				}.Normalized()
				if !yield(tukamodel.StreamEvent{Type: tukamodel.EventUsage, Usage: &usage}, nil) {
					return
				}
			}
			if finishSeen && len(payload.Choices) > 0 {
				fail(contracts.ErrProviderProtocol, "provider emitted choices after finish", nil)
				return
			}
			for _, choice := range payload.Choices {
				if choice.Delta.ReasoningContent != "" {
					if !thinkingStarted {
						thinkingStarted = true
						if !yield(tukamodel.StreamEvent{Type: tukamodel.EventThinkingStart, RawType: "reasoning_content"}, nil) {
							return
						}
					}
					if !yield(tukamodel.StreamEvent{
						Type: tukamodel.EventThinkingDelta, Delta: choice.Delta.ReasoningContent, RawType: "reasoning_content.delta",
					}, nil) {
						return
					}
				}
				if choice.Delta.Content != "" {
					if !textStarted {
						textStarted = true
						if !yield(tukamodel.StreamEvent{Type: tukamodel.EventTextStart}, nil) {
							return
						}
					}
					if !yield(tukamodel.StreamEvent{Type: tukamodel.EventTextDelta, Delta: choice.Delta.Content}, nil) {
						return
					}
				}
				for _, toolCall := range choice.Delta.ToolCalls {
					accumulator := tools[toolCall.Index]
					if accumulator == nil {
						accumulator = &toolAccumulator{id: toolCall.ID, name: toolCall.Function.Name}
						tools[toolCall.Index] = accumulator
						if !yield(tukamodel.StreamEvent{
							Type: tukamodel.EventToolCallStart, Index: toolCall.Index, ItemID: toolCall.ID,
						}, nil) {
							return
						}
					}
					if toolCall.ID != "" {
						accumulator.id = toolCall.ID
					}
					if toolCall.Function.Name != "" {
						accumulator.name = toolCall.Function.Name
					}
					accumulator.args.WriteString(toolCall.Function.Arguments)
					if toolCall.Function.Arguments != "" && !yield(tukamodel.StreamEvent{
						Type: tukamodel.EventToolCallDelta, Index: toolCall.Index,
						ItemID: accumulator.id, Delta: toolCall.Function.Arguments,
					}, nil) {
						return
					}
				}
				if choice.FinishReason != "" {
					normalized, ok := normalizeFinish(choice.FinishReason)
					if !ok {
						fail(contracts.ErrProviderProtocol, "unknown provider finish reason", nil)
						return
					}
					if finishSeen && finishReason != normalized {
						fail(contracts.ErrProviderProtocol, "conflicting provider finish reasons", nil)
						return
					}
					finishSeen = true
					finishReason = normalized
				}
			}
		}

		if ctx.Err() != nil {
			contextErr := contracts.ContextError("provider stream", ctx.Err())
			yield(tukamodel.StreamEvent{}, contextErr)
			return
		}
		// A clean EOF is not a successful completion. The provider protocol is
		// complete only after the explicit [DONE] sentinel. Mark it retryable so
		// transient proxy/upstream stream truncations can recover cleanly.
		yield(tukamodel.StreamEvent{}, &contracts.Error{
			Code:      contracts.ErrProviderProtocol,
			Message:   "provider stream ended before [DONE]",
			Retryable: true,
		})
	}
}

func normalizeFinish(reason string) (string, bool) {
	switch reason {
	case "stop":
		return "stop", true
	case "length":
		return "length", true
	case "tool_calls", "function_call":
		return "tool_call", true
	case "content_filter":
		return "content_filter", true
	default:
		return "", false
	}
}
