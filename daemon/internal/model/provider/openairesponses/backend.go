// Package openairesponses implements OpenAI's Responses HTTP/SSE protocol
// behind Tuka's provider-neutral LLM backend contract.
package openairesponses

import (
	"bytes"
	"cmp"
	"context"
	_ "embed"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"maps"
	"math"
	"mime"
	"net/http"
	"net/url"
	"slices"
	"sort"
	"strings"
	"sync"
	"time"
	"unicode/utf8"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/localmedia"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/protocol/sse"
	"github.com/arloor/tuka/daemon/internal/model/provider/internal/providerhttp"
	openai "github.com/openai/openai-go/v3"
	"github.com/openai/openai-go/v3/packages/param"
	"github.com/openai/openai-go/v3/responses"
	"github.com/openai/openai-go/v3/shared"
)

const (
	DefaultBaseURL          = "https://api.openai.com/v1"
	DefaultModel            = "gpt-5.6-terra"
	OpenCodeGoEndpoint      = "https://opencode.ai/inference/go"
	OpenCodeGoBaseURL       = OpenCodeGoEndpoint + "/openai/v1"
	OpenCodeUserAgent       = tukamodel.DefaultUserAgent
	OpenCodeGoModel         = "deepseek-v4.1-flash"
	DeepSeekFlashModel      = "deepseek-flash"
	DefaultMaxContextTokens = 270_000

	defaultMaxBody        = int64(16 << 20)
	defaultMaxEventBytes  = 2 << 20
	defaultRequestTimeout = 5 * time.Minute
	errorBodyBytes        = int64(512)
	maxInputFileBytes     = int64(10 << 20)
	maxTrackedCacheKeys   = 256
)

var errResponseTooLarge = errors.New("provider response exceeds configured limit")

type Config struct {
	BaseURL                      string
	CatalogURL                   string // Optional third-party custom model catalog URL; empty derives from BaseURL.
	CatalogSendKey               bool
	APIKey                       func(context.Context) (string, error)
	OnAuthRejected               func(ctx context.Context, rejectedKey string) (string, error)
	HTTPClient                   *http.Client
	Model                        string
	MaxContextTokens             int64
	MaxOutputTokens              int64
	MaxBody                      int64
	MaxEventBytes                int
	RequestTimeout               time.Duration
	ExtraHeader                  http.Header
	Logger                       *slog.Logger
	Profile                      *ProviderProfile
	MediaReader                  func(ctx context.Context, uri string) ([]byte, string, error)
	EnablePromptCacheDiagnostics bool
}

// ProviderProfile describes the small compatibility surface that differs
// between native OpenAI Responses and Responses-compatible providers.
// A nil profile keeps the native OpenAI behavior.
type ProviderProfile struct {
	ThirdParty                     bool
	ID                             string
	DisplayName                    string
	FixedModel                     string
	ThinkingProvider               string
	ThinkingLevels                 []tukamodel.ThinkingLevel
	ThinkingReplay                 string
	StrictToolSchema               tukamodel.SupportLevel
	CacheWriteUsage                bool
	SupportsPromptCacheKey         bool
	PromptCacheSessionHeader       bool
	SupportsPromptCacheDiagnostics bool
	SupportsJSONObjectFormat       bool
	SupportsEncryptedItems         bool
	SupportsReasoningSummary       bool
	ReasoningSummary               shared.ReasoningSummary
	ReplayReasoningText            bool
	ExposeReasoningText            bool
	SupportsStore                  bool
	ForceStoreFalse                bool
	OmitMaxOutputTokens            bool
	OmitTemperature                bool
	SystemAsDeveloper              bool
	OmitReasoningWhenOff           bool
	OmitReasoningStatusReplay      bool
	SupportsXSearch                bool
	SupportsCodeInterpreter        bool
	SupportsCodexApplyPatch        bool
	OrderedReplay                  bool
}

func (p ProviderProfile) isGateway() bool {
	return p.ThirdParty || p.ID == "opencode-go"
}

func ThirdPartyResponsesProfile(connectionID string) ProviderProfile {
	return ProviderProfile{
		ID: connectionID, ThirdParty: true, DisplayName: "三方 Responses API",
		ThinkingProvider: "openai", ThinkingReplay: "mixed_items", StrictToolSchema: tukamodel.Conditional,
		SupportsPromptCacheKey: true,
		SupportsEncryptedItems: true, ReplayReasoningText: true, ExposeReasoningText: true,
		SupportsReasoningSummary: true, OrderedReplay: true, OmitReasoningStatusReplay: true,
		OmitTemperature: true, SupportsStore: true, ForceStoreFalse: true, SystemAsDeveloper: true,
	}
}

func openAIProfile() ProviderProfile {
	return ProviderProfile{
		ID: "openai", DisplayName: "OpenAI", ThinkingProvider: "openai",
		ThinkingLevels: []tukamodel.ThinkingLevel{
			tukamodel.ThinkingOff, tukamodel.ThinkingMinimal, tukamodel.ThinkingLow, tukamodel.ThinkingMedium,
			tukamodel.ThinkingHigh, tukamodel.ThinkingXHigh, tukamodel.ThinkingMax,
		},
		ThinkingReplay: "encrypted_items", StrictToolSchema: tukamodel.Supported,
		CacheWriteUsage:        true,
		SupportsPromptCacheKey: true, SupportsPromptCacheDiagnostics: true,
		SupportsJSONObjectFormat: true,
		SupportsEncryptedItems:   true, SupportsReasoningSummary: true, SupportsStore: true, OrderedReplay: true,
	}
}

// OpenAIOAuthProfile configures OpenAI Responses API requests authenticated via
// "Sign in with ChatGPT" (chatgpt.tokens.use.direct), which enforces store=false,
// developer roles in input (instead of
// system messages or top-level instructions, which GPT-6.2 appends after input
// and never caches), sticky session_id routing header mirroring prompt_cache_key,
// and omits max_output_tokens and temperature.
func OpenAIOAuthProfile() ProviderProfile {
	p := openAIProfile()
	p.SupportsJSONObjectFormat = false
	p.ForceStoreFalse = true
	p.OmitMaxOutputTokens = true
	p.OmitTemperature = true
	p.SystemAsDeveloper = true
	p.PromptCacheSessionHeader = true
	p.SupportsCodexApplyPatch = true
	return p
}

// OpenCodeGoProfile uses the gateway's stateless Responses translation. Search
// is a client function, never a hosted tool on this connection.
func OpenCodeGoProfile() ProviderProfile {
	return ProviderProfile{
		ID: "opencode-go", DisplayName: "OpenCode Go", ThinkingProvider: "openai",
		ThinkingReplay: "mixed_items", StrictToolSchema: tukamodel.Conditional,
		// Go translates both plaintext reasoning and opaque signatures, including
		// signatures with an empty summary. Neither representation replaces the other.
		SupportsEncryptedItems: true, ReplayReasoningText: true, ExposeReasoningText: true,
		SupportsReasoningSummary: true, OrderedReplay: true, OmitReasoningStatusReplay: true,
		OmitTemperature: true, // Auxiliary requests can target models without sampling controls.
		SupportsStore:   true, ForceStoreFalse: true, SupportsJSONObjectFormat: true,
	}
}

// DeepSeekProfile configures the shared transport for DeepSeek's native
// Responses endpoint. DeepSeek is stateless and expects reasoning and hosted
// web-search output items to be replayed verbatim by the client.
func DeepSeekProfile() ProviderProfile {
	return ProviderProfile{
		ID: "deepseek", DisplayName: "DeepSeek", ThinkingProvider: "deepseek_responses",
		FixedModel: DeepSeekFlashModel,
		ThinkingLevels: []tukamodel.ThinkingLevel{
			tukamodel.ThinkingOff, tukamodel.ThinkingLow, tukamodel.ThinkingHigh, tukamodel.ThinkingMax,
		},
		ThinkingReplay: "plain_text_items", StrictToolSchema: tukamodel.Conditional,
		CacheWriteUsage: false, ReplayReasoningText: true, ExposeReasoningText: true,
	}
}

// GrokProfile configures the shared transport for the stateless
// grok-gateway Responses endpoint. The gateway rejects stored responses and
// previous_response_id, so Tuka persists and replays provider output items.
// Grok reasoning continuation is encrypted even though its display-safe
// summary is plaintext; replay keeps encrypted-only items and removes the
// output-only reasoning status field to match grok-build's input projection.
func GrokProfile() ProviderProfile {
	return ProviderProfile{
		ID: "grok", DisplayName: "Grok", ThinkingProvider: "grok_responses",
		ThinkingLevels: []tukamodel.ThinkingLevel{
			tukamodel.ThinkingLow, tukamodel.ThinkingMedium,
			tukamodel.ThinkingHigh, tukamodel.ThinkingXHigh,
		},
		ThinkingReplay: "encrypted_items", StrictToolSchema: tukamodel.Conditional,
		CacheWriteUsage: false, SupportsReasoningSummary: true, ReplayReasoningText: true, ExposeReasoningText: true,
		ReasoningSummary:          shared.ReasoningSummaryConcise,
		SupportsPromptCacheKey:    true,
		SupportsEncryptedItems:    true,
		OmitReasoningWhenOff:      true,
		OmitReasoningStatusReplay: true,
		SupportsXSearch:           true,
		SupportsCodeInterpreter:   true,
	}
}

type Backend struct {
	cfg     Config
	profile ProviderProfile
	models  []tukamodel.ModelDescriptor
	// Learned only from explicit provider rejection; scoped to this endpoint.
	minimumThinking      sync.Map // model ID -> tukamodel.ThinkingLevel
	omitEncryptedInclude sync.Map // model ID -> struct{}
	omitReasoningSummary sync.Map // model ID -> struct{}
	omitPromptCacheKey   sync.Map // model ID -> struct{}

	cacheDiagMu         sync.Mutex
	lastResponseByCache map[string]string
	lastResponseOrder   []string
}

var _ tukamodel.LLMBackend = (*Backend)(nil)

func New(cfg Config) (*Backend, error) {
	profile := openAIProfile()
	if cfg.Profile != nil {
		profile = *cfg.Profile
	}
	if strings.TrimSpace(profile.ID) == "" || strings.TrimSpace(profile.DisplayName) == "" || strings.TrimSpace(profile.ThinkingProvider) == "" {
		return nil, contracts.E(contracts.ErrInvalidArgument, "Responses provider profile is incomplete", nil)
	}
	if profile.ThirdParty {
		if !tukamodel.IsResponsesConnection(profile.ID) || !tukamodel.ValidResponsesModel(cfg.Model) {
			return nil, contracts.E(contracts.ErrInvalidArgument, "三方 Responses API 或模型 ID 无效", nil)
		}
		base, err := tukamodel.ResponsesBaseURL(cfg.BaseURL)
		if err != nil {
			return nil, err
		}
		cfg.BaseURL = base
		catalogURL, err := tukamodel.ResponsesCatalogURL(cfg.CatalogURL)
		if err != nil {
			return nil, err
		}
		cfg.CatalogURL = catalogURL
		cfg.OnAuthRejected = nil
	} else {
		cfg.CatalogURL = ""
	}
	if cfg.APIKey == nil {
		return nil, contracts.E(contracts.ErrInvalidArgument, profile.DisplayName+" API key resolver is required", nil)
	}
	if profile.ID == "opencode-go" {
		cfg.BaseURL = OpenCodeGoBaseURL
		if strings.TrimSpace(cfg.Model) == "" {
			cfg.Model = OpenCodeGoModel
		}
		profile.ThinkingLevels = InferredLevels(profile.ID, strings.TrimSpace(cfg.Model))
	}
	if strings.TrimSpace(cfg.BaseURL) == "" {
		cfg.BaseURL = DefaultBaseURL
	}
	baseURL, err := validateBaseURL(cfg.BaseURL, profile.DisplayName)
	if err != nil {
		return nil, err
	}
	cfg.BaseURL = baseURL
	cfg.Model = strings.TrimSpace(cfg.Model)
	if profile.FixedModel != "" {
		cfg.Model = profile.FixedModel
	} else if cfg.Model == "" {
		cfg.Model = DefaultModel
	}
	if cfg.HTTPClient == nil {
		cfg.HTTPClient = http.DefaultClient
	}
	if cfg.Logger == nil {
		cfg.Logger = slog.Default()
	}
	client := *cfg.HTTPClient
	// Authorization must never be copied to a provider-controlled redirect.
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
	capabilities := tukamodel.Capabilities{
		Protocol:          tukamodel.ProtocolOpenAIResponses,
		Streaming:         true,
		ToolCalls:         true,
		ParallelToolCalls: true,
		StrictToolSchema:  profile.StrictToolSchema,
		Thinking:          tukamodel.Supported,
		ThinkingLevels:    append([]tukamodel.ThinkingLevel(nil), profile.ThinkingLevels...),
		ThinkingReplay:    profile.ThinkingReplay,
		CacheReadUsage:    true,
		CacheWriteUsage:   profile.CacheWriteUsage,
		// Explicit cache breakpoints are not part of the shared Responses
		// contract. Native OpenAI still receives its stable PromptCacheKey;
		// profiles such as DeepSeek omit unsupported cache request fields.
		ExplicitCacheControl: false,
		ModelDiscovery:       "configured",
		Continuation:         "client_items",
		MaxContextTokens:     cfg.MaxContextTokens,
		MaxOutputTokens:      cfg.MaxOutputTokens,
	}
	return &Backend{
		cfg:     cfg,
		profile: profile,
		models:  []tukamodel.ModelDescriptor{{ID: cfg.Model, Capabilities: capabilities}},
	}, nil
}

func validateBaseURL(raw, provider string) (string, error) {
	parsed, err := url.Parse(strings.TrimSpace(raw))
	if err != nil || parsed.Host == "" || parsed.User != nil || parsed.RawQuery != "" || parsed.Fragment != "" {
		return "", contracts.E(contracts.ErrInvalidArgument, provider+" base URL must be an absolute HTTP(S) URL without credentials, query, or fragment", err)
	}
	switch parsed.Scheme {
	case "https", "http":
	default:
		return "", contracts.E(contracts.ErrInvalidArgument, provider+" base URL must use HTTP or HTTPS", nil)
	}
	return strings.TrimRight(parsed.String(), "/"), nil
}

func (b *Backend) ID() string                  { return b.profile.ID }
func (b *Backend) Kind() tukamodel.BackendKind { return tukamodel.BackendLLM }

func (b *Backend) logger() *slog.Logger {
	if b.cfg.Logger != nil {
		return b.cfg.Logger
	}
	return slog.Default()
}

func (b *Backend) DiscoverModels(ctx context.Context) ([]tukamodel.ModelDescriptor, error) {
	if b.profile.FixedModel == "" || b.profile.ID == "deepseek" {
		return b.listModels(ctx)
	}
	models := append([]tukamodel.ModelDescriptor(nil), b.models...)
	for index := range models {
		models[index].Capabilities.ThinkingLevels = append(
			[]tukamodel.ThinkingLevel(nil), models[index].Capabilities.ThinkingLevels...,
		)
	}
	return models, nil
}

func (b *Backend) Capabilities(_ context.Context, model string) (tukamodel.Capabilities, error) {
	for _, descriptor := range b.models {
		if descriptor.ID == model {
			return descriptor.Capabilities, nil
		}
	}
	return tukamodel.Capabilities{}, contracts.E(contracts.ErrInvalidArgument, "unknown "+b.profile.DisplayName+" model", nil)
}

func (b *Backend) Stream(ctx context.Context, req tukamodel.Request) (tukamodel.EventStream, error) {
	provider := b.profile.DisplayName
	if ctx == nil {
		return nil, contracts.E(contracts.ErrInvalidArgument, "nil request context", nil)
	}
	req.Model = strings.TrimSpace(req.Model)
	if req.Model == "" {
		req.Model = b.cfg.Model
	} else if b.profile.FixedModel != "" && req.Model != b.profile.FixedModel {
		return nil, contracts.E(contracts.ErrInvalidArgument, provider+" only supports model "+b.profile.FixedModel, nil)
	}
	timeout := b.cfg.RequestTimeout
	if req.RequestTimeout > 0 {
		timeout = req.RequestTimeout
	}
	requestCtx, touch, stop := providerhttp.NewIdleContext(ctx, timeout)
	if err := requestCtx.Err(); err != nil {
		stop()
		return nil, contracts.ContextError(provider+" request", err)
	}
	key, err := b.cfg.APIKey(requestCtx)
	if err != nil {
		contextErr := requestCtx.Err()
		stop()
		if contextErr != nil {
			return nil, contracts.ContextError(provider+" credential resolution", contextErr)
		}
		return nil, contracts.E(contracts.ErrAuthRequired, "resolve "+provider+" credential", err)
	}
	key = strings.TrimSpace(key)
	if key == "" {
		stop()
		return nil, contracts.E(contracts.ErrAuthRequired, provider+" credential is empty", nil)
	}
	comparisonResponseID := b.comparisonResponseID(req)
	req.PromptCacheComparisonResponseID = comparisonResponseID

	if req.Thinking.Level == tukamodel.ThinkingOff && req.Thinking.AllowEnable {
		if level, ok := b.minimumThinking.Load(req.Model); ok {
			req.Thinking.Level = level.(tukamodel.ThinkingLevel)
		}
	}
	authRetried := false
	downgradeAttempted := false
	var localOmit gatewayOptionalOmit
	var droppedParams []string
	for {
		wire, err := b.toWireRequestContextWithOmit(requestCtx, req, localOmit)
		if err != nil {
			stop()
			return nil, err
		}
		payload, err := marshalStreamingRequest(wire)
		if err != nil {
			stop()
			return nil, contracts.E(contracts.ErrInvalidArgument, "encode "+provider+" request", err)
		}
		httpRequest, err := http.NewRequestWithContext(
			requestCtx, http.MethodPost, b.cfg.BaseURL+"/responses", bytes.NewReader(payload),
		)
		if err != nil {
			stop()
			return nil, contracts.E(contracts.ErrInvalidArgument, "create "+provider+" request", err)
		}
		httpRequest.Header.Set("Authorization", "Bearer "+key)
		httpRequest.Header.Set("Content-Type", "application/json")
		httpRequest.Header.Set("Accept", "text/event-stream")
		httpRequest.Header.Set("User-Agent", tukamodel.DefaultUserAgent)
		if !b.profile.ThirdParty && req.RequestID != "" {
			httpRequest.Header.Set("X-Client-Request-Id", req.RequestID)
		}
		if b.profile.PromptCacheSessionHeader && req.PromptCacheKey != "" {
			httpRequest.Header.Set("session_id", req.PromptCacheKey)
		}
		copyHeaders(httpRequest.Header, b.cfg.ExtraHeader)
		if b.profile.ID == "opencode-go" {
			httpRequest.Header.Set("x-opencode-session", req.PromptCacheKey)
		}

		response, err := b.cfg.HTTPClient.Do(httpRequest)
		if err != nil {
			if b.profile.ThirdParty {
				b.logger().WarnContext(requestCtx, "third-party Responses request failed",
					"provider", b.profile.ID,
					"base_url", b.cfg.BaseURL,
					"model", req.Model,
					"error", err,
				)
			}
			contextErr := requestCtx.Err()
			stop()
			if contextErr != nil {
				return nil, contracts.ContextError(provider+" request", contextErr)
			}
			return nil, &contracts.Error{
				Code: contracts.ErrUnavailable, Message: provider + " request failed", Cause: err, Retryable: true,
			}
		}
		if response.StatusCode < 200 || response.StatusCode >= 300 {
			raw, _ := io.ReadAll(io.LimitReader(response.Body, errorBodyBytes+1))
			_ = response.Body.Close()
			if response.StatusCode == http.StatusUnauthorized && !authRetried && b.cfg.OnAuthRejected != nil {
				authRetried = true
				touch()
				refreshedKey, refreshErr := b.cfg.OnAuthRejected(requestCtx, key)
				if refreshErr == nil && strings.TrimSpace(refreshedKey) != "" {
					key = strings.TrimSpace(refreshedKey)
					touch()
					b.logger().Info("refreshed OAuth token after 401; retrying OpenAI Responses request", "model", req.Model)
					continue
				}
				if refreshErr != nil {
					stop()
					var contractErr *contracts.Error
					if errors.As(refreshErr, &contractErr) {
						return nil, contractErr
					}
					return nil, contracts.E(contracts.ErrAuthRequired, "ChatGPT 登录授权刷新失败，请在设置中重新登录", refreshErr)
				}
			}
			// Relaxed gateway fallback: on any non-overflow 400/422 before
			// streaming, strip all sent optional compatibility fields once and
			// retry. Only persist the downgrade if the retry succeeds.
			if b.profile.isGateway() && !downgradeAttempted &&
				(response.StatusCode == http.StatusBadRequest || response.StatusCode == http.StatusUnprocessableEntity) &&
				!isContextOverflowMessage("", string(raw)) {
				hasSummary := wire.Reasoning.Summary != ""
				hasInclude := len(wire.Include) == 1 && wire.Include[0] == responses.ResponseIncludableReasoningEncryptedContent
				hasCacheKey := wire.PromptCacheKey.Value != ""
				if hasSummary || hasInclude || hasCacheKey {
					downgradeAttempted = true
					droppedParams = nil
					if hasSummary {
						localOmit.reasoningSummary = true
						droppedParams = append(droppedParams, "reasoning.summary")
					}
					if hasInclude {
						localOmit.encryptedInclude = true
						droppedParams = append(droppedParams, "include")
					}
					if hasCacheKey {
						localOmit.promptCacheKey = true
						droppedParams = append(droppedParams, "prompt_cache_key")
					}
					b.logger().WarnContext(requestCtx, "gateway rejected Responses request; retrying with optional parameters downgraded",
						"provider", b.profile.ID,
						"base_url", b.cfg.BaseURL,
						"model", req.Model,
						"status", response.StatusCode,
						"dropped_params", droppedParams,
						"body_snippet", logField(sanitize(raw, key)),
					)
					touch()
					continue
				}
			}
			if !b.profile.ThirdParty && response.StatusCode == http.StatusBadRequest && b.profile.ThinkingProvider == "openai" &&
				req.Thinking.Level == tukamodel.ThinkingOff && req.Thinking.AllowEnable {
				if level := minimumEffortFromRejection(raw); level != "" {
					b.minimumThinking.Store(req.Model, level)
					b.logger().Info("model cannot disable reasoning; using minimum effort", "model", req.Model, "effort", level)
					// Changing the level makes this branch ineligible on the
					// next attempt, so negotiation retries at most once.
					req.Thinking.Level = level
					touch()
					continue
				}
			}
			stop()
			code, retryable := classifyStatus(response.StatusCode)
			message := sanitize(raw, key)
			var details map[string]any
			if b.profile.ThirdParty {
				b.logger().WarnContext(requestCtx, "third-party Responses HTTP error",
					"provider", b.profile.ID,
					"base_url", b.cfg.BaseURL,
					"model", req.Model,
					"status", response.StatusCode,
					"thinking_level", string(req.Thinking.Level),
					"downgrade_attempted", downgradeAttempted,
					"retry_after", response.Header.Get("Retry-After"),
					"body_snippet", logField(message),
				)
			}
			if isContextOverflowMessage(string(code), message) {
				code = contracts.ErrBudgetExceeded
				retryable = false
			} else if !b.profile.ThirdParty {
				if siwcCode, siwcMsg, siwcRetryable, matched := classifySIWCError(raw); matched {
					code = siwcCode
					retryable = siwcRetryable
					message = siwcMsg
					details = map[string]any{contracts.ErrorDetailUserMessage: siwcMsg}
				}
			}
			if b.profile.ThirdParty {
				message = "请求失败，请检查凭据、额度和 Responses API 兼容性"
				switch {
				case code == contracts.ErrBudgetExceeded:
					message = "上下文超出模型限制，请缩短输入或调整上下文预算"
				case response.StatusCode == http.StatusUnauthorized || response.StatusCode == http.StatusForbidden:
					message = "鉴权失败，请检查此连接的密钥和模型权限"
				case response.StatusCode == http.StatusTooManyRequests || response.StatusCode == http.StatusPaymentRequired:
					message = "请求受限，请检查此连接的额度和速率限制"
				case response.StatusCode == http.StatusBadRequest:
					message = "请求参数被拒绝，请检查模型与 Responses API 的兼容性"
					var body struct{ Error struct{ Param string } }
					if wire.Reasoning.Effort != "" && json.Unmarshal(raw, &body) == nil &&
						(body.Error.Param == "reasoning.effort" || body.Error.Param == "reasoning_effort") {
						message = "请求参数被拒绝，请尝试将思考强度改回自动"
					}
				}
			}
			return nil, &contracts.Error{
				Code:       code,
				Message:    fmt.Sprintf("%s status %d: %s", provider, response.StatusCode, message),
				Retryable:  retryable,
				RetryAfter: providerhttp.ParseRetryAfter(response.Header.Get("Retry-After"), time.Now()),
				Details:    details,
			}
		}
		if contentType := response.Header.Get("Content-Type"); contentType != "" {
			mediaType, _, parseErr := mime.ParseMediaType(contentType)
			if parseErr != nil || mediaType != "text/event-stream" {
				raw, _ := io.ReadAll(io.LimitReader(response.Body, errorBodyBytes+1))
				_ = response.Body.Close()
				stop()
				b.logger().ErrorContext(requestCtx, provider+" did not return an event stream",
					"provider", b.profile.ID,
					"base_url", b.cfg.BaseURL,
					"status", response.StatusCode,
					"content_type", contentType,
					"body_snippet", logField(sanitize(raw, key)),
					"model", req.Model,
				)
				if b.profile.ThirdParty {
					return nil, contracts.E(contracts.ErrProviderProtocol, provider+" did not return an event stream", nil)
				}
				return nil, contracts.E(contracts.ErrProviderProtocol, provider+" did not return an event stream", parseErr)
			}
		}
		var compatibilityNotices []contracts.CompatibilityNoticeRecord
		if downgradeAttempted {
			if localOmit.reasoningSummary {
				b.omitReasoningSummary.Store(req.Model, struct{}{})
			}
			if localOmit.encryptedInclude {
				b.omitEncryptedInclude.Store(req.Model, struct{}{})
			}
			if localOmit.promptCacheKey {
				b.omitPromptCacheKey.Store(req.Model, struct{}{})
			}
			compatibilityNotices = gatewayDowngradeNotice(droppedParams)
		}
		touch()
		response.Body = &boundedReadCloser{source: providerhttp.WrapActivityReadCloser(response.Body, touch), remaining: b.cfg.MaxBody}
		allowApplyPatch := b.profile.SupportsCodexApplyPatch && slices.ContainsFunc(req.Tools, func(tool tukamodel.ToolDefinition) bool {
			return tool.Name == codexApplyPatchName
		})
		return b.decodeWithNotices(requestCtx, stop, response, key, req.PromptCacheKey, comparisonResponseID,
			req.Continuation.ProviderResponseID == "", allowApplyPatch, compatibilityNotices, req.HostedTools), nil
	}
}

// Accept only the explicit OpenAI unsupported-none error. Unknown error formats
// fail normally rather than guessing model capabilities or retrying other 400s.
func minimumEffortFromRejection(raw []byte) tukamodel.ThinkingLevel {
	var body struct {
		Error struct{ Code, Param, Message string }
	}
	if json.Unmarshal(raw, &body) != nil || body.Error.Code != "unsupported_value" || body.Error.Param != "reasoning.effort" {
		return ""
	}
	if !strings.HasPrefix(body.Error.Message, "Unsupported value: 'none'") {
		return ""
	}
	_, supported, ok := strings.Cut(body.Error.Message, "Supported values are:")
	if !ok || strings.Contains(supported, "'none'") {
		return ""
	}
	for _, level := range []tukamodel.ThinkingLevel{tukamodel.ThinkingLow, tukamodel.ThinkingMedium, tukamodel.ThinkingHigh, tukamodel.ThinkingXHigh, tukamodel.ThinkingMax} {
		if strings.Contains(supported, "'"+string(level)+"'") {
			return level
		}
	}
	return ""
}

// classifySIWCError maps Sign in with ChatGPT subscription-sharing error codes
// into actionable, non-retryable errors so sharing/quota limits fail fast instead
// of burning retry backoff loops.
func classifySIWCError(raw []byte) (contracts.ErrorCode, string, bool, bool) {
	var body struct {
		Error struct {
			Code string `json:"code"`
		} `json:"error"`
		Code string `json:"code"`
	}
	if json.Unmarshal(raw, &body) != nil {
		return "", "", false, false
	}
	code := strings.ToLower(strings.TrimSpace(body.Error.Code))
	if code == "" {
		code = strings.ToLower(strings.TrimSpace(body.Code))
	}
	return classifySIWCErrorCode(code)
}

func classifySIWCErrorCode(code string) (contracts.ErrorCode, string, bool, bool) {
	switch strings.ToLower(strings.TrimSpace(code)) {
	case "subscription_sharing_usage_limit_exceeded":
		return contracts.ErrRateLimited, "已达到 ChatGPT 订阅共享用量上限，请前往 ChatGPT 设置（chatgpt.com/settings/usage）查看或调整每周限额", false, true
	case "subscription_sharing_user_not_eligible", "subscription_sharing_v2_user_not_eligible":
		return contracts.ErrPermissionDenied, "当前 ChatGPT 账号或工作区暂不支持订阅额度共享", false, true
	case "subscription_sharing_unsupported_capability":
		return contracts.ErrUnsupportedCapability, "当前请求包含 ChatGPT 订阅共享模式不支持的能力", false, true
	case "subscription_sharing_route_not_supported", "subscription_sharing_v2_route_not_supported":
		return contracts.ErrUnsupportedCapability, "当前接口路由不支持 ChatGPT 订阅共享模式", false, true
	case "chatpass_v2_scope_not_authorized", "chatpass_v2_invalid_authorization_context",
		"subscription_sharing_invalid_user", "subscription_sharing_v2_invalid_user":
		return contracts.ErrAuthRequired, "ChatGPT 订阅共享授权上下文无效或未授予权限，请在设置中重新授权", false, true
	case "subscription_sharing_usage_unavailable", "subscription_sharing_user_unavailable", "subscription_sharing_v2_user_unavailable":
		return contracts.ErrUnavailable, "ChatGPT 订阅额度校验服务暂时不可用，请稍后重试", true, true
	default:
		return "", "", false, false
	}
}

type gatewayOptionalOmit struct {
	reasoningSummary bool
	encryptedInclude bool
	promptCacheKey   bool
}

func (b *Backend) toWireRequest(req tukamodel.Request) (responses.ResponseNewParams, error) {
	return b.toWireRequestContextWithOmit(context.Background(), req, gatewayOptionalOmit{})
}

func (b *Backend) toWireRequestContext(ctx context.Context, req tukamodel.Request) (responses.ResponseNewParams, error) {
	return b.toWireRequestContextWithOmit(ctx, req, gatewayOptionalOmit{})
}

func (b *Backend) toWireRequestContextWithOmit(ctx context.Context, req tukamodel.Request, localOmit gatewayOptionalOmit) (responses.ResponseNewParams, error) {
	wire := responses.ResponseNewParams{Model: shared.ResponsesModel(req.Model)}
	if b.profile.SupportsJSONObjectFormat && req.ResponseMIMEType == "application/json" {
		wire.Text.Format.OfJSONObject = &shared.ResponseFormatJSONObjectParam{}
	}
	effectiveStore := req.Store && !b.profile.ForceStoreFalse
	if b.profile.SupportsStore {
		wire.Store = openai.Bool(effectiveStore)
	}
	if _, omit := b.omitPromptCacheKey.Load(req.Model); !omit && !localOmit.promptCacheKey && req.PromptCacheKey != "" && b.profile.SupportsPromptCacheKey {
		wire.PromptCacheKey = openai.String(req.PromptCacheKey)
	}
	if req.PromptCacheComparisonResponseID != "" && b.profile.SupportsPromptCacheDiagnostics {
		// Send only comparison_response_id; models like gpt-6.2-sol reject
		// mode/ttl fields inside prompt_cache_options.
		wire.PromptCacheOptions = responses.ResponseNewParamsPromptCacheOptions{
			ComparisonResponseID: openai.String(req.PromptCacheComparisonResponseID),
		}
	}
	if req.MaxOutputTokens > 0 && !b.profile.OmitMaxOutputTokens {
		wire.MaxOutputTokens = openai.Int(req.MaxOutputTokens)
	}
	var patchCallIDs map[string]bool
	if b.profile.SupportsCodexApplyPatch {
		patchCallIDs = make(map[string]bool)
	}
	var callOrder map[string]int
	var pendingSourceNote string
	for index, message := range req.Messages {
		if len(message.RawItems) > 0 && message.ReplayProvider != b.profile.ID && (b.profile.ThirdParty || tukamodel.IsResponsesConnection(message.ReplayProvider)) {
			return wire, contracts.E(contracts.ErrInvalidArgument, "无法跨连接回放模型历史", nil)
		}
		nextIsTool := index+1 < len(req.Messages) && req.Messages[index+1].Role == "tool"
		// Ark rejects synthetic messages between calls and their outputs. Defer
		// only Tuka's source note, preserving the provider's ordered replay.
		if nextIsTool && message.Role == "assistant" && len(message.ToolCalls) > 0 && message.SourceNote != "" {
			pendingSourceNote = message.SourceNote
			message.Content = strings.TrimSuffix(message.Content, message.SourceNote)
			message.SourceNote = ""
		}
		items, err := b.responseInputItems(ctx, message)
		if err != nil {
			return responses.ResponseNewParams{}, err
		}
		if len(message.ToolCalls) > 1 {
			// ADK records completion order. Ordered replay can restore calls
			// in a different order from their output_index markers.
			callOrder = make(map[string]int, len(message.ToolCalls))
			for i, item := range items {
				if id := item.GetCallID(); id != nil {
					callOrder[*id] = i
				}
			}
		}
		if patchCallIDs != nil {
			for i, item := range items {
				if item.OfCustomToolCall != nil && item.OfCustomToolCall.Name == codexApplyPatchName {
					patchCallIDs[item.OfCustomToolCall.CallID] = true
				} else if item.OfFunctionCall != nil {
					delete(patchCallIDs, item.OfFunctionCall.CallID)
				}
				if item.OfFunctionCallOutput != nil && patchCallIDs[message.ToolCallID] {
					if len(message.ToolMedia) > 0 {
						return wire, contracts.E(contracts.ErrUnsupportedCapability, "apply_patch results must be text", nil)
					}
					items[i] = responses.ResponseInputItemParamOfCustomToolCallOutput(message.ToolCallID, codexApplyPatchResultText(message.Content))
					delete(patchCallIDs, message.ToolCallID)
				}
			}
		}
		wire.Input.OfInputItemList = append(wire.Input.OfInputItemList, items...)
		if message.Role != "tool" || nextIsTool {
			continue
		}
		if callOrder != nil {
			input := wire.Input.OfInputItemList
			first := len(input)
			for first > 0 && (input[first-1].OfFunctionCallOutput != nil || input[first-1].OfCustomToolCallOutput != nil) {
				first--
			}
			results := input[first:]
			sort.SliceStable(results, func(i, j int) bool {
				return callOrder[*results[i].GetCallID()] < callOrder[*results[j].GetCallID()]
			})
			callOrder = nil
		}
		if pendingSourceNote != "" {
			wire.Input.OfInputItemList = append(wire.Input.OfInputItemList, assistantMessage(pendingSourceNote, "", ""))
			pendingSourceNote = ""
		}
	}
	if len(wire.Input.OfInputItemList) == 0 {
		return responses.ResponseNewParams{}, contracts.E(contracts.ErrInvalidArgument, b.profile.DisplayName+" input is empty", nil)
	}
	for _, tool := range req.HostedTools {
		if raw := tool.CatalogJSON(); raw != "" && b.profile.ThirdParty && b.cfg.CatalogURL != "" {
			wire.Tools = append(wire.Tools, param.Override[responses.ToolUnionParam](json.RawMessage(raw)))
			continue
		}
		switch tool.Type {
		case tukamodel.HostedToolWebSearch:
			if tool.EnableVideoUnderstanding {
				return responses.ResponseNewParams{}, contracts.E(
					contracts.ErrInvalidArgument,
					"enable_video_understanding is only valid for x_search",
					nil,
				)
			}
			if b.profile.ThirdParty && (tool.EnableImageUnderstanding || tool.EnableImageSearch) {
				return responses.ResponseNewParams{}, contracts.E(
					contracts.ErrUnsupportedCapability,
					fmt.Sprintf("unsupported %s hosted tool option for %q", b.profile.DisplayName, tool.Type),
					nil,
				)
			}
			if tool.EnableImageUnderstanding || tool.EnableImageSearch {
				payload, err := json.Marshal(tool)
				if err != nil {
					return responses.ResponseNewParams{}, contracts.E(contracts.ErrInvalidArgument, "encode web_search hosted tool", err)
				}
				wire.Tools = append(wire.Tools, param.Override[responses.ToolUnionParam](json.RawMessage(payload)))
			} else {
				wire.Tools = append(wire.Tools, responses.ToolParamOfWebSearch(responses.WebSearchToolTypeWebSearch))
			}
		case tukamodel.HostedToolXSearch:
			if !b.profile.SupportsXSearch {
				return responses.ResponseNewParams{}, contracts.E(
					contracts.ErrUnsupportedCapability,
					fmt.Sprintf("unsupported %s hosted tool %q", b.profile.DisplayName, tool.Type),
					nil,
				)
			}
			// x_search is a Grok extension that is not yet modeled by the OpenAI
			// Go SDK. Override only this union member while retaining the SDK for
			// the rest of the Responses request schema.
			if tool.EnableImageSearch {
				return responses.ResponseNewParams{}, contracts.E(
					contracts.ErrInvalidArgument,
					"enable_image_search is only valid for web_search",
					nil,
				)
			}
			payload, err := json.Marshal(tool)
			if err != nil {
				return responses.ResponseNewParams{}, contracts.E(contracts.ErrInvalidArgument, "encode x_search hosted tool", err)
			}
			wire.Tools = append(wire.Tools, param.Override[responses.ToolUnionParam](json.RawMessage(payload)))
		case tukamodel.HostedToolCode:
			if tool.EnableImageUnderstanding || tool.EnableImageSearch || tool.EnableVideoUnderstanding {
				return responses.ResponseNewParams{}, contracts.E(
					contracts.ErrInvalidArgument,
					"search capability parameters are not valid for code_interpreter",
					nil,
				)
			}
			if !b.profile.SupportsCodeInterpreter {
				return responses.ResponseNewParams{}, contracts.E(
					contracts.ErrUnsupportedCapability,
					fmt.Sprintf("unsupported %s hosted tool %q", b.profile.DisplayName, tool.Type),
					nil,
				)
			}
			// SuperGrok accepts the OpenAI-compatible shorthand without a
			// container object and provisions an isolated Python sandbox itself.
			wire.Tools = append(wire.Tools, param.Override[responses.ToolUnionParam](json.RawMessage(`{"type":"code_interpreter"}`)))
		default:
			return responses.ResponseNewParams{}, contracts.E(
				contracts.ErrUnsupportedCapability,
				fmt.Sprintf("unsupported %s hosted tool %q", b.profile.DisplayName, tool.Type),
				nil,
			)
		}
	}
	for _, tool := range req.Tools {
		if b.profile.ID == "openai" && tool.Name == codexApplyPatchName {
			if b.profile.SupportsCodexApplyPatch {
				custom := responses.ToolParamOfCustom(tool.Name)
				custom.OfCustom.Description = openai.String(codexApplyPatchDescription)
				custom.OfCustom.Format = shared.CustomToolInputFormatParamOfGrammar(strings.ReplaceAll(codexApplyPatchGrammar, "\r\n", "\n"), "lark")
				wire.Tools = append(wire.Tools, custom)
			}
			// The reserved tool is not advertised as a JSON function in API-key mode.
			continue
		}
		if tool.Name == "" || !json.Valid(tool.Parameters) {
			return responses.ResponseNewParams{}, contracts.E(contracts.ErrInvalidArgument, b.profile.DisplayName+" tool name and valid JSON schema are required", nil)
		}
		var parameters map[string]any
		if err := json.Unmarshal(tool.Parameters, &parameters); err != nil || parameters == nil {
			return responses.ResponseNewParams{}, contracts.E(contracts.ErrInvalidArgument, b.profile.DisplayName+" tool parameters must be a JSON object", err)
		}
		function := responses.ToolParamOfFunction(tool.Name, parameters, tool.Strict)
		if tool.Description != "" {
			function.OfFunction.Description = openai.String(tool.Description)
		}
		wire.Tools = append(wire.Tools, function)
	}
	if len(wire.Tools) > 0 {
		if !b.profile.ThirdParty {
			wire.ParallelToolCalls = openai.Bool(true)
		}
		if req.ToolChoice == tukamodel.ToolChoiceNone {
			wire.ToolChoice = responses.ResponseNewParamsToolChoiceUnion{
				OfToolChoiceMode: param.NewOpt(responses.ToolChoiceOptionsNone),
			}
		}
	}
	temperatureAllowed := true
	omitOff := b.profile.OmitReasoningWhenOff && !strings.HasPrefix(req.Model, "grok-4.3")
	if req.Thinking.Level != "" && req.Thinking.Level != tukamodel.ThinkingAuto && (req.Thinking.Level != tukamodel.ThinkingOff || !omitOff) {
		effort, err := tukamodel.MapThinking(b.profile.ThinkingProvider, req.Thinking.Level, req.AllowDowngrade)
		if err != nil {
			return responses.ResponseNewParams{}, err
		}
		wire.Reasoning.Effort = shared.ReasoningEffort(effort)
		if _, omit := b.omitReasoningSummary.Load(req.Model); !omit && !localOmit.reasoningSummary && b.profile.SupportsReasoningSummary && req.Thinking.Summary && effort != "none" {
			summary := b.profile.ReasoningSummary
			if summary == "" {
				summary = shared.ReasoningSummaryAuto
			}
			wire.Reasoning.Summary = summary
		}
		if effort != "none" {
			// GPT reasoning requests do not accept sampling controls.
			temperatureAllowed = false
		}
	}
	if req.Temperature != nil && temperatureAllowed && !b.profile.OmitTemperature {
		wire.Temperature = openai.Float(float64(*req.Temperature))
	}
	if _, omit := b.omitEncryptedInclude.Load(req.Model); !omit && !localOmit.encryptedInclude && b.profile.SupportsEncryptedItems && !effectiveStore && req.Thinking.PreserveItems {
		wire.Include = []responses.ResponseIncludable{responses.ResponseIncludableReasoningEncryptedContent}
	}
	if b.profile.ID == "openai" {
		for _, tool := range req.HostedTools {
			if tool.Type == tukamodel.HostedToolWebSearch {
				wire.Include = append(wire.Include, responses.ResponseIncludableWebSearchCallActionSources)
				break
			}
		}
	}
	return wire, nil
}

func marshalStreamingRequest(wire responses.ResponseNewParams) ([]byte, error) {
	payload, err := json.Marshal(wire)
	if err != nil {
		return nil, err
	}
	// The SDK's high-level NewStreaming method injects this transport flag.
	// Tuka marshals the SDK params itself so its bounded SSE transport remains in control.
	var fields map[string]json.RawMessage
	if err := json.Unmarshal(payload, &fields); err != nil {
		return nil, err
	}
	fields["stream"] = json.RawMessage("true")
	return json.Marshal(fields)
}

func (b *Backend) normalizedReplay(rawItems json.RawMessage) ([]responses.ResponseInputItemUnion, error) {
	if len(rawItems) == 0 {
		return nil, nil
	}
	var opaque []json.RawMessage
	if err := json.Unmarshal(rawItems, &opaque); err != nil {
		return nil, contracts.E(contracts.ErrInvalidArgument, "decode "+b.profile.DisplayName+" continuation items", err)
	}
	// Older Tuka releases could persist both a provisional and a completed
	// encrypted snapshot for the same streamed output item. Normalize again at
	// replay time so existing sessions self-heal without rewriting their event
	// history. The last revision for an ID wins while retaining the item's first
	// position in the response output order.
	normalized := make([]responses.ResponseInputItemUnion, 0, len(opaque))
	normalizedPayloadKeys := make([]string, 0, len(opaque))
	idIndexes := make(map[string]int)
	payloadIndexes := make(map[string]int)
	for _, raw := range opaque {
		if b.profile.OmitReasoningStatusReplay {
			var err error
			raw, err = omitReasoningReplayStatus(raw)
			if err != nil {
				return nil, contracts.E(contracts.ErrInvalidArgument, "invalid "+b.profile.DisplayName+" continuation item", err)
			}
		}
		var item responses.ResponseInputItemUnion
		if !json.Valid(raw) || json.Unmarshal(raw, &item) != nil {
			return nil, contracts.E(contracts.ErrInvalidArgument, "invalid "+b.profile.DisplayName+" continuation item", nil)
		}
		var payloadKey string
		switch item.Type {
		case "message", "function_call":
			if (item.Type == "message" && (!b.profile.OrderedReplay || item.Role != "assistant")) ||
				(item.Type == "function_call" && item.CallID == "") {
				return nil, contracts.E(contracts.ErrInvalidArgument, "invalid assistant replay item", nil)
			}
			// These are ordered positions, not revisions of opaque reasoning.
			normalized = append(normalized, item)
			normalizedPayloadKeys = append(normalizedPayloadKeys, "")
			continue
		case "reasoning":
			if b.profile.SupportsEncryptedItems && item.EncryptedContent != "" {
				payloadKey = item.Type + "\x00" + item.EncryptedContent
			} else if b.profile.ReplayReasoningText && rawItemHasReplayPayload(raw) && (item.ID != "" || b.profile.isGateway()) {
				if item.ID == "" {
					// Separate ID-less plaintext steps can have identical text.
					normalized = append(normalized, item)
					normalizedPayloadKeys = append(normalizedPayloadKeys, "")
					continue
				}
				payloadKey = item.Type + "\x00" + item.ID
			} else {
				return nil, contracts.E(contracts.ErrInvalidArgument, "invalid "+b.profile.DisplayName+" continuation item", nil)
			}
		case "compaction":
			continue
		case "web_search_call":
			if item.ID == "" {
				return nil, contracts.E(contracts.ErrInvalidArgument, "invalid "+b.profile.DisplayName+" continuation item", nil)
			}
			payloadKey = item.Type + "\x00" + item.ID
		case "x_search_call":
			if !b.profile.SupportsXSearch || item.ID == "" {
				return nil, contracts.E(contracts.ErrInvalidArgument, "invalid "+b.profile.DisplayName+" continuation item", nil)
			}
			payloadKey = item.Type + "\x00" + item.ID
		case "custom_tool_call":
			if !b.profile.SupportsXSearch || item.ID == "" {
				return nil, contracts.E(contracts.ErrInvalidArgument, "invalid "+b.profile.DisplayName+" continuation item", nil)
			}
			if _, ok := hostedCustomToolName(item.Name, item.CallID); !ok {
				return nil, contracts.E(contracts.ErrInvalidArgument, "invalid "+b.profile.DisplayName+" continuation item", nil)
			}
			payloadKey = item.Type + "\x00" + item.ID
		case "code_interpreter_call":
			if !b.profile.SupportsCodeInterpreter || item.ID == "" {
				return nil, contracts.E(contracts.ErrInvalidArgument, "invalid "+b.profile.DisplayName+" continuation item", nil)
			}
			payloadKey = item.Type + "\x00" + item.ID
		default:
			return nil, contracts.E(contracts.ErrInvalidArgument, "invalid "+b.profile.DisplayName+" continuation item", nil)
		}
		index, exists := -1, false
		if item.ID != "" {
			index, exists = idIndexes[item.Type+"\x00"+item.ID]
		}
		if !exists {
			index, exists = payloadIndexes[payloadKey]
		}
		if exists {
			if item.Type != "reasoning" {
				merged := mergeReplaySnapshots(json.RawMessage(normalized[index].RawJSON()), raw)
				if err := json.Unmarshal(merged, &item); err != nil {
					return nil, contracts.E(contracts.ErrInvalidArgument, "invalid hosted tool history", err)
				}
			}
			previousPayloadKey := normalizedPayloadKeys[index]
			if payloadIndexes[previousPayloadKey] == index {
				delete(payloadIndexes, previousPayloadKey)
			}
			normalized[index] = item
			normalizedPayloadKeys[index] = payloadKey
		} else {
			index = len(normalized)
			normalized = append(normalized, item)
			normalizedPayloadKeys = append(normalizedPayloadKeys, payloadKey)
		}
		payloadIndexes[payloadKey] = index
		if item.ID != "" {
			idIndexes[item.Type+"\x00"+item.ID] = index
		}
	}
	return normalized, nil
}

func assistantMessage(text, id string, phase responses.ResponseOutputMessagePhase) responses.ResponseInputItemUnionParam {
	content := []responses.ResponseOutputMessageContentUnionParam{{OfOutputText: &responses.ResponseOutputTextParam{
		Text: text, Annotations: []responses.ResponseOutputTextAnnotationUnionParam{},
	}}}
	item := responses.ResponseInputItemParamOfOutputMessage(content, id, responses.ResponseOutputMessageStatusCompleted)
	item.OfOutputMessage.Phase = phase
	return item
}

func (b *Backend) responseInputItems(ctx context.Context, message tukamodel.Message) (responses.ResponseInputParam, error) {
	var items responses.ResponseInputParam
	replay, err := b.normalizedReplay(message.RawItems)
	if err != nil {
		return nil, err
	}
	// ADK owns the tool calls. Only replay positions still present in history
	// after tool filtering, and never duplicate their arguments in the signature.
	calls := make(map[string]responses.ResponseInputItemUnionParam, len(message.ToolCalls))
	for _, call := range message.ToolCalls {
		if call.ID == "" || call.Name == "" || !json.Valid(call.Arguments) {
			return nil, contracts.E(contracts.ErrInvalidArgument, "invalid "+b.profile.DisplayName+" function call replay", nil)
		}
		if b.profile.SupportsCodexApplyPatch && call.Name == codexApplyPatchName {
			var args codexApplyPatchArgs
			if err := json.Unmarshal(call.Arguments, &args); err == nil && args.Patch != nil {
				calls[call.ID] = responses.ResponseInputItemParamOfCustomToolCall(call.ID, *args.Patch, call.Name)
				continue
			}
		}
		calls[call.ID] = responses.ResponseInputItemParamOfFunctionCall(string(call.Arguments), call.ID, call.Name)
	}
	for _, item := range replay {
		switch item.Type {
		case "function_call":
			if call, ok := calls[item.CallID]; ok {
				if b.profile.isGateway() && call.OfFunctionCall != nil {
					call.OfFunctionCall.SetExtraFields(gatewaySignatures(item.RawJSON()))
				}
				items = append(items, call)
				delete(calls, item.CallID)
			}
		case "message":
			items = append(items, item.ToParam())
			message.Content = message.SourceNote
		default:
			items = append(items, item.ToParam())
		}
	}
	switch message.Role {
	case "system", "user":
		if message.Role == "system" && (len(message.Images) > 0 || len(message.Files) > 0) {
			return nil, contracts.E(contracts.ErrInvalidArgument, b.profile.DisplayName+" system messages cannot contain attachments", nil)
		}
		if message.Content == "" && len(message.Images) == 0 && len(message.Files) == 0 {
			return items, nil
		}
		content := make(responses.ResponseInputMessageContentListParam, 0, 1+len(message.Images)+len(message.Files))
		if message.Content != "" {
			content = append(content, responses.ResponseInputContentParamOfInputText(message.Content))
		}
		for _, image := range message.Images {
			if !strings.HasPrefix(image.MIMEType, "image/") || (len(image.Data) == 0 && image.URL == "") || (len(image.Data) > 0 && image.URL != "") {
				return nil, contracts.E(contracts.ErrInvalidArgument, "OpenAI image input is invalid", nil)
			}
			inputImage := responses.ResponseInputContentParamOfInputImage(responses.ResponseInputImageDetailHigh)
			imageURL := image.URL
			if imageURL == "" {
				imageURL = "data:" + image.MIMEType + ";base64," + base64.StdEncoding.EncodeToString(image.Data)
			} else if _, ok := localmedia.ParseReference(imageURL); ok {
				if b.cfg.MediaReader == nil {
					return nil, contracts.E(contracts.ErrUnavailable, "local media store is not configured", nil)
				}
				data, mimeType, err := b.cfg.MediaReader(ctx, imageURL)
				if err != nil {
					return nil, contracts.E(contracts.ErrUnavailable, "read local image input", err)
				}
				if mimeType == "" {
					mimeType = image.MIMEType
				}
				imageURL = "data:" + mimeType + ";base64," + base64.StdEncoding.EncodeToString(data)
			}
			inputImage.OfInputImage.ImageURL = openai.String(imageURL)
			content = append(content, inputImage)
		}
		for _, file := range message.Files {
			if strings.TrimSpace(file.Name) == "" || strings.TrimSpace(file.URL) == "" || strings.TrimSpace(file.MIMEType) == "" {
				return nil, contracts.E(contracts.ErrInvalidArgument, b.profile.DisplayName+" file input is invalid", nil)
			}
			inputFile := &responses.ResponseInputFileParam{Filename: openai.String(file.Name)}
			if _, ok := localmedia.ParseReference(file.URL); ok {
				if b.cfg.MediaReader == nil {
					return nil, contracts.E(contracts.ErrUnavailable, "local media store is not configured", nil)
				}
				data, mimeType, err := b.cfg.MediaReader(ctx, file.URL)
				if err != nil {
					return nil, contracts.E(contracts.ErrUnavailable, "read local file input", err)
				}
				if mimeType == "" {
					mimeType = file.MIMEType
				}
				inputFile.FileData = openai.String("data:" + mimeType + ";base64," + base64.StdEncoding.EncodeToString(data))
			} else if b.profile.ID == "openai" {
				data, err := b.downloadInputFile(ctx, file.URL)
				if err != nil {
					return nil, err
				}
				inputFile.FileData = openai.String("data:" + file.MIMEType + ";base64," + base64.StdEncoding.EncodeToString(data))
			} else {
				inputFile.FileURL = openai.String(file.URL)
			}
			content = append(content, responses.ResponseInputContentUnionParam{OfInputFile: inputFile})
		}
		wireRole := message.Role
		if wireRole == "system" && b.profile.SystemAsDeveloper {
			wireRole = "developer"
		}
		item := responses.ResponseInputItemParamOfInputMessage(content, wireRole)
		item.OfInputMessage.Type = "message"
		items = append(items, item)
	case "assistant":
		if message.Content != "" {
			items = append(items, assistantMessage(message.Content, "", ""))
		}
		for _, call := range message.ToolCalls {
			if pending, ok := calls[call.ID]; ok {
				items = append(items, pending)
			}
		}
	case "tool":
		if message.ToolCallID == "" {
			return nil, contracts.E(contracts.ErrInvalidArgument, b.profile.DisplayName+" function output is missing call id", nil)
		}
		item := responses.ResponseInputItemParamOfFunctionCallOutput(message.Content)
		if len(message.ToolMedia) > 0 {
			output := responses.ResponseFunctionCallOutputItemListParam{responses.ResponseFunctionCallOutputItemParamOfInputText(message.Content)}
			for _, media := range message.ToolMedia {
				data, mimeType, uri := media.Data, media.MIMEType, media.URL
				if _, local := localmedia.ParseReference(uri); local {
					if b.cfg.MediaReader == nil {
						return nil, contracts.E(contracts.ErrUnavailable, "local media store is not configured", nil)
					}
					var resolved string
					data, resolved, err = b.cfg.MediaReader(ctx, uri)
					if err != nil {
						return nil, contracts.E(contracts.ErrUnavailable, "read local tool result", err)
					}
					if resolved != "" {
						mimeType = resolved
					}
				}
				if len(data) > 0 {
					uri = "data:" + mimeType + ";base64," + base64.StdEncoding.EncodeToString(data)
				} else if !strings.HasPrefix(uri, "https://") {
					return nil, contracts.E(contracts.ErrUnsupportedCapability, "unsupported tool result URI", nil)
				}
				if strings.HasPrefix(mimeType, "image/") {
					output = append(output, responses.ResponseFunctionCallOutputItemUnionParam{OfInputImage: &responses.ResponseInputImageContentParam{ImageURL: openai.String(uri)}})
				} else {
					if b.profile.ID == "deepseek" {
						return nil, contracts.E(contracts.ErrUnsupportedCapability, "DeepSeek tool results support text and images only", nil)
					}
					file := &responses.ResponseInputFileContentParam{}
					if media.Name != "" {
						file.Filename = openai.String(media.Name)
					}
					if len(data) > 0 {
						file.FileData = openai.String(uri)
					} else {
						file.FileURL = openai.String(uri)
					}
					output = append(output, responses.ResponseFunctionCallOutputItemUnionParam{OfInputFile: file})
				}
			}
			item = responses.ResponseInputItemParamOfFunctionCallOutput(output)
		}
		item.OfFunctionCallOutput.CallID = param.NewOpt(message.ToolCallID)
		items = append(items, item)
	default:
		return nil, contracts.E(contracts.ErrInvalidArgument, fmt.Sprintf("unsupported %s message role %q", b.profile.DisplayName, message.Role), nil)
	}
	return items, nil
}

func (b *Backend) downloadInputFile(ctx context.Context, rawURL string) ([]byte, error) {
	parsed, err := url.Parse(strings.TrimSpace(rawURL))
	if err != nil || parsed.Scheme != "https" || parsed.Host == "" || parsed.User != nil {
		return nil, contracts.E(contracts.ErrInvalidArgument, "OpenAI file URL is invalid", err)
	}
	request, err := http.NewRequestWithContext(ctx, http.MethodGet, parsed.String(), nil)
	if err != nil {
		return nil, contracts.E(contracts.ErrInvalidArgument, "build OpenAI file download request", err)
	}
	request.Header.Set("User-Agent", tukamodel.DefaultUserAgent)
	response, err := b.cfg.HTTPClient.Do(request)
	if err != nil {
		return nil, contracts.E(contracts.ErrUnavailable, "download OpenAI file input", err)
	}
	defer func() { _ = response.Body.Close() }()
	if response.StatusCode != http.StatusOK {
		return nil, contracts.E(contracts.ErrUnavailable, fmt.Sprintf("download OpenAI file input: status %d", response.StatusCode), nil)
	}
	if response.ContentLength > maxInputFileBytes {
		return nil, contracts.E(contracts.ErrInvalidArgument, "OpenAI file input exceeds 10 MiB", nil)
	}
	data, err := io.ReadAll(io.LimitReader(response.Body, maxInputFileBytes+1))
	if err != nil {
		return nil, contracts.E(contracts.ErrUnavailable, "read OpenAI file input", err)
	}
	if len(data) == 0 || int64(len(data)) > maxInputFileBytes {
		return nil, contracts.E(contracts.ErrInvalidArgument, "OpenAI file input is empty or exceeds 10 MiB", nil)
	}
	return data, nil
}

func rawItemHasReplayPayload(raw json.RawMessage) bool {
	var item struct {
		Content []json.RawMessage `json:"content"`
		Summary []json.RawMessage `json:"summary"`
	}
	return json.Unmarshal(raw, &item) == nil && (len(item.Content) > 0 || len(item.Summary) > 0)
}

// omitReasoningReplayStatus keeps the provider-owned item intact except for
// status, which is populated on Responses output items but rejected by Grok on
// input. The raw map preserves extension fields unknown to the OpenAI SDK.
func omitReasoningReplayStatus(raw json.RawMessage) (json.RawMessage, error) {
	var fields map[string]json.RawMessage
	if err := json.Unmarshal(raw, &fields); err != nil {
		return nil, err
	}
	var itemType string
	if err := json.Unmarshal(fields["type"], &itemType); err != nil || itemType != "reasoning" {
		return raw, nil
	}
	if _, exists := fields["status"]; !exists {
		return raw, nil
	}
	delete(fields, "status")
	return json.Marshal(fields)
}

// PromptInput uses the same replay deduplication as the wire encoder.
// Ciphertext is represented by a fixed reserve, not fed to the tokenizer.
func (b *Backend) PromptInput(req tukamodel.Request) (tukamodel.Request, error) {
	req.Messages = slices.Clone(req.Messages)
	for i := range req.Messages {
		msg := &req.Messages[i]
		replay, err := b.normalizedReplay(msg.RawItems)
		if err != nil {
			return tukamodel.Request{}, err
		}
		msg.RawItems = nil
		for _, item := range replay {
			if item.Type == "message" || item.Type == "function_call" {
				// ADK already accounts for text and arguments. Reserve only
				// opaque signatures that will survive tool filtering.
				if item.Type == "function_call" && b.profile.isGateway() && len(gatewaySignatures(item.RawJSON())) > 0 &&
					slices.ContainsFunc(msg.ToolCalls, func(call tukamodel.ToolCall) bool { return call.ID == item.CallID }) {
					msg.OpaqueReplay++
				}
				continue
			}
			if item.EncryptedContent != "" || item.Type != "reasoning" {
				// Hosted replay may also contain provider-side state we cannot count.
				msg.OpaqueReplay++
			}
			for _, part := range item.Content.OfResponseReasoningItemContentArray {
				msg.ReplayText = append(msg.ReplayText, part.Text)
			}
			for _, part := range item.Summary {
				msg.ReplayText = append(msg.ReplayText, part.Text)
			}
			for _, text := range []string{item.Code, item.Input, item.Action.Query} {
				if text != "" {
					msg.ReplayText = append(msg.ReplayText, text)
				}
			}
			msg.ReplayText = append(msg.ReplayText, item.Action.Queries...)
			for _, output := range item.Outputs {
				if output.Logs != "" {
					msg.ReplayText = append(msg.ReplayText, output.Logs)
				}
			}
		}
	}
	return req, nil
}

func classifyStatus(status int) (contracts.ErrorCode, bool) {
	switch {
	case status == http.StatusUnauthorized:
		return contracts.ErrAuthRequired, false
	case status == http.StatusForbidden:
		return contracts.ErrPermissionDenied, false
	case status == http.StatusRequestTimeout:
		return contracts.ErrTimeout, true
	case status == http.StatusTooManyRequests:
		return contracts.ErrRateLimited, true
	case status >= 400 && status < 500:
		return contracts.ErrInvalidArgument, false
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

func hostedCustomToolName(name, callID string) (string, bool) {
	switch name {
	case "search_images", "view_image", "view_x_video":
		return name, true
	default:
		if strings.HasPrefix(name, "x_") || strings.HasPrefix(callID, "xs_call-") {
			return "x_search", true
		}
		return "", false
	}
}

type hostedCustomTool struct {
	name string
}

const (
	codexApplyPatchName        = "apply_patch"
	codexApplyPatchDescription = "The `apply_patch` tool can be used to edit files. This is a FREEFORM tool, so do not wrap the patch in JSON."
)

// Codex's single-environment grammar, verified against openai/codex at
// 4c4f82e5fbd9fbbfa310010b9ac8c4871b58b258 (codex-rs/core/assets/tools/apply_patch.lark).
// Keep the grammar verbatim, including its trailing newline. See apply_patch.LICENSE.
//
//go:embed apply_patch.lark
var codexApplyPatchGrammar string

type codexApplyPatchArgs struct {
	Patch *string `json:"patch"`
}

// ADK stores structured results, but Codex sends plain text to the model.
func codexApplyPatchResultText(content string) string {
	var result struct {
		Message string `json:"message"`
		Error   string `json:"error"`
	}
	if json.Unmarshal([]byte(content), &result) == nil {
		if result.Error != "" {
			// Strip ADK's ToolError metadata from pre-execution failures.
			if coded, ok := strings.CutPrefix(result.Error, "apply_patch: "); ok {
				if _, detail, ok := strings.Cut(coded, ": "); ok && strings.HasPrefix(detail, "apply_patch verification failed: ") {
					return detail
				}
			}
			return result.Error
		}
		if result.Message != "" {
			return result.Message
		}
	}
	return content
}

type toolAccumulator struct {
	signatures  map[string]any
	customPatch bool
	id          string
	name        string
	args        strings.Builder
	start       bool
	ended       bool
}

type streamedMessage struct {
	done  map[int64]string // Third-party part snapshots, only used if the message itself has no answer.
	phase responses.ResponseOutputMessagePhase
	text  strings.Builder
}

type responseContentLocation struct {
	outputIndex  int
	contentIndex int
}

type responseCitationSlot struct {
	responseContentLocation
	annotationIndex int64
}

type responseCitationCollector struct {
	unpositioned *tukamodel.SearchSources
	citations    map[responseCitationSlot]tukamodel.Citation
	order        []responseCitationSlot
	textLength   map[responseContentLocation]int64
	textOrder    []responseContentLocation
}

func newResponseCitationCollector() *responseCitationCollector {
	return &responseCitationCollector{
		citations:  make(map[responseCitationSlot]tukamodel.Citation),
		textLength: make(map[responseContentLocation]int64),
	}
}

func (c *responseCitationCollector) observeText(location responseContentLocation, delta string) {
	if _, exists := c.textLength[location]; !exists {
		c.textOrder = append(c.textOrder, location)
	}
	c.textLength[location] += int64(utf8.RuneCountInString(delta))
}

func (c *responseCitationCollector) add(
	location responseContentLocation,
	annotationIndex int64,
	annotation responses.ResponseOutputTextAnnotationUnion,
) (dropped bool) {
	if annotation.Type != "url_citation" {
		return false
	}
	// Ark returns URL annotations without offsets. Keep the source but do
	// not invent a span in the assistant text.
	if c.unpositioned != nil && !annotation.JSON.StartIndex.Valid() && !annotation.JSON.EndIndex.Valid() {
		c.unpositioned.Add(annotation.URL, annotation.Title)
		return false
	}
	if location.outputIndex < 0 || location.contentIndex < 0 || annotationIndex < 0 ||
		annotation.StartIndex < 0 || annotation.EndIndex <= annotation.StartIndex {
		return true
	}
	parsed, err := url.ParseRequestURI(strings.TrimSpace(annotation.URL))
	if err != nil || (parsed.Scheme != "http" && parsed.Scheme != "https") || parsed.Host == "" || parsed.User != nil {
		return true
	}
	slot := responseCitationSlot{responseContentLocation: location, annotationIndex: annotationIndex}
	if _, exists := c.citations[slot]; !exists {
		c.order = append(c.order, slot)
	}
	c.citations[slot] = tukamodel.Citation{
		StartIndex: annotation.StartIndex,
		EndIndex:   annotation.EndIndex,
		Title:      strings.TrimSpace(annotation.Title),
		URL:        parsed.String(),
	}
	return false
}

func (c *responseCitationCollector) addStream(
	location responseContentLocation,
	annotationIndex int64,
	annotation any,
) (dropped bool) {
	raw, err := json.Marshal(annotation)
	if err != nil {
		return true
	}
	var decoded responses.ResponseOutputTextAnnotationUnion
	if err := json.Unmarshal(raw, &decoded); err != nil {
		return true
	}
	return c.add(location, annotationIndex, decoded)
}

// normalized merges streamed annotations with the canonical response snapshot
// and converts each content-local range into the concatenated visible-text
// coordinate space used by the ADK response. Invalid citation metadata is
// non-essential and is dropped without discarding the provider's answer.
func (c *responseCitationCollector) normalized(resp responses.Response) ([]tukamodel.Citation, int) {
	baseByLocation := make(map[responseContentLocation]int64)
	lengthByLocation := make(map[responseContentLocation]int64)
	invalid := 0
	var nextBase int64
	for outputIndex, output := range resp.Output {
		if output.Type != "message" {
			continue
		}
		for contentIndex, content := range output.Content {
			if content.Type != "output_text" {
				continue
			}
			location := responseContentLocation{outputIndex: outputIndex, contentIndex: contentIndex}
			baseByLocation[location] = nextBase
			length := int64(utf8.RuneCountInString(content.Text))
			lengthByLocation[location] = length
			nextBase += length
			for annotationIndex, annotation := range content.Annotations {
				if c.add(location, int64(annotationIndex), annotation) {
					invalid++
				}
			}
		}
	}
	// Compatible gateways may omit message content from response.completed even
	// though they emitted valid deltas and annotation events. Preserve those
	// citations using the observed text order as a bounded fallback.
	for _, location := range c.textOrder {
		if _, exists := baseByLocation[location]; exists {
			continue
		}
		baseByLocation[location] = nextBase
		lengthByLocation[location] = c.textLength[location]
		nextBase += c.textLength[location]
	}

	slots := append([]responseCitationSlot(nil), c.order...)
	sort.SliceStable(slots, func(i, j int) bool {
		left, right := slots[i], slots[j]
		if left.outputIndex != right.outputIndex {
			return left.outputIndex < right.outputIndex
		}
		if left.contentIndex != right.contentIndex {
			return left.contentIndex < right.contentIndex
		}
		return left.annotationIndex < right.annotationIndex
	})
	result := make([]tukamodel.Citation, 0, len(slots))
	seen := make(map[string]struct{}, len(slots))
	for _, slot := range slots {
		citation := c.citations[slot]
		base, exists := baseByLocation[slot.responseContentLocation]
		if !exists {
			continue
		}
		if length, known := lengthByLocation[slot.responseContentLocation]; known && citation.EndIndex > length {
			invalid++
			continue
		}
		citation.StartIndex += base
		citation.EndIndex += base
		key := fmt.Sprintf("%d\x00%d\x00%s", citation.StartIndex, citation.EndIndex, citation.URL)
		if _, duplicate := seen[key]; duplicate {
			continue
		}
		seen[key] = struct{}{}
		result = append(result, citation)
	}
	return result, invalid
}

func (b *Backend) decode(ctx context.Context, cancel context.CancelFunc, response *http.Response, secret, promptCacheKey, comparisonResponseID string, allowInitialCount, allowApplyPatch bool) tukamodel.EventStream {
	return b.decodeWithNotices(ctx, cancel, response, secret, promptCacheKey, comparisonResponseID, allowInitialCount, allowApplyPatch, nil, nil)
}

func (b *Backend) decodeWithNotices(ctx context.Context, cancel context.CancelFunc, response *http.Response, secret, promptCacheKey, comparisonResponseID string, allowInitialCount, allowApplyPatch bool, compatibilityNotices []contracts.CompatibilityNoticeRecord, hosted []tukamodel.HostedToolDefinition) tukamodel.EventStream {
	doubao := b.profile.ThirdParty && b.cfg.CatalogURL != "" && slices.ContainsFunc(hosted, isDoubaoSearch)
	// Accept opaque server-executed outputs only for this request's declarations.
	// They are not ADK calls or replay items. web_search keeps its richer decoder.
	var catalogCalls map[string]string
	if b.profile.ThirdParty && b.cfg.CatalogURL != "" {
		for _, tool := range hosted {
			if tool.CatalogJSON() == "" || tool.Type == tukamodel.HostedToolWebSearch {
				continue
			}
			if catalogCalls == nil {
				catalogCalls = make(map[string]string)
			}
			catalogCalls[string(tool.Type)+"_call"] = string(tool.Type)
		}
	}
	return func(yield func(tukamodel.StreamEvent, error) bool) {
		defer cancel()
		provider := b.profile.DisplayName
		started := false
		terminal := false
		textStarted := false
		textOutputIndex := -1
		textEndRawType := "response.output_text.done"
		thinkingStarted := false
		thinkingOutputIndex := -1
		thinkingEndRawType := "response.reasoning_summary_text.done"
		seenHostedTools := make(map[string]bool)
		outputSeen := make(map[int]bool)
		outputItems := make(map[int]string)
		outputIndexes := make(map[string]int)
		tools := make(map[int]*toolAccumulator)
		hostedCustomItems := make(map[int]hostedCustomTool)
		completedTools := make(map[string]int) // call_id -> original output index
		messages := make(map[int]*streamedMessage)
		ambiguous := false
		opaqueItems := make(map[int]json.RawMessage)
		citations := newResponseCitationCollector()
		messageAt := func(index int) *streamedMessage {
			if messages[index] == nil {
				messages[index] = &streamedMessage{}
			}
			return messages[index]
		}

		fail := func(code contracts.ErrorCode, message string, cause error) {
			yield(tukamodel.StreamEvent{}, contracts.E(code, message, cause))
		}
		failProvider := func(code contracts.ErrorCode, message string) {
			yield(tukamodel.StreamEvent{}, &contracts.Error{
				Code: code, Message: message,
				Retryable: code == contracts.ErrUnavailable || code == contracts.ErrRateLimited || code == contracts.ErrTimeout,
			})
		}
		// OpenAI-compatible gateways do not always preserve item_id on every
		// copy of an output item. Correlate by whichever stable key is available:
		// prefer an already-seen output_index, fall back to a previously-seen ID,
		// and accept a new index even when the ID is absent. IDs are useful wire
		// metadata, not a prerequisite for consuming otherwise usable output.
		resolveOutputItem := func(index int, itemID string) (int, string) {
			if outputSeen[index] {
				if b.profile.ThirdParty && itemID != "" && outputItems[index] != "" && outputItems[index] != itemID {
					ambiguous = true // Never infer an empty answer from colliding stream slots.
				}
				if itemID != "" {
					if outputItems[index] == "" {
						outputItems[index] = itemID
					}
					outputIndexes[itemID] = index
				}
				return index, outputItems[index]
			}
			if itemID != "" {
				if previousIndex, exists := outputIndexes[itemID]; exists {
					return previousIndex, outputItems[previousIndex]
				}
			}
			outputSeen[index] = true
			outputItems[index] = itemID
			if itemID != "" {
				outputIndexes[itemID] = index
			}
			return index, itemID
		}
		start := func(resp responses.Response) bool {
			if started {
				return true
			}
			started = true
			return yield(tukamodel.StreamEvent{
				Type: tukamodel.EventResponseStart, ResponseID: resp.ID, Model: string(resp.Model), RawType: "response.created",
			}, nil)
		}
		isPatchCall := func(item responses.ResponseOutputItemUnion) bool {
			return allowApplyPatch && item.Type == "custom_tool_call" && item.Name == codexApplyPatchName
		}
		var sources tukamodel.SearchSources
		if b.profile.ThirdParty {
			citations.unpositioned = &sources
		}
		ranHostedTool := false
		captureItem := func(index int, item responses.ResponseOutputItemUnion) (responses.ResponseOutputItemUnion, error) {
			raw := json.RawMessage(item.RawJSON())
			if item.Type == "" || !json.Valid(raw) {
				return item, fmt.Errorf("invalid %s output item", provider)
			}
			if catalogCalls[item.Type] != "" {
				ranHostedTool = true
				return item, nil
			}
			// Grok can omit both the name and call_id in its compact terminal
			// snapshot. Restore them before checking the hosted-tool allowlist.
			if item.Type == "custom_tool_call" && b.profile.SupportsXSearch && item.Name == "" && len(opaqueItems[index]) > 0 {
				raw = mergeReplaySnapshots(opaqueItems[index], raw)
				if err := json.Unmarshal(raw, &item); err != nil {
					return item, err
				}
			}
			customName, isHostedCustomCall := hostedCustomToolName(item.Name, item.CallID)
			isHostedCustomCall = item.Type == "custom_tool_call" && isHostedCustomCall
			if item.Type == "web_search_call" || item.Type == "x_search_call" || (isHostedCustomCall && customName == "x_search") {
				// Compatible providers can return titles and results absent from the SDK union.
				var search struct {
					Action struct {
						Sources []tukamodel.SearchSource `json:"sources"`
					} `json:"action"`
					Results []tukamodel.SearchSource `json:"results"`
				}
				sources.Add(item.Action.URL, "")
				_ = json.Unmarshal(raw, &search)
				for _, src := range search.Action.Sources {
					sources.Add(src.URL, src.Title)
				}
				for _, src := range search.Results {
					sources.Add(src.URL, src.Title)
				}
			}
			switch item.Type {
			case "message":
				if b.profile.ThirdParty {
					if item.Status != "" && item.Status != "completed" && item.Status != "in_progress" {
						ambiguous = true
					}
					for _, part := range item.Content {
						if part.Type != "output_text" {
							ambiguous = true
						}
					}
				}
				if b.profile.OrderedReplay && item.Phase != "" {
					messageAt(index).phase = item.Phase
				}
			case "reasoning", "function_call", "compaction":
			default:
				// Unknown output is not evidence of a clean initial prompt.
				ranHostedTool = ranHostedTool || !isPatchCall(item)
			}
			if item.Type == "custom_tool_call" && !isPatchCall(item) && (!b.profile.SupportsXSearch || !isHostedCustomCall) {
				return item, fmt.Errorf("unsupported %s custom tool call %q", provider, item.Name)
			}
			if item.Type == "x_search_call" && !b.profile.SupportsXSearch {
				return item, fmt.Errorf("unsupported %s output item type %q", provider, item.Type)
			}
			if item.Type == "code_interpreter_call" && !b.profile.SupportsCodeInterpreter {
				return item, fmt.Errorf("unsupported %s output item type %q", provider, item.Type)
			}
			captureReasoning := item.Type == "reasoning" && ((b.profile.SupportsEncryptedItems && item.EncryptedContent != "") ||
				(b.profile.ReplayReasoningText && (item.ID != "" || b.profile.isGateway()) && rawItemHasReplayPayload(raw)))
			if captureReasoning ||
				((item.Type == "web_search_call" || item.Type == "x_search_call" ||
					item.Type == "code_interpreter_call" || isHostedCustomCall) && item.ID != "") {
				// Later snapshots replace earlier ones for the same output slot.
				// Compatible gateways may strip the ID only from response.completed. If
				// that terminal copy is otherwise identical, retain the earlier ID-bearing
				// representation so stateless replay remains maximally compatible.
				if previous, exists := opaqueItems[index]; exists {
					if !captureReasoning || b.profile.isGateway() {
						opaqueItems[index] = mergeReplaySnapshots(previous, raw)
						return item, nil
					}
					var previousIdentity, currentIdentity struct {
						ID               string `json:"id"`
						Type             string `json:"type"`
						EncryptedContent string `json:"encrypted_content"`
					}
					if json.Unmarshal(previous, &previousIdentity) == nil &&
						json.Unmarshal(raw, &currentIdentity) == nil &&
						currentIdentity.ID == "" && previousIdentity.ID != "" &&
						currentIdentity.Type == previousIdentity.Type &&
						currentIdentity.EncryptedContent == previousIdentity.EncryptedContent {
						return item, nil
					}
				}
				opaqueItems[index] = append(json.RawMessage(nil), raw...)
			}
			return item, nil
		}
		closeThinking := func(rawType string) bool {
			if !thinkingStarted {
				return true
			}
			thinkingStarted = false
			thinkingOutputIndex = -1
			if rawType == "" {
				rawType = thinkingEndRawType
			}
			return yield(tukamodel.StreamEvent{Type: tukamodel.EventThinkingEnd, RawType: rawType}, nil)
		}
		closeText := func(rawType string) bool {
			if !textStarted {
				return true
			}
			textStarted = false
			textOutputIndex = -1
			if rawType == "" {
				rawType = textEndRawType
			}
			return yield(tukamodel.StreamEvent{Type: tukamodel.EventTextEnd, RawType: rawType}, nil)
		}
		// A gateway may deliver both text and a summary for one reasoning
		// item, then repeat the same summary in several terminal snapshots.
		displayed := make(map[int]*gatewayThought)
		emitThinking := func(index int, id, rawType, text string, summaryIndex int64) bool {
			if b.profile.isGateway() {
				if displayed[index] == nil {
					displayed[index] = &gatewayThought{}
				}
				text = displayed[index].delta(rawType, summaryIndex, text)
				if text == "" {
					return true
				}
			}
			if !closeText("") || (thinkingStarted && thinkingOutputIndex != index && !closeThinking("")) {
				return false
			}
			thinkingEndRawType = "response.reasoning_summary_text.done"
			if rawType == "response.reasoning_text.delta" {
				thinkingEndRawType = "response.reasoning_text.done"
			}
			if !thinkingStarted {
				thinkingStarted = true
				thinkingOutputIndex = index
				if !yield(tukamodel.StreamEvent{Type: tukamodel.EventThinkingStart, ItemID: id, Index: index, RawType: rawType}, nil) {
					return false
				}
			}
			return text == "" || yield(tukamodel.StreamEvent{Type: tukamodel.EventThinkingDelta, ItemID: id, Index: index, Delta: text, RawType: rawType}, nil)
		}
		finishReasoning := func(index int, item responses.ResponseOutputItemUnion) bool {
			// Only summary text is displayable from a snapshot. Keep content,
			// encrypted_content and all signature fields in the replay path.
			if b.profile.isGateway() {
				for i, part := range item.Summary {
					if (part.Type == "" || part.Type == "summary_text") && !emitThinking(index, item.ID, "response.reasoning_summary_text.done", part.Text, int64(i)) {
						return false
					}
				}
			}
			return !thinkingStarted || thinkingOutputIndex != index || closeThinking("")
		}
		// Some Responses endpoints send the text only in the completed item.
		// Fill it in once, even when both item.done and response.completed arrive.
		finishMessage := func(index int, item responses.ResponseOutputItemUnion, rawType string) bool {
			if !b.profile.OrderedReplay || item.Type != "message" {
				return true
			}
			msg := messageAt(index)
			if msg.text.Len() > 0 {
				if !doubao || strings.TrimSpace(msg.text.String()) != "" {
					return true
				}
				// A whitespace delta must not hide an answer present only in a done snapshot.
				msg.text.Reset()
			}
			for _, part := range item.Content {
				switch part.Type {
				case "output_text":
					msg.text.WriteString(part.Text)
				case "refusal":
					msg.text.WriteString(part.Refusal)
				}
			}
			if rawType == "response.completed" && len(msg.done) > 0 && strings.TrimSpace(msg.text.String()) == "" {
				msg.text.Reset()
				for _, partIndex := range slices.Sorted(maps.Keys(msg.done)) {
					msg.text.WriteString(msg.done[partIndex])
				}
			}
			if msg.text.Len() == 0 {
				return true
			}
			return closeThinking("") && closeText("") &&
				yield(tukamodel.StreamEvent{Type: tukamodel.EventTextStart, ItemID: item.ID, Index: index, RawType: rawType}, nil) &&
				yield(tukamodel.StreamEvent{Type: tukamodel.EventTextDelta, ItemID: item.ID, Index: index, Delta: msg.text.String(), RawType: rawType}, nil) &&
				yield(tukamodel.StreamEvent{Type: tukamodel.EventTextEnd, ItemID: item.ID, Index: index, RawType: rawType}, nil)
		}
		emitHostedStatus := func(index int, name, callID, status, rawType string) bool {
			ranHostedTool = true
			key := name + "\x00" + callID
			isNew := !seenHostedTools[key]
			seenHostedTools[key] = true
			if isNew {
				if !closeThinking("") || !closeText("") {
					return false
				}
			}
			return yield(tukamodel.StreamEvent{
				Type: tukamodel.EventHostedToolStatus, ItemID: callID, Index: index,
				HostedTool: &tukamodel.HostedToolStatus{
					Name: name, CallID: callID, Status: status,
				},
				RawType: rawType,
			}, nil)
		}
		ensureTool := func(index int, itemID, rawType string) (*toolAccumulator, bool) {
			acc := tools[index]
			if acc == nil {
				acc = &toolAccumulator{}
				tools[index] = acc
			}
			if !acc.start {
				if !closeThinking("") || !closeText("") {
					return nil, false
				}
				acc.start = true
				if !yield(tukamodel.StreamEvent{
					Type: tukamodel.EventToolCallStart, ItemID: itemID, Index: index, RawType: rawType,
				}, nil) {
					return nil, false
				}
			}
			return acc, true
		}
		emitHostedCustomStatus := func(index int, itemID, name, status, rawType string) bool {
			if status == "" {
				status = "in_progress"
			}
			return emitHostedStatus(index, name, itemID, status, rawType)
		}
		finishTool := func(index int, item responses.ResponseOutputItemUnion, rawType string) bool {
			resolvedIndex, resolvedID := resolveOutputItem(index, item.ID)
			index = resolvedIndex
			if resolvedID != "" {
				item.ID = resolvedID
			}
			acc, ok := ensureTool(index, item.ID, rawType)
			if !ok {
				return false
			}
			// The terminal snapshot may add a signature after item.done.
			if b.profile.isGateway() {
				acc.observeSignatures(item)
			}
			if acc.ended {
				return true
			}
			if item.CallID != "" {
				acc.id = item.CallID
			}
			if item.Name != "" {
				acc.name = item.Name
			}
			if item.Arguments.OfString != "" {
				acc.args.Reset()
				acc.args.WriteString(item.Arguments.OfString)
			}
			arguments := json.RawMessage(acc.args.String())
			if isPatchCall(item) || acc.customPatch {
				patch := acc.args.String()
				if item.Input != "" {
					patch = item.Input
				}
				arguments, _ = json.Marshal(codexApplyPatchArgs{Patch: &patch})
			}
			if acc.id == "" || acc.name == "" || !json.Valid(arguments) {
				fail(contracts.ErrProviderProtocol, "invalid streamed "+provider+" function call", nil)
				return false
			}
			acc.ended = true
			if _, duplicate := completedTools[acc.id]; duplicate {
				// Some compatible endpoints report the same completed call under a
				// different output index, occasionally with inconsistent duplicate
				// content. Keep the first usable call and never execute an ID twice.
				return yield(tukamodel.StreamEvent{
					Type: tukamodel.EventProtocolAnomaly,
					Anomaly: &tukamodel.ProtocolAnomaly{
						Code: tukamodel.ProtocolAnomalyDuplicateFunctionCallID,
					},
					RawType: rawType,
				}, nil)
			}
			completedTools[acc.id] = index
			return yield(tukamodel.StreamEvent{
				Type: tukamodel.EventToolCallEnd, Index: index, ItemID: item.ID,
				ToolCall: &tukamodel.ToolCall{ID: acc.id, Name: acc.name, Arguments: arguments},
				RawType:  "response.output_item.done",
			}, nil)
		}
		finalize := func(resp responses.Response, eventType string) bool {
			if !start(resp) {
				return false
			}
			for index, output := range resp.Output {
				if output.Status != "" && output.Status != "completed" {
					ambiguous = true
				}
				// A terminal snapshot can omit hosted items, shifting array
				// positions relative to the streamed output_index values.
				if original, ok := outputIndexes[output.ID]; ok {
					index = original
				} else if b.profile.isGateway() && output.Type == "function_call" && output.ID == "" {
					if original, ok := completedTools[output.CallID]; ok {
						index = original
					}
				}
				resolvedIndex, resolvedID := resolveOutputItem(index, output.ID)
				if resolvedID != "" {
					output.ID = resolvedID
				}
				item, err := captureItem(resolvedIndex, output)
				if err != nil {
					fail(contracts.ErrProviderProtocol, "decode "+provider+" response output item", err)
					return false
				}
				if item.Type == "reasoning" && b.profile.isGateway() && !finishReasoning(resolvedIndex, item) {
					return false
				}
				if !finishMessage(resolvedIndex, item, eventType) {
					return false
				}
				completePatch := isPatchCall(item) && eventType == "response.completed" && item.Status != "incomplete"
				if (item.Type == "function_call" || completePatch) && !finishTool(resolvedIndex, item, eventType) {
					return false
				}
			}
			if field, ok := resp.JSON.ExtraFields["citations"]; ok {
				var urls []string
				if json.Unmarshal([]byte(field.Raw()), &urls) == nil {
					for _, u := range urls {
						sources.Add(u, "")
					}
				}
			}
			normalizedCitations, invalidCitations := citations.normalized(resp)
			for range invalidCitations {
				if !yield(tukamodel.StreamEvent{
					Type: tukamodel.EventProtocolAnomaly,
					Anomaly: &tukamodel.ProtocolAnomaly{
						Code: tukamodel.ProtocolAnomalyInvalidCitation,
					},
					RawType: "response.completed",
				}, nil) {
					return false
				}
			}
			if !closeThinking("") {
				return false
			}
			if !closeText("") {
				return false
			}
			if resp.JSON.Usage.Valid() {
				uncached := resp.Usage.InputTokens - resp.Usage.InputTokensDetails.CachedTokens
				if uncached < 0 {
					uncached = 0
				}
				usage := contracts.TokenUsage{
					InputTokens: resp.Usage.InputTokens, InputUncachedTokens: uncached,
					OutputTokens: resp.Usage.OutputTokens, TotalTokens: resp.Usage.TotalTokens,
					ReasoningTokens:  resp.Usage.OutputTokensDetails.ReasoningTokens,
					CacheReadTokens:  resp.Usage.InputTokensDetails.CachedTokens,
					CacheWriteTokens: resp.Usage.InputTokensDetails.CacheWriteTokens,
				}.Normalized()
				usageEvent := tukamodel.StreamEvent{Type: tukamodel.EventUsage, Usage: &usage, RawType: "response.completed"}
				samePrompt := true
				if b.profile.ID == "grok" {
					input, output, ok := grokContextWindow(resp.Usage)
					usageEvent.ContextWindowTokens = input + output
					samePrompt = ok && input == usage.InputTokens && output == usage.OutputTokens
				}
				if allowInitialCount && !ranHostedTool && eventType == "response.completed" && resp.Status == responses.ResponseStatusCompleted &&
					(resp.Truncation == "" || resp.Truncation == responses.ResponseTruncationDisabled) && resp.JSON.Output.Valid() &&
					resp.ToolUsage.WebSearch.NumRequests == 0 && resp.ToolUsage.ImageGen.TotalTokens == 0 && samePrompt {
					usageEvent.InitialInputTokens = usage.InputTokens
				}
				if !yield(usageEvent, nil) {
					return false
				}
			}
			reason := "stop"
			if len(tools) > 0 {
				reason = "tool_call"
			}
			switch resp.IncompleteDetails.Reason {
			case "max_output_tokens":
				reason = "max_output_tokens"
			case "content_filter":
				reason = "content_filter"
			case "":
			default:
				reason = "other"
			}
			canContinue := b.profile.ThirdParty && !ambiguous && ctx.Err() == nil && eventType == "response.completed" &&
				reason == "stop" && resp.Status == responses.ResponseStatusCompleted &&
				!resp.JSON.Error.Valid() && !resp.JSON.IncompleteDetails.Valid()
			empty := canContinue && !ranHostedTool && len(sources) == 0 &&
				resp.ToolUsage.WebSearch.NumRequests == 0 && resp.ToolUsage.ImageGen.TotalTokens == 0
			var continuation json.RawMessage
			if doubao && canContinue {
				continuation = doubaoContinuation(resp, outputIndexes, messages)
			}
			terminal = true
			if b.profile.OrderedReplay || len(completedTools) > 1 {
				for callID, index := range completedTools {
					marker := map[string]any{"type": "function_call", "call_id": callID}
					maps.Copy(marker, tools[index].signatures)
					opaqueItems[index], _ = json.Marshal(marker)
				}
			}
			for index, msg := range messages {
				if msg.text.Len() == 0 {
					if len(msg.done) > 0 {
						empty = false // A done frame carried text absent from the terminal snapshot.
					}
					continue
				}
				opaqueItems[index], _ = json.Marshal(assistantMessage(msg.text.String(), outputItems[index], msg.phase))
			}
			opaque := make([]json.RawMessage, 0, len(opaqueItems))
			for _, index := range slices.Sorted(maps.Keys(opaqueItems)) {
				opaque = append(opaque, opaqueItems[index])
			}
			if b.cfg.EnablePromptCacheDiagnostics && b.profile.SupportsPromptCacheDiagnostics && promptCacheKey != "" && resp.ID != "" {
				b.recordResponseID(promptCacheKey, resp.ID)
			}
			var cacheDiagnostics *tukamodel.PromptCacheDiagnostics
			if resp.JSON.PromptCacheDiagnostics.Valid() {
				cacheDiagnostics = extractPromptCacheDiagnostics(resp.PromptCacheDiagnostics)
				if cacheDiagnostics != nil {
					logArgs := []any{
						"model", string(resp.Model),
						"response_id", resp.ID,
						"comparison_response_id", comparisonResponseID,
						"diagnostic_type", cacheDiagnostics.Type,
						"input_tokens", resp.Usage.InputTokens,
						"cached_tokens", resp.Usage.InputTokensDetails.CachedTokens,
					}
					if cacheDiagnostics.Type == "cache_miss" {
						logArgs = append(logArgs,
							"reason", cacheDiagnostics.Reason,
							"cache_missed_tokens", cacheDiagnostics.CacheMissedTokens,
							"comparison_reusable_tokens", cacheDiagnostics.ComparisonReusableTokens,
						)
						b.cfg.Logger.WarnContext(ctx, provider+" prompt cache miss", logArgs...)
					} else {
						b.cfg.Logger.InfoContext(ctx, provider+" prompt cache diagnostics", logArgs...)
					}
				}
			}
			return yield(tukamodel.StreamEvent{
				Type: tukamodel.EventResponseDone, ResponseID: resp.ID, Model: string(resp.Model),
				SearchContinuation: continuation,
				EmptyContinuation:  empty && len(opaque) == 0,
				ModelVersion:       string(resp.Model),
				Finish:             &tukamodel.Finish{Reason: reason}, Citations: normalizedCitations, SearchSources: sources,
				PromptCacheDiagnostics: cacheDiagnostics,
				CompatibilityNotices:   slices.Clone(compatibilityNotices),
				OpaqueItems:            opaque, RawType: "response.completed",
			}, nil)
		}

		for event, decodeErr := range sse.Decode(ctx, response.Body, b.cfg.MaxEventBytes) {
			if decodeErr != nil {
				if ctx.Err() != nil {
					yield(tukamodel.StreamEvent{}, contracts.ContextError(provider+" stream", ctx.Err()))
				} else if errors.Is(decodeErr, context.DeadlineExceeded) {
					b.cfg.Logger.WarnContext(ctx, provider+" event stream timed out",
						"error", decodeErr,
						"model", b.cfg.Model,
					)
					yield(tukamodel.StreamEvent{}, &contracts.Error{
						Code: contracts.ErrTimeout, Message: provider + " event stream timed out", Cause: decodeErr, Retryable: true,
					})
				} else if errors.Is(decodeErr, context.Canceled) {
					yield(tukamodel.StreamEvent{}, contracts.ContextError(provider+" stream", context.Canceled))
				} else if errors.Is(decodeErr, sse.ErrEventTooLarge) || errors.Is(decodeErr, errResponseTooLarge) {
					fail(contracts.ErrOutputLimit, provider+" response exceeded configured limit", decodeErr)
				} else if errors.Is(decodeErr, sse.ErrInvalidUTF8) {
					fail(contracts.ErrProviderProtocol, "decode "+provider+" event stream", decodeErr)
				} else {
					b.cfg.Logger.WarnContext(ctx, provider+" event stream interrupted",
						"error", decodeErr,
						"model", b.cfg.Model,
					)
					yield(tukamodel.StreamEvent{}, &contracts.Error{
						Code: contracts.ErrUnavailable, Message: provider + " event stream interrupted", Cause: decodeErr, Retryable: true,
					})
				}
				return
			}
			data := strings.TrimSpace(string(event.Data))
			if data == "" {
				continue
			}
			if data == "[DONE]" {
				if terminal {
					return
				}
				fail(contracts.ErrProviderProtocol, provider+" stream ended before a terminal response event", nil)
				return
			}
			var payload responses.ResponseStreamEventUnion
			if err := json.Unmarshal(event.Data, &payload); err != nil {
				b.logger().ErrorContext(ctx, "decode "+provider+" stream event failed",
					"provider", b.profile.ID,
					"base_url", b.cfg.BaseURL,
					"sse_event", logField(event.Type),
					"payload_snippet", logField(sanitize(event.Data, secret)),
					"error", err,
					"model", b.cfg.Model,
				)
				if b.profile.ThirdParty {
					fail(contracts.ErrProviderProtocol, "invalid Responses stream event", nil)
					return
				}
				fail(contracts.ErrProviderProtocol, "decode "+provider+" stream event", err)
				return
			}
			if payload.Type == "" {
				payload.Type = event.Type
			} else if event.Type != "" && event.Type != payload.Type {
				fail(contracts.ErrProviderProtocol, provider+" SSE event type disagrees with payload type", nil)
				return
			}
			index := int(payload.OutputIndex)
			if payload.OutputIndex < 0 || int64(index) != payload.OutputIndex {
				fail(contracts.ErrProviderProtocol, provider+" output index is out of range", nil)
				return
			}
			if len(catalogCalls) > 0 {
				if payload.Type == "response.output_item.done" {
					if name := catalogCalls[payload.Item.Type]; name != "" {
						index, payload.Item.ID = resolveOutputItem(index, payload.Item.ID)
						if !emitHostedStatus(index, name, payload.Item.ID, cmp.Or(payload.Item.Status, "completed"), payload.Type) {
							return
						}
						continue
					}
				}
				if event, ok := strings.CutPrefix(payload.Type, "response."); ok {
					call, status, _ := strings.Cut(event, ".")
					if name := catalogCalls[call]; name != "" {
						index, payload.ItemID = resolveOutputItem(index, payload.ItemID)
						if !emitHostedStatus(index, name, payload.ItemID, status, payload.Type) {
							return
						}
						continue
					}
					if call == "code_interpreter_call_code" && catalogCalls["code_interpreter_call"] != "" {
						continue
					}
				}
			}
			switch payload.Type {
			case "response.created":
				if started {
					fail(contracts.ErrProviderProtocol, provider+" emitted duplicate response.created", nil)
					return
				}
				if !start(payload.Response) {
					return
				}
			case "keepalive":
				// Some OpenAI-compatible gateways inject JSON keepalive events
				// while waiting for model output. They carry no response state and
				// are not part of the official Responses event schema.
				continue
			case "response.refusal.done":
				ambiguous = true
			case "response.output_text.done", "response.content_part.done":
				// Only fall back to done text after the complete message arrives:
				// eagerly emitting one part could suppress a later multi-part answer.
				if b.profile.ThirdParty {
					ambiguous = ambiguous || payload.Part.Type == "refusal" || payload.ContentIndex < 0
					text := cmp.Or(payload.Text, payload.Part.Text)
					if strings.TrimSpace(text) != "" {
						index, _ = resolveOutputItem(index, payload.ItemID)
						msg := messageAt(index)
						if !doubao && msg.text.Len() > 0 {
							continue
						}
						if msg.done == nil {
							msg.done = make(map[int64]string)
						}
						msg.done[payload.ContentIndex] = text
					}
				}
			case "response.content_part.added":
				ambiguous = ambiguous || payload.Part.Type == "refusal"
			case "response.queued", "response.in_progress",
				"response.reasoning_summary_part.added", "response.reasoning_text.done":
				// Lifecycle events and raw reasoning snapshots are not display inputs.
			case "response.reasoning_summary_part.done", "response.reasoning_summary_text.done":
				if !b.profile.isGateway() {
					continue
				}
				text := payload.Text
				if payload.Type == "response.reasoning_summary_part.done" {
					if payload.Part.Type != "" && payload.Part.Type != "summary_text" {
						continue
					}
					text = payload.Part.Text
				}
				index, payload.ItemID = resolveOutputItem(index, payload.ItemID)
				if !emitThinking(index, payload.ItemID, payload.Type, text, payload.SummaryIndex) {
					return
				}
			case "response.web_search_call.in_progress", "response.web_search_call.searching", "response.web_search_call.completed":
				index, payload.ItemID = resolveOutputItem(index, payload.ItemID)
				status := strings.TrimPrefix(payload.Type, "response.web_search_call.")
				if !emitHostedStatus(index, "web_search", payload.ItemID, status, payload.Type) {
					return
				}
			case "response.x_search_call.in_progress", "response.x_search_call.searching", "response.x_search_call.completed":
				if !b.profile.SupportsXSearch {
					fail(contracts.ErrUnsupportedCapability, provider+" emitted an unsupported x_search lifecycle event", nil)
					return
				}
				index, payload.ItemID = resolveOutputItem(index, payload.ItemID)
				status := strings.TrimPrefix(payload.Type, "response.x_search_call.")
				if !emitHostedStatus(index, "x_search", payload.ItemID, status, payload.Type) {
					return
				}
			case "response.code_interpreter_call.in_progress", "response.code_interpreter_call.interpreting", "response.code_interpreter_call.completed":
				if !b.profile.SupportsCodeInterpreter {
					fail(contracts.ErrUnsupportedCapability, provider+" emitted an unsupported code interpreter lifecycle event", nil)
					return
				}
				index, payload.ItemID = resolveOutputItem(index, payload.ItemID)
				status := strings.TrimPrefix(payload.Type, "response.code_interpreter_call.")
				if !emitHostedStatus(index, "code_interpreter", payload.ItemID, status, payload.Type) {
					return
				}
			case "response.code_interpreter_call_code.delta", "response.code_interpreter_call_code.done":
				if !b.profile.SupportsCodeInterpreter {
					fail(contracts.ErrUnsupportedCapability, provider+" emitted unsupported code interpreter content", nil)
					return
				}
				// Code remains provider-private; clients receive only lifecycle status.
				_, payload.ItemID = resolveOutputItem(index, payload.ItemID)
			case "response.reasoning_summary_text.delta", "response.reasoning_text.delta":
				if payload.Type == "response.reasoning_text.delta" && !b.profile.ExposeReasoningText {
					continue
				}
				index, payload.ItemID = resolveOutputItem(index, payload.ItemID)
				if !emitThinking(index, payload.ItemID, payload.Type, payload.Delta, payload.SummaryIndex) {
					return
				}
			case "response.output_text.delta", "response.refusal.delta":
				ambiguous = ambiguous || payload.Type == "response.refusal.delta"
				index, payload.ItemID = resolveOutputItem(index, payload.ItemID)
				contentIndex := int(payload.ContentIndex)
				if payload.ContentIndex < 0 || int64(contentIndex) != payload.ContentIndex {
					fail(contracts.ErrProviderProtocol, provider+" content index is out of range", nil)
					return
				}
				if b.profile.OrderedReplay {
					messageAt(index).text.WriteString(payload.Delta)
				}
				citations.observeText(responseContentLocation{outputIndex: index, contentIndex: contentIndex}, payload.Delta)
				if !closeThinking("") {
					return
				}
				if textStarted && textOutputIndex != index {
					if !closeText("") {
						return
					}
				}
				if payload.Type == "response.refusal.delta" {
					textEndRawType = "response.refusal.done"
				} else {
					textEndRawType = "response.output_text.done"
				}
				if !textStarted {
					textStarted = true
					textOutputIndex = index
					if !yield(tukamodel.StreamEvent{Type: tukamodel.EventTextStart, ItemID: payload.ItemID, Index: index, RawType: payload.Type}, nil) {
						return
					}
				}
				if payload.Delta != "" && !yield(tukamodel.StreamEvent{Type: tukamodel.EventTextDelta, ItemID: payload.ItemID, Index: index, Delta: payload.Delta, RawType: payload.Type}, nil) {
					return
				}
			case "response.output_text.annotation.added":
				index, payload.ItemID = resolveOutputItem(index, payload.ItemID)
				contentIndex := int(payload.ContentIndex)
				if payload.ContentIndex < 0 || int64(contentIndex) != payload.ContentIndex {
					fail(contracts.ErrProviderProtocol, provider+" citation content index is out of range", nil)
					return
				}
				if citations.addStream(
					responseContentLocation{outputIndex: index, contentIndex: contentIndex},
					payload.AnnotationIndex,
					payload.Annotation,
				) {
					if !yield(tukamodel.StreamEvent{
						Type: tukamodel.EventProtocolAnomaly,
						Anomaly: &tukamodel.ProtocolAnomaly{
							Code: tukamodel.ProtocolAnomalyInvalidCitation,
						},
						RawType: payload.Type,
					}, nil) {
						return
					}
				}
			case "response.output_item.added":
				index, payload.Item.ID = resolveOutputItem(index, payload.Item.ID)
				item, err := captureItem(index, payload.Item)
				if err != nil {
					fail(contracts.ErrProviderProtocol, "decode added "+provider+" output item", err)
					return
				}
				if item.Type == "function_call" || isPatchCall(item) {
					acc, ok := ensureTool(index, item.ID, payload.Type)
					if !ok {
						return
					}
					if b.profile.isGateway() {
						acc.observeSignatures(item)
					}
					if item.CallID != "" {
						acc.id = item.CallID
					}
					if item.Name != "" {
						acc.name = item.Name
					}
					acc.customPatch = isPatchCall(item)
					if acc.args.Len() == 0 {
						if acc.customPatch {
							acc.args.WriteString(item.Input)
						} else {
							acc.args.WriteString(item.Arguments.OfString)
						}
					}
				} else if item.Type == "custom_tool_call" {
					name, ok := hostedCustomToolName(item.Name, item.CallID)
					if !b.profile.SupportsXSearch || !ok {
						fail(contracts.ErrUnsupportedCapability, fmt.Sprintf("unsupported %s custom tool call %q", provider, item.Name), nil)
						return
					}
					hostedCustomItems[index] = hostedCustomTool{name: name}
					if !emitHostedCustomStatus(index, item.ID, name, item.Status, payload.Type) {
						return
					}
				}
			case "response.custom_tool_call_input.delta":
				index, payload.ItemID = resolveOutputItem(index, payload.ItemID)
				if acc := tools[index]; acc != nil && acc.customPatch {
					acc.args.WriteString(payload.Delta)
					continue
				}
				if _, exists := hostedCustomItems[index]; !exists {
					fail(contracts.ErrProviderProtocol, provider+" emitted custom tool input without a hosted tool item", nil)
					return
				}
			case "response.custom_tool_call_input.done":
				index, payload.ItemID = resolveOutputItem(index, payload.ItemID)
				if acc := tools[index]; acc != nil && acc.customPatch {
					acc.args.Reset()
					acc.args.WriteString(payload.Input)
					continue
				}
				custom, exists := hostedCustomItems[index]
				if !exists {
					fail(contracts.ErrProviderProtocol, provider+" emitted completed custom tool input without a hosted tool item", nil)
					return
				}
				if !emitHostedCustomStatus(index, payload.ItemID, custom.name, "searching", payload.Type) {
					return
				}
			case "response.function_call_arguments.delta":
				index, payload.ItemID = resolveOutputItem(index, payload.ItemID)
				acc, ok := ensureTool(index, payload.ItemID, payload.Type)
				if !ok {
					return
				}
				acc.args.WriteString(payload.Delta)
				if payload.Delta != "" && !yield(tukamodel.StreamEvent{Type: tukamodel.EventToolCallDelta, ItemID: payload.ItemID, Index: index, Delta: payload.Delta, RawType: payload.Type}, nil) {
					return
				}
			case "response.function_call_arguments.done":
				index, payload.ItemID = resolveOutputItem(index, payload.ItemID)
				acc, ok := ensureTool(index, payload.ItemID, payload.Type)
				if !ok {
					return
				}
				if payload.Arguments != "" {
					acc.args.Reset()
					acc.args.WriteString(payload.Arguments)
				}
			case "response.output_item.done":
				index, payload.Item.ID = resolveOutputItem(index, payload.Item.ID)
				item, err := captureItem(index, payload.Item)
				if err != nil {
					fail(contracts.ErrProviderProtocol, "decode completed "+provider+" output item", err)
					return
				}
				switch item.Type {
				case "message":
					if !finishMessage(index, item, payload.Type) {
						return
					}
					if textStarted && textOutputIndex == index {
						if !closeText("") {
							return
						}
					}
				case "reasoning":
					if !finishReasoning(index, item) {
						return
					}
				case "web_search_call":
				case "x_search_call":
					if !b.profile.SupportsXSearch {
						fail(contracts.ErrUnsupportedCapability, provider+" emitted an unsupported x_search output item", nil)
						return
					}
				case "custom_tool_call":
					if isPatchCall(item) {
						if item.Status != "incomplete" && !finishTool(index, item, payload.Type) {
							return
						}
						break
					}
					name, ok := hostedCustomToolName(item.Name, item.CallID)
					if !b.profile.SupportsXSearch || !ok {
						fail(contracts.ErrUnsupportedCapability, fmt.Sprintf("unsupported %s custom tool call %q", provider, item.Name), nil)
						return
					}
					hostedCustomItems[index] = hostedCustomTool{name: name}
					if !emitHostedCustomStatus(index, item.ID, name, item.Status, payload.Type) {
						return
					}
				case "code_interpreter_call":
					if !b.profile.SupportsCodeInterpreter {
						fail(contracts.ErrUnsupportedCapability, provider+" emitted an unsupported code interpreter output item", nil)
						return
					}
				case "compaction":
					// Ignore legacy output from compatible gateways.
				case "function_call":
					if !finishTool(index, item, payload.Type) {
						return
					}
				default:
					fail(contracts.ErrUnsupportedCapability, fmt.Sprintf("unsupported %s output item type %q", provider, item.Type), nil)
					return
				}
			case "response.completed", "response.incomplete":
				if !finalize(payload.Response, payload.Type) {
					return
				}
				return
			case "response.failed":
				errorCode := sanitize([]byte(string(payload.Response.Error.Code)), secret)
				errorMessage := sanitize([]byte(payload.Response.Error.Message), secret)
				b.logger().ErrorContext(ctx, provider+" response failed",
					"provider", b.profile.ID,
					"base_url", b.cfg.BaseURL,
					"error_code", logField(errorCode),
					"error_message", logField(errorMessage),
					"model", b.cfg.Model,
				)
				if b.profile.ThirdParty {
					failProvider(classifyEventCode(payload.Response.Error), provider+" response failed")
					return
				}
				message := provider + " response failed"
				if errorMessage != "" {
					message += ": " + errorMessage
				} else {
					message += ": provider omitted error details"
				}
				if siwcCode, siwcMsg, siwcRetryable, matched := classifySIWCErrorCode(string(payload.Response.Error.Code)); matched {
					yield(tukamodel.StreamEvent{}, &contracts.Error{
						Code:      siwcCode,
						Message:   siwcMsg,
						Retryable: siwcRetryable,
						Details:   map[string]any{contracts.ErrorDetailUserMessage: siwcMsg},
					})
					return
				}
				failProvider(classifyEventCode(payload.Response.Error), message)
				return
			case "error":
				code, detail := streamErrorDetails(event.Data, payload.Code, payload.Message)
				safeCode := sanitize([]byte(code), secret)
				safeDetail := sanitize([]byte(detail), secret)
				b.logger().ErrorContext(ctx, provider+" stream reported an error",
					"provider", b.profile.ID,
					"base_url", b.cfg.BaseURL,
					"error_code", logField(safeCode),
					"error_message", logField(safeDetail),
					"payload_snippet", logField(sanitize(event.Data, secret)),
					"model", b.cfg.Model,
				)
				if b.profile.ThirdParty {
					failProvider(classifyErrorCode(code), provider+" stream error")
					return
				}
				message := provider + " stream error"
				if safeCode != "" {
					message += " (" + safeCode + ")"
				}
				if safeDetail != "" {
					message += ": " + safeDetail
				} else {
					message += ": provider omitted error details"
				}
				if siwcCode, siwcMsg, siwcRetryable, matched := classifySIWCErrorCode(code); matched {
					yield(tukamodel.StreamEvent{}, &contracts.Error{
						Code:      siwcCode,
						Message:   siwcMsg,
						Retryable: siwcRetryable,
						Details:   map[string]any{contracts.ErrorDetailUserMessage: siwcMsg},
					})
					return
				}
				failProvider(classifyErrorCode(code), message)
				return
			default:
				// The event may represent a provider-side action we don't know
				// how to account for. Continue streaming, but don't calibrate.
				ranHostedTool = true
				// Responses event types evolve over time, and compatible gateways
				// may add their own informational events. A valid but unsupported
				// event must not interrupt text/tool events that follow it.
				b.cfg.Logger.WarnContext(ctx, "unsupported "+provider+" stream event ignored",
					"event_type", payload.Type,
					"model", b.cfg.Model,
				)
			}
		}

		if terminal {
			return
		}
		if ctx.Err() != nil {
			yield(tukamodel.StreamEvent{}, contracts.ContextError(provider+" stream", ctx.Err()))
			return
		}
		b.cfg.Logger.WarnContext(ctx, provider+" stream ended before a terminal response event",
			"started", started,
			"text_started", textStarted,
			"thinking_started", thinkingStarted,
			"model", b.cfg.Model,
		)
		yield(tukamodel.StreamEvent{}, &contracts.Error{
			Code:      contracts.ErrProviderProtocol,
			Message:   provider + " stream ended before a terminal response event",
			Retryable: true,
		})
	}
}

func streamErrorDetails(raw []byte, code, message string) (string, string) {
	code = strings.TrimSpace(code)
	message = strings.TrimSpace(message)
	if code != "" && message != "" {
		return code, message
	}

	// OpenAI's Responses schema puts code/message at the event top level.
	// Compatible gateways sometimes reuse the generic OpenAI error envelope
	// instead: {"error":{"type":"upstream_error","message":"..."}}.
	// Accept both so transport failures retain their actionable detail.
	var envelope struct {
		Error json.RawMessage `json:"error"`
	}
	if json.Unmarshal(raw, &envelope) != nil || len(envelope.Error) == 0 {
		return code, message
	}
	var nested struct {
		Code    string `json:"code"`
		Type    string `json:"type"`
		Message string `json:"message"`
	}
	if json.Unmarshal(envelope.Error, &nested) == nil {
		if code == "" {
			code = strings.TrimSpace(nested.Code)
			if code == "" {
				code = strings.TrimSpace(nested.Type)
			}
		}
		if message == "" {
			message = strings.TrimSpace(nested.Message)
		}
	}
	if message == "" {
		var plain string
		if json.Unmarshal(envelope.Error, &plain) == nil {
			message = strings.TrimSpace(plain)
		}
	}
	return code, message
}

func logField(value string) string {
	if strings.TrimSpace(value) == "" {
		return "(missing)"
	}
	return value
}

func classifyEventCode(providerError responses.ResponseError) contracts.ErrorCode {
	if providerError.Code == "" {
		return contracts.ErrUnavailable
	}
	return classifyErrorCode(string(providerError.Code))
}

func classifyErrorCode(code string) contracts.ErrorCode {
	lower := strings.ToLower(code)
	switch {
	case strings.Contains(lower, "rate_limit"):
		return contracts.ErrRateLimited
	case strings.Contains(lower, "auth") || strings.Contains(lower, "api_key"):
		return contracts.ErrAuthRequired
	case strings.Contains(lower, "permission"):
		return contracts.ErrPermissionDenied
	case isContextOverflowMessage(lower, ""):
		return contracts.ErrBudgetExceeded
	case strings.Contains(lower, "invalid"):
		return contracts.ErrInvalidArgument
	default:
		return contracts.ErrUnavailable
	}
}

func isContextOverflowMessage(code, message string) bool {
	haystack := strings.ToLower(code + " " + message)
	for _, needle := range []string{
		"context_length", "context length", "maximum context",
		"too many tokens", "prompt is too long", "token limit",
		"max context", "context window",
	} {
		if strings.Contains(haystack, needle) {
			return true
		}
	}
	return false
}

func (b *Backend) comparisonResponseID(req tukamodel.Request) string {
	if !b.profile.SupportsPromptCacheDiagnostics {
		return ""
	}
	if explicit := strings.TrimSpace(req.PromptCacheComparisonResponseID); explicit != "" {
		return explicit
	}
	if !b.cfg.EnablePromptCacheDiagnostics || req.PromptCacheKey == "" {
		return ""
	}
	b.cacheDiagMu.Lock()
	defer b.cacheDiagMu.Unlock()
	return b.lastResponseByCache[req.PromptCacheKey]
}

func (b *Backend) recordResponseID(cacheKey, responseID string) {
	if cacheKey == "" || responseID == "" {
		return
	}
	b.cacheDiagMu.Lock()
	defer b.cacheDiagMu.Unlock()
	if b.lastResponseByCache == nil {
		b.lastResponseByCache = make(map[string]string, 16)
	}
	if _, exists := b.lastResponseByCache[cacheKey]; !exists {
		if len(b.lastResponseOrder) >= maxTrackedCacheKeys {
			evict := b.lastResponseOrder[0]
			b.lastResponseOrder = b.lastResponseOrder[1:]
			delete(b.lastResponseByCache, evict)
		}
		b.lastResponseOrder = append(b.lastResponseOrder, cacheKey)
	}
	b.lastResponseByCache[cacheKey] = responseID
}

func extractPromptCacheDiagnostics(raw responses.ResponsePromptCacheDiagnosticsUnion) *tukamodel.PromptCacheDiagnostics {
	diagType := strings.TrimSpace(raw.Type)
	if diagType == "" {
		return nil
	}
	out := &tukamodel.PromptCacheDiagnostics{Type: diagType}
	if miss, ok := raw.AsAny().(responses.ResponsePromptCacheDiagnosticsCacheMiss); ok {
		out.Reason = strings.TrimSpace(miss.Reason)
		out.CacheMissedTokens = miss.CacheMissedTokens
		out.ComparisonReusableTokens = miss.ComparisonReusableTokens
	}
	return out
}

// Grok's gateway preserves this xAI extension even when it rewrites total_tokens.
func grokContextWindow(usage responses.ResponseUsage) (int64, int64, bool) {
	var raw struct {
		Context struct {
			Input  *int64 `json:"input_tokens"`
			Output *int64 `json:"output_tokens"`
		} `json:"context_details"`
	}
	if json.Unmarshal([]byte(usage.RawJSON()), &raw) != nil || raw.Context.Input == nil || raw.Context.Output == nil {
		return 0, 0, false
	}
	input, output := *raw.Context.Input, *raw.Context.Output
	if input < 0 || output < 0 || output > math.MaxInt64-input {
		return 0, 0, false
	}
	return input, output, true
}
