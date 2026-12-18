package harness

import (
	"context"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"time"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/contextcompact"
	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/hostenv"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"github.com/arloor/tuka/daemon/internal/model/contextusage"
	"github.com/arloor/tuka/daemon/internal/model/provider/deepseek"
	"github.com/arloor/tuka/daemon/internal/model/provider/gemini"
	"github.com/arloor/tuka/daemon/internal/model/provider/grok"
	"github.com/arloor/tuka/daemon/internal/model/provider/openairesponses"
	"github.com/arloor/tuka/daemon/internal/model/resilience"
	"github.com/arloor/tuka/daemon/internal/telemetry"
	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session/compaction"
)

type configuredModelStack struct {
	EnableApplyPatch     bool
	ModelName            string
	BaseURL              string
	APIKey               string
	LLM                  *adkbridge.Bridge
	CompactionLLM        adkmodel.LLM
	AuxiliaryLLM         adkmodel.LLM
	SearchLLM            adkmodel.LLM
	SubagentLLM          *adkbridge.Bridge
	WebSearchModel       string
	DeepSeekNativeSearch bool
	MaxOutputTokens      int32
	Compaction           *compaction.Config
	SubagentCompaction   *compaction.Config
}

func buildModelStack(
	ctx context.Context,
	modelCfg ModelConfig,
	modelClient *http.Client,
	tele *telemetry.Telemetry,
	logger *slog.Logger,
) (configuredModelStack, error) {
	modelName := modelCfg.Model
	maxOutputTokens := modelCfg.MaxOutputTokens
	if maxOutputTokens <= 0 {
		switch modelCfg.Provider {
		case ProviderGrok:
			maxOutputTokens = grok.DefaultMaxOutputTokens
		case ProviderGemini:
			maxOutputTokens = gemini.DefaultMaxOutputTokens
		default:
			maxOutputTokens = agentapp.DefaultMaxOutputTokens
		}
	}
	mainThinking := modelCfg.Thinking
	var backend tukamodel.LLMBackend
	var serverAddress string
	hardInputTokens := modelCfg.MaxInputTokens

	switch modelCfg.Provider {
	case ProviderOpenAI, ProviderOpenCodeGo, ProviderThirdPartyResponses:
		if modelCfg.Provider == ProviderOpenCodeGo {
			modelCfg.BaseURL = openairesponses.OpenCodeGoBaseURL
			if modelName == "" {
				modelName = openairesponses.OpenCodeGoModel
			}
		}
		apiKeyFn := modelCfg.APIKeyResolver
		if apiKeyFn == nil {
			staticKey := modelCfg.APIKey
			apiKeyFn = func(context.Context) (string, error) { return staticKey, nil }
		}
		openAICfg := openairesponses.Config{
			BaseURL: modelCfg.BaseURL, Model: modelName,
			MaxContextTokens: hardInputTokens, Logger: logger,
			APIKey:                       apiKeyFn,
			OnAuthRejected:               modelCfg.OnAuthRejected,
			HTTPClient:                   modelClient,
			MaxOutputTokens:              int64(maxOutputTokens),
			MediaReader:                  modelCfg.MediaReader,
			EnablePromptCacheDiagnostics: modelCfg.PromptCacheDiagnostics,
		}
		if modelCfg.Provider == ProviderOpenCodeGo {
			profile := openairesponses.OpenCodeGoProfile()
			openAICfg.Profile = &profile
		} else if modelCfg.Provider == ProviderThirdPartyResponses {
			if modelCfg.APIKey == "" || modelCfg.APIKeyResolver != nil || modelCfg.OpenAIOAuth {
				return configuredModelStack{}, fmt.Errorf("third party connection requires its own API key")
			}
			if mainThinking.Level == "" {
				mainThinking.Level = tukamodel.ThinkingAuto
			}
			profile := openairesponses.ThirdPartyResponsesProfile(modelCfg.ID)
			openAICfg.Profile = &profile
		} else if modelCfg.OpenAIOAuth {
			profile := openairesponses.OpenAIOAuthProfile()
			openAICfg.Profile = &profile
		}
		value, err := openairesponses.New(openAICfg)
		if err != nil {
			return configuredModelStack{}, fmt.Errorf("configure %s Responses backend: %w", modelCfg.Provider, err)
		}
		backend = value
		serverAddress = modelCfg.BaseURL
		if serverAddress == "" {
			serverAddress = openairesponses.DefaultBaseURL
		}
		logger.Info("Responses backend ready", "provider", modelCfg.Provider, "configured_model", modelName, "context_budget_tokens", hardInputTokens)
	case ProviderDeepSeek:
		modelName = deepseek.DefaultModel
		value, err := deepseek.New(deepseek.Config{
			BaseURL:    modelCfg.BaseURL,
			APIKey:     func(context.Context) (string, error) { return modelCfg.APIKey, nil },
			HTTPClient: modelClient, MaxContextTokens: hardInputTokens,
			MaxOutputTokens: int64(maxOutputTokens), Logger: logger,
			MediaReader: modelCfg.MediaReader,
		})
		if err != nil {
			return configuredModelStack{}, fmt.Errorf("configure DeepSeek backend: %w", err)
		}
		backend = value
		serverAddress = modelCfg.BaseURL
		if serverAddress == "" {
			serverAddress = deepseek.DefaultBaseURL
		}
		logger.Info("DeepSeek Responses backend ready", "configured_model", modelName)
	case ProviderGrok:
		value, err := grok.New(grok.Config{
			BaseURL: modelCfg.BaseURL, Model: modelName,
			APIKey:     func(context.Context) (string, error) { return modelCfg.APIKey, nil },
			HTTPClient: modelClient, MaxContextTokens: hardInputTokens,
			MaxOutputTokens: int64(maxOutputTokens), Logger: logger,
			MediaReader: modelCfg.MediaReader,
		})
		if err != nil {
			return configuredModelStack{}, fmt.Errorf("configure Grok backend: %w", err)
		}
		backend = value
		serverAddress = modelCfg.BaseURL
		if serverAddress == "" {
			serverAddress = grok.DefaultBaseURL
		}
		logger.Info("Grok Responses backend ready", "configured_model", modelName, "context_budget_tokens", hardInputTokens)
	case ProviderGemini:
		var apiKeyFn func(context.Context) (string, error)
		if modelCfg.APIKey != "" {
			key := modelCfg.APIKey
			apiKeyFn = func(context.Context) (string, error) { return key, nil }
		}
		value, err := gemini.New(gemini.Config{
			UseDeveloperAPI:  modelCfg.GeminiAIStudio,
			BaseURL:          modelCfg.BaseURL,
			Model:            modelName,
			APIKey:           apiKeyFn,
			Project:          modelCfg.Project,
			Location:         modelCfg.Location,
			CredentialsFile:  modelCfg.CredentialsFile,
			HTTPClient:       modelClient,
			MaxContextTokens: hardInputTokens,
			MaxOutputTokens:  int64(maxOutputTokens),
			Logger:           logger,
			MediaReader:      modelCfg.MediaReader,
		})
		if err != nil {
			return configuredModelStack{}, fmt.Errorf("configure Gemini backend: %w", err)
		}
		backend = value
		serverAddress = modelCfg.BaseURL
		if serverAddress == "" {
			if modelCfg.GeminiAIStudio {
				serverAddress = gemini.DeveloperBaseURL
			} else if modelCfg.APIKey != "" {
				serverAddress = gemini.DefaultBaseURL
			} else {
				serverAddress = gemini.DefaultBaseURLForLocation(modelCfg.Location)
			}
		}
		logger.Info("Gemini backend ready",
			"configured_model", modelName,
			"use_developer_api", modelCfg.GeminiAIStudio,
			"project", modelCfg.Project,
			"location", modelCfg.Location,
			"context_budget_tokens", hardInputTokens)
	default:
		return configuredModelStack{}, fmt.Errorf("unsupported model provider %q", modelCfg.Provider)
	}

	providerID := backend.ID()
	guardedBackend, err := resilience.NewRepetitionGuardBackend(backend, resilience.RepetitionGuardConfig{
		OnDetected: func(event resilience.RepetitionEvent) {
			logger.Warn("aborted repetitive model stream",
				"provider", event.Provider,
				"model", event.Model,
				"response_id", event.ResponseID,
				"stream_kind", event.Match.StreamKind,
				"unit_runes", event.Match.UnitRunes,
				"repeats", event.Match.Repeats,
				"sample", event.Match.Sample,
			)
		},
	})
	if err != nil {
		return configuredModelStack{}, fmt.Errorf("configure %s repetition guard: %w", modelCfg.Provider, err)
	}
	retryingBackend, err := resilience.NewRetryBackend(guardedBackend, resilience.RetryConfig{
		MaxAttempts:             3,
		InitialBackoff:          time.Second,
		MaxBackoff:              4 * time.Second,
		RateLimitMaxAttempts:    6,
		RateLimitInitialBackoff: 2 * time.Second,
		RateLimitMaxBackoff:     30 * time.Second,
		OnRetry: func(event resilience.RetryEvent) {
			logger.Warn("retrying transient model request", "provider", providerID,
				"attempt", event.Attempt, "next_attempt", event.NextAttempt,
				"backoff", event.Delay, "error_code", contracts.CodeOf(event.Err))
		},
	})
	if err != nil {
		return configuredModelStack{}, fmt.Errorf("configure %s model retry: %w", modelCfg.Provider, err)
	}
	backend = retryingBackend
	var observer adkbridge.CallObserver
	var enricher adkbridge.SpanEnricher
	if tele != nil {
		observer = telemetry.NewLLMObserver(tele.Metrics, backend.ID(), serverAddress, logger)
		enricher = telemetry.NewLLMSpanEnricher(serverAddress)
	}
	mainLLM := &adkbridge.Bridge{
		Backend: backend, DefaultModel: modelName, Observer: observer, Enricher: enricher,
		Thinking: mainThinking, HostedTools: modelCfg.HostedTools,
		InputLimitOverride: modelCfg.InputLimitOverride,
		CompactionRatio:    effectiveTriggerRatio(modelCfg.TriggerRatio),
	}
	compactionLLM := &adkbridge.Bridge{
		Backend: backend, DefaultModel: modelName, Observer: observer, Enricher: enricher,
		Thinking: mainThinking, RequestTimeout: defaultCompactionTimeout,
	}
	compactionLLM.ContextEstimator = &contextusage.Estimator{}
	compactionLLM.InputLimitOverride = mainLLM.InputLimitOverride
	mainLLM.Summary = compactionLLM
	mainLLM.Logger = logger
	mainLLM.Role = "main"
	mainLLM.FallbackInput = hardInputTokens
	compactionLLM.Logger = logger
	compactionLLM.Role = "summary"
	auxiliaryLLM := &adkbridge.Bridge{
		Backend: backend, DefaultModel: modelName, Observer: observer, Enricher: enricher,
		Thinking: tukamodel.ThinkingRequest{Level: tukamodel.ThinkingOff, AllowEnable: true},
	}
	searchLLM := &adkbridge.Bridge{
		Backend: backend, DefaultModel: modelName, Observer: observer, Enricher: enricher,
		Thinking:    tukamodel.ThinkingRequest{Level: tukamodel.ThinkingLow},
		HostedTools: []tukamodel.HostedToolDefinition{{Type: tukamodel.HostedToolWebSearch}},
	}
	subagentLLM := &adkbridge.Bridge{
		Backend: backend, DefaultModel: modelName, Observer: observer, Enricher: enricher,
		ContextEstimator: &contextusage.Estimator{},
		// Multi-step workers need the same provider continuation state as the main agent.
		Thinking: tukamodel.ThinkingRequest{Level: tukamodel.ThinkingLow, PreserveItems: true},
	}
	if modelCfg.Provider == ProviderThirdPartyResponses {
		compactionLLM.Thinking.Level = tukamodel.ThinkingAuto
	}
	if providerID == ProviderOpenCodeGo || modelCfg.Provider == ProviderThirdPartyResponses {
		// Reasoning summaries are for the main conversation only.
		compactionLLM.Thinking.Summary = false
		// Omit effort by default. The worker's catalog snapshot can opt it into low.
		auxiliaryLLM.Thinking.Level = tukamodel.ThinkingAuto
		subagentLLM.Thinking.Level = tukamodel.ThinkingAuto
	}
	mainLLM.CacheSafeForkCompaction = contextcompact.NormalizeMode(modelCfg.CompactionMode) == contextcompact.ModeCacheSafeFork
	subagentLLM.CacheSafeForkCompaction = mainLLM.CacheSafeForkCompaction
	mainLLM.Worker = subagentLLM
	subagentLLM.Logger = logger
	subagentLLM.Role = "worker"
	subagentLLM.CompactionRatio = mainLLM.CompactionRatio
	subagentLLM.InputLimitOverride = mainLLM.InputLimitOverride
	compactionCfg, err := nativeCompactionConfig(modelCfg, compactionLLM, logger)
	if err != nil {
		return configuredModelStack{}, err
	}
	mainLLM.ContextEstimator = &contextusage.Estimator{}
	var subagentCompactionCfg *compaction.Config
	if compactionCfg != nil {
		mainLLM.CompactionThreshold = compactionCfg.TokenThreshold
		summarizer, err := contextcompact.NewSummarizer(compactionSummarizerConfig(modelCfg, compactionLLM, logger, contextcompact.PromptTemplateForMode(modelCfg.CompactionMode, true)))
		if err != nil {
			return configuredModelStack{}, err
		}
		subagentCompaction := *compactionCfg
		subagentCompaction.Summarizer = summarizer
		subagentCompactionCfg = &subagentCompaction
	}
	return configuredModelStack{
		EnableApplyPatch: modelCfg.Provider == ProviderOpenAI && modelCfg.OpenAIOAuth,
		ModelName:        modelName, BaseURL: serverAddress, APIKey: modelCfg.APIKey,
		LLM: mainLLM, AuxiliaryLLM: auxiliaryLLM,
		SearchLLM: searchLLM, SubagentLLM: subagentLLM,
		WebSearchModel: modelCfg.WebSearchModel, DeepSeekNativeSearch: modelCfg.DeepSeekNativeSearch,
		MaxOutputTokens: maxOutputTokens, Compaction: compactionCfg, CompactionLLM: compactionLLM,
		SubagentCompaction: subagentCompactionCfg,
	}, nil
}

const (
	defaultEventRetentionSize = 10
	defaultCompactionTimeout  = contextcompact.DefaultTimeout
)

func nativeCompactionConfig(modelCfg ModelConfig, compactionLLM adkmodel.LLM, logger *slog.Logger) (*compaction.Config, error) {
	if !modelCfg.EnableLocalCompaction {
		return nil, nil
	}
	if modelCfg.MaxInputTokens <= 0 {
		return nil, fmt.Errorf("context compaction requires a positive input token budget")
	}
	threshold := int(float64(modelCfg.MaxInputTokens) * effectiveTriggerRatio(modelCfg.TriggerRatio))
	if threshold <= 0 {
		return nil, fmt.Errorf("context compaction token threshold must be positive")
	}
	retention := defaultEventRetentionSize
	if contextcompact.NormalizeMode(modelCfg.CompactionMode) == contextcompact.ModeCacheSafeFork {
		retention = 0
	}
	if modelCfg.EventRetentionSize != nil && *modelCfg.EventRetentionSize != 0 {
		retention = *modelCfg.EventRetentionSize
	}
	if retention < 0 {
		return nil, fmt.Errorf("context compaction EventRetentionSize must be non-negative")
	}
	summarizer, err := contextcompact.NewSummarizer(compactionSummarizerConfig(modelCfg, compactionLLM, logger, ""))
	if err != nil {
		return nil, err
	}
	return &compaction.Config{
		TokenThreshold:     threshold,
		EventRetentionSize: retention,
		Summarizer:         summarizer,
	}, nil
}

func effectiveTriggerRatio(ratio float64) float64 {
	if ratio == 0 {
		return defaultTriggerRatio
	}
	return ratio
}

func compactionSummarizerConfig(modelCfg ModelConfig, llm adkmodel.LLM, logger *slog.Logger, promptTemplate string) contextcompact.Config {
	return contextcompact.Config{
		Mode:               contextcompact.NormalizeMode(modelCfg.CompactionMode),
		MaxTranscriptChars: int(min(max(modelCfg.MaxInputTokens, 100_000), 600_000)) * 2,
		Model:              llm, Timeout: defaultCompactionTimeout, Logger: logger, PromptTemplate: promptTemplate,
	}
}

// NewCompactionSummarizer constructs a standalone context compaction summarizer
// backed by the same provider adapter, thinking configuration, and output
// budget limits used by tukad. When promptTemplate is empty,
// the selected mode's main prompt is used.
func NewCompactionSummarizer(
	ctx context.Context,
	modelCfg ModelConfig,
	promptTemplate string,
	timeout time.Duration,
	logger *slog.Logger,
) (*contextcompact.Summarizer, error) {
	if logger == nil {
		logger = slog.New(slog.NewTextHandler(io.Discard, nil))
	}
	modelClient, err := newModelHTTPClient()
	if err != nil {
		return nil, err
	}
	modelCfg.EnableLocalCompaction = true
	stack, err := buildModelStack(ctx, modelCfg, modelClient, nil, logger)
	if err != nil {
		return nil, err
	}
	cfg := compactionSummarizerConfig(modelCfg, stack.CompactionLLM, logger, promptTemplate)
	if timeout > 0 {
		cfg.Timeout = timeout
	}
	return contextcompact.NewSummarizer(cfg)
}

func newModelHTTPClient() (*http.Client, error) {
	transport, ok := http.DefaultTransport.(*http.Transport)
	if !ok {
		return nil, fmt.Errorf("unexpected default HTTP transport %T", http.DefaultTransport)
	}
	modelTransport := transport.Clone()
	modelTransport.Proxy = hostenv.ProxyFromEnvironment
	modelTransport.MaxIdleConns = 32
	modelTransport.MaxIdleConnsPerHost = 16
	modelTransport.ResponseHeaderTimeout = 2 * time.Minute
	modelTransport.TLSHandshakeTimeout = 10 * time.Second
	hostenv.RegisterProxyTransport(modelTransport)
	return &http.Client{Transport: modelTransport}, nil
}
