// Package gemini implements Tuka's provider-neutral LLMBackend contract on top
// of Vertex AI and the Gemini Developer API via google.golang.org/genai.
package gemini

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"iter"
	"log/slog"
	"net/http"
	"net/url"
	"os"
	"path"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"time"
	"unicode/utf8"

	"cloud.google.com/go/auth"
	"cloud.google.com/go/auth/credentials"
	"cloud.google.com/go/auth/httptransport"
	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/localmedia"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/provider/internal/providerhttp"
	"google.golang.org/genai"
)

const (
	ProviderID              = "gemini"
	DisplayName             = "Gemini (GCP Vertex AI)"
	DeveloperDisplayName    = "Gemini (Google AI Studio)"
	DefaultModel            = "gemini-4-hydrogen"
	DefaultLocation         = "global"
	DefaultBaseURL          = "https://aiplatform.googleapis.com/"
	DeveloperBaseURL        = "https://generativelanguage.googleapis.com/"
	DefaultMaxContextTokens = 800_000
	DefaultMaxOutputTokens  = 65_536

	cloudPlatformScope = "https://www.googleapis.com/auth/cloud-platform"
	maxInputFileBytes  = int64(20 << 20)
	opaquePartKind     = "gemini_part_v1"
)

var multiRegionalLocations = map[string]bool{
	"us": true,
	"eu": true,
}

// Config configures a Gemini backend, defaulting to Vertex AI.
type Config struct {
	UseDeveloperAPI bool
	// APIKey resolves a key for the selected API.
	APIKey func(context.Context) (string, error)
	// Project is the GCP Project ID for standard Vertex AI OAuth2 mode.
	Project string
	// Location is the GCP Vertex AI location (defaults to "global").
	Location string
	// CredentialsFile optionally points to a GCP Service Account or ADC JSON file.
	// When empty in Project mode, Application Default Credentials are detected automatically.
	CredentialsFile string
	// Credentials optionally supplies pre-built auth credentials (primarily for testing).
	Credentials *auth.Credentials
	// BaseURL optionally overrides the selected API endpoint.
	BaseURL          string
	HTTPClient       *http.Client
	Model            string
	MaxContextTokens int64
	MaxOutputTokens  int64
	Logger           *slog.Logger
	MediaReader      func(ctx context.Context, uri string) ([]byte, string, error)
}

// Backend implements tukamodel.LLMBackend for Gemini.
type Backend struct {
	cfg     Config
	clientM sync.Mutex
	client  *genai.Client
}

var _ tukamodel.LLMBackend = (*Backend)(nil)

// DefaultBaseURLForLocation computes the standard Vertex AI endpoint for a location.
func DefaultBaseURLForLocation(location string) string {
	loc := strings.ToLower(strings.TrimSpace(location))
	if loc == "" || loc == "global" {
		return DefaultBaseURL
	}
	if multiRegionalLocations[loc] {
		return fmt.Sprintf("https://aiplatform.%s.rep.googleapis.com/", loc)
	}
	return fmt.Sprintf("https://%s-aiplatform.googleapis.com/", loc)
}

// New validates static configuration and returns a Gemini backend.
// OAuth2 credentials and the underlying genai.Client are initialized lazily on
// first request so daemon startup does not block or abort before the user logs
// in with ADC or updates credentials in settings.
func New(cfg Config) (*Backend, error) {
	cfg.Project = strings.TrimSpace(cfg.Project)
	cfg.Location = strings.TrimSpace(cfg.Location)
	cfg.CredentialsFile = strings.TrimSpace(cfg.CredentialsFile)
	cfg.BaseURL = strings.TrimSpace(cfg.BaseURL)
	cfg.Model = strings.TrimSpace(cfg.Model)

	if cfg.BaseURL != "" {
		parsed, err := url.Parse(cfg.BaseURL)
		if err != nil || (parsed.Scheme != "https" && parsed.Scheme != "http") || parsed.Host == "" || parsed.User != nil || parsed.RawQuery != "" || parsed.Fragment != "" {
			return nil, contracts.E(contracts.ErrInvalidArgument, "Gemini Base URL must be an absolute HTTP(S) URL without credentials, query, or fragment", err)
		}
	}
	if cfg.Model == "" {
		cfg.Model = DefaultModel
	}
	if cfg.Location == "" {
		cfg.Location = DefaultLocation
	}
	if cfg.MaxContextTokens <= 0 {
		cfg.MaxContextTokens = DefaultMaxContextTokens
	}
	if cfg.MaxOutputTokens <= 0 {
		cfg.MaxOutputTokens = DefaultMaxOutputTokens
	}
	if cfg.Logger == nil {
		cfg.Logger = slog.Default()
	}

	return &Backend{cfg: cfg}, nil
}

func (b *Backend) ID() string { return ProviderID }

func (b *Backend) Kind() tukamodel.BackendKind { return tukamodel.BackendLLM }

func (b *Backend) GetGoogleLLMVariant() genai.Backend {
	if b.cfg.UseDeveloperAPI {
		return genai.BackendGeminiAPI
	}
	return genai.BackendVertexAI
}

func (b *Backend) DiscoverModels(ctx context.Context) ([]tukamodel.ModelDescriptor, error) {
	ctx, cancel := context.WithTimeout(ctx, 12*time.Second)
	defer cancel()
	client, err := b.getClient(ctx)
	if err != nil {
		return nil, err
	}
	var out []tukamodel.ModelDescriptor
	seen := map[string]bool{}
	models := client.Models.All(ctx)
	if !b.cfg.UseDeveloperAPI {
		models = vertexPublisherModels(ctx, client.ClientConfig())
	}
	for m, err := range models {
		if err != nil {
			return nil, err
		}
		if m == nil {
			continue
		}
		id := path.Base(m.Name)
		if !strings.HasPrefix(id, "gemini-") || seen[id] ||
			strings.Contains(id, "image") || strings.Contains(id, "embedding") ||
			strings.Contains(id, "-tts") || strings.Contains(id, "-live") ||
			strings.Contains(id, "-audio") || strings.Contains(id, "-banana") {
			continue
		}
		if b.cfg.UseDeveloperAPI && len(m.SupportedActions) > 0 && !slices.Contains(m.SupportedActions, "generateContent") {
			continue
		}
		seen[id] = true
		caps := b.capabilitiesFor(id)
		caps.ModelDiscovery = "remote"
		// Vertex publisher entries often omit thinking, unlike AI Studio.
		if b.cfg.UseDeveloperAPI && !m.Thinking && !isGemini4Model(id) && !strings.HasPrefix(id, "gemini-3") && !strings.HasPrefix(id, "gemini-2.5") {
			caps.Thinking = tukamodel.Unsupported
			caps.ThinkingLevels = nil
		}
		def := tukamodel.ThinkingHigh
		if len(caps.ThinkingLevels) == 0 {
			def = tukamodel.ThinkingAuto
		}
		out = append(out, tukamodel.ModelDescriptor{ID: id, DisplayName: m.DisplayName, Capabilities: caps, InferredLevels: true, DefaultThinking: def,
			TokenLimits: tukamodel.TokenLimits{Input: max(0, int64(m.InputTokenLimit)), Output: max(0, int64(m.OutputTokenLimit))}})
	}
	if len(out) == 0 {
		return nil, tukamodel.ErrNoCatalogModels
	}
	return out, nil
}

// The SDK's Vertex model converter discards inputTokenLimit and outputTokenLimit.
// Read publisher pages before conversion, using the same authenticated client.
func vertexPublisherModels(ctx context.Context, cfg genai.ClientConfig) iter.Seq2[*genai.Model, error] {
	return func(yield func(*genai.Model, error) bool) {
		client, err := genai.NewInternalAPIClient(ctx, &cfg)
		if err != nil {
			yield(nil, err)
			return
		}
		const endpoint = "publishers/google/models"
		for path := endpoint; ; {
			raw, err := genai.SendRequest(ctx, client, path, http.MethodGet, nil, &genai.HTTPOptions{})
			if err != nil {
				yield(nil, err)
				return
			}
			// Vertex supportedActions is an object; genai.Model expects an
			// array on the Developer API. Read just the shared catalog fields.
			rows, ok := raw["publisherModels"].([]any)
			if !ok {
				rows, _ = raw["models"].([]any)
			}
			for _, row := range rows {
				fields, _ := row.(map[string]any)
				name, _ := fields["name"].(string)
				display, _ := fields["displayName"].(string)
				input, _ := fields["inputTokenLimit"].(float64)
				output, _ := fields["outputTokenLimit"].(float64)
				if !yield(&genai.Model{Name: name, DisplayName: display, InputTokenLimit: int32(input), OutputTokenLimit: int32(output)}, nil) {
					return
				}
			}
			token, _ := raw["nextPageToken"].(string)
			if token == "" {
				return
			}
			path = endpoint + "?pageToken=" + url.QueryEscape(token)
		}
	}
}

func (b *Backend) Capabilities(_ context.Context, modelID string) (tukamodel.Capabilities, error) {
	if strings.TrimSpace(modelID) == "" {
		modelID = b.cfg.Model
	}
	return b.capabilitiesFor(modelID), nil
}

// ThinkingLevels returns offline thinking levels for a Gemini model.
func ThinkingLevels(modelID string) []tukamodel.ThinkingLevel {
	id := strings.ToLower(modelID)
	levels := []tukamodel.ThinkingLevel{tukamodel.ThinkingLow, tukamodel.ThinkingMedium, tukamodel.ThinkingHigh}
	switch {
	case strings.Contains(id, "gemini-4-hydrogen"), strings.Contains(id, "gemini-4-neon"):
		levels = append(levels, tukamodel.ThinkingXHigh)
	case strings.Contains(id, "gemini-3-pro"):
		levels = []tukamodel.ThinkingLevel{tukamodel.ThinkingLow, tukamodel.ThinkingHigh}
	case strings.Contains(id, "gemini-3") && strings.Contains(id, "flash") && !strings.Contains(id, "gemini-3.8"):
		levels = append([]tukamodel.ThinkingLevel{tukamodel.ThinkingMinimal}, levels...)
	case strings.Contains(id, "gemini-2.5-flash"):
		levels = append([]tukamodel.ThinkingLevel{tukamodel.ThinkingOff}, levels...)
	case strings.Contains(id, "gemini-2.0"):
		levels = nil
	}
	return levels
}

func (b *Backend) capabilitiesFor(modelID string) tukamodel.Capabilities {
	protocol := tukamodel.ProtocolGeminiVertex
	if b.cfg.UseDeveloperAPI {
		protocol = tukamodel.ProtocolGeminiDeveloper
	}
	return tukamodel.Capabilities{
		Protocol:             protocol,
		Streaming:            true,
		ToolCalls:            true,
		ParallelToolCalls:    true,
		StrictToolSchema:     tukamodel.Conditional,
		Thinking:             tukamodel.Supported,
		ThinkingLevels:       ThinkingLevels(modelID),
		ThinkingReplay:       "thought_signature",
		CacheReadUsage:       true,
		CacheWriteUsage:      false,
		ExplicitCacheControl: false,
		ModelDiscovery:       "configured",
		Continuation:         "stateless_replay",
		MaxContextTokens:     b.cfg.MaxContextTokens,
		MaxOutputTokens:      b.cfg.MaxOutputTokens,
	}
}

func (b *Backend) Stream(ctx context.Context, req tukamodel.Request) (tukamodel.EventStream, error) {
	if err := ctx.Err(); err != nil {
		return nil, contracts.ContextError("Gemini request", err)
	}
	modelName := strings.TrimSpace(req.Model)
	if modelName == "" {
		modelName = b.cfg.Model
	}
	if modelName == "" {
		return nil, contracts.E(contracts.ErrInvalidArgument, "Gemini model is required", nil)
	}

	contents, systemInstruction, err := b.buildContents(ctx, req.Messages)
	if err != nil {
		return nil, err
	}
	if len(contents) == 0 {
		return nil, contracts.E(contracts.ErrInvalidArgument, "Gemini request must contain at least one conversation message", nil)
	}

	genCfg, err := b.buildGenerateConfig(req, modelName, systemInstruction)
	if err != nil {
		return nil, err
	}

	client, err := b.getClient(ctx)
	if err != nil {
		return nil, err
	}

	timeout := req.RequestTimeout
	if timeout <= 0 {
		timeout = 5 * time.Minute
	}
	return func(yield func(tukamodel.StreamEvent, error) bool) {
		requestCtx, touch, stop := providerhttp.NewIdleContext(ctx, timeout)
		defer stop()
		b.runStream(requestCtx, touch, client, modelName, contents, genCfg, req, yield)
	}, nil
}

func (b *Backend) getClient(ctx context.Context) (*genai.Client, error) {
	b.clientM.Lock()
	defer b.clientM.Unlock()
	if b.client != nil {
		return b.client, nil
	}

	var apiKey string
	if b.cfg.APIKey != nil {
		key, err := b.cfg.APIKey(ctx)
		if err != nil {
			return nil, contracts.E(contracts.ErrAuthRequired, "failed to resolve Gemini API key", err)
		}
		apiKey = strings.TrimSpace(key)
	}

	cc := &genai.ClientConfig{
		Backend: genai.BackendVertexAI,
		HTTPOptions: genai.HTTPOptions{
			APIVersion: "v1beta1",
		},
	}

	httpClient := cloneHTTPClient(b.cfg.HTTPClient)

	switch {
	case b.cfg.UseDeveloperAPI:
		if apiKey == "" {
			return nil, contracts.E(contracts.ErrAuthRequired, "Google AI Studio API key is required", nil)
		}
		cc.Backend = genai.BackendGeminiAPI
		cc.APIKey = apiKey
		cc.HTTPClient = httpClient
		cc.HTTPOptions.APIVersion = "v1beta"
		cc.HTTPOptions.BaseURL = DeveloperBaseURL
		if b.cfg.BaseURL != "" {
			cc.HTTPOptions.BaseURL = ensureTrailingSlash(b.cfg.BaseURL)
		}

	case apiKey != "" && b.cfg.Credentials == nil:
		// Vertex AI Express Mode (API Key) or API-key authenticated proxy.
		cc.APIKey = apiKey
		if b.cfg.BaseURL != "" {
			cc.HTTPOptions.BaseURL = ensureTrailingSlash(b.cfg.BaseURL)
		} else {
			cc.HTTPOptions.BaseURL = DefaultBaseURL
		}
		cc.HTTPClient = httpClient

	case b.cfg.Project != "" || b.cfg.CredentialsFile != "" || b.cfg.Credentials != nil:
		// Standard GCP Vertex AI with OAuth2 credentials (ADC or Service Account JSON).
		creds, inferredProject, err := b.resolveCredentials(ctx, httpClient)
		if err != nil {
			return nil, err
		}
		project := b.cfg.Project
		if project == "" {
			project = inferredProject
		}
		if project == "" {
			return nil, contracts.E(
				contracts.ErrAuthRequired,
				"GCP Project ID is required for Vertex AI OAuth credentials (set project in settings or GOOGLE_CLOUD_PROJECT)",
				nil,
			)
		}
		location := b.cfg.Location
		if location == "" {
			location = DefaultLocation
		}
		if err := httptransport.AddAuthorizationMiddleware(httpClient, creds); err != nil {
			return nil, contracts.E(contracts.ErrInternal, "attach Google Cloud OAuth middleware to HTTP client", err)
		}
		if quotaProject, qErr := creds.QuotaProjectID(ctx); qErr == nil && strings.TrimSpace(quotaProject) != "" {
			cc.HTTPOptions.Headers = http.Header{
				"X-Goog-User-Project": []string{strings.TrimSpace(quotaProject)},
			}
		}
		cc.Project = project
		cc.Location = location
		cc.Credentials = creds
		cc.HTTPClient = httpClient
		if b.cfg.BaseURL != "" {
			cc.HTTPOptions.BaseURL = ensureTrailingSlash(b.cfg.BaseURL)
		} else {
			cc.HTTPOptions.BaseURL = DefaultBaseURLForLocation(location)
		}

	case b.cfg.BaseURL != "":
		// Custom unauthenticated Vertex AI gateway / local proxy.
		cc.HTTPOptions.BaseURL = ensureTrailingSlash(b.cfg.BaseURL)
		cc.HTTPClient = httpClient

	default:
		return nil, contracts.E(
			contracts.ErrAuthRequired,
			"GCP Vertex AI Gemini is not configured: provide a Vertex AI API key or a GCP Project ID with ADC / Service Account JSON",
			nil,
		)
	}

	cc.HTTPClient = providerhttp.WithUserAgent(cc.HTTPClient, tukamodel.DefaultUserAgent)
	client, err := genai.NewClient(ctx, cc)
	if err != nil {
		return nil, contracts.E(contracts.ErrAuthRequired, "initialize Gemini client: "+err.Error(), err)
	}
	b.client = client
	return client, nil
}

func (b *Backend) resolveCredentials(ctx context.Context, httpClient *http.Client) (*auth.Credentials, string, error) {
	if b.cfg.Credentials != nil {
		project, _ := b.cfg.Credentials.QuotaProjectID(ctx)
		return b.cfg.Credentials, strings.TrimSpace(project), nil
	}

	detectOpts := &credentials.DetectOptions{
		Scopes: []string{cloudPlatformScope},
		Client: cloneHTTPClient(httpClient),
	}

	if b.cfg.CredentialsFile != "" {
		credPath, err := expandUserPath(b.cfg.CredentialsFile)
		if err != nil {
			return nil, "", contracts.E(contracts.ErrInvalidArgument, "invalid GCP credentials file path", err)
		}
		raw, err := os.ReadFile(credPath)
		if err != nil {
			return nil, "", contracts.E(contracts.ErrAuthRequired, fmt.Sprintf("read GCP credentials file %q failed", b.cfg.CredentialsFile), err)
		}
		var meta struct {
			Type           string `json:"type"`
			ProjectID      string `json:"project_id"`
			QuotaProjectID string `json:"quota_project_id"`
		}
		if err := json.Unmarshal(raw, &meta); err != nil {
			return nil, "", contracts.E(contracts.ErrInvalidArgument, "GCP credentials file is not valid JSON", err)
		}
		credType, ok := allowedCredentialType(meta.Type)
		if !ok {
			return nil, "", contracts.E(contracts.ErrInvalidArgument, fmt.Sprintf("unsupported GCP credentials file type %q", meta.Type), nil)
		}
		creds, err := credentials.NewCredentialsFromFile(credType, credPath, detectOpts)
		if err != nil {
			return nil, "", contracts.E(contracts.ErrAuthRequired, "load GCP credentials file failed: "+err.Error(), err)
		}
		inferred := strings.TrimSpace(meta.ProjectID)
		if inferred == "" {
			inferred = strings.TrimSpace(meta.QuotaProjectID)
		}
		return creds, inferred, nil
	}

	creds, err := credentials.DetectDefault(detectOpts)
	if err != nil {
		return nil, "", contracts.E(
			contracts.ErrAuthRequired,
			"GCP Application Default Credentials not found; run 'gcloud auth application-default login', set a Service Account JSON path, or configure a Vertex AI API Key",
			err,
		)
	}
	inferred, _ := creds.QuotaProjectID(ctx)
	return creds, strings.TrimSpace(inferred), nil
}

func allowedCredentialType(raw string) (credentials.CredType, bool) {
	switch credentials.CredType(strings.TrimSpace(raw)) {
	case credentials.ServiceAccount:
		return credentials.ServiceAccount, true
	case credentials.AuthorizedUser:
		return credentials.AuthorizedUser, true
	case credentials.ImpersonatedServiceAccount:
		return credentials.ImpersonatedServiceAccount, true
	case credentials.ExternalAccount:
		return credentials.ExternalAccount, true
	default:
		return "", false
	}
}

func expandUserPath(raw string) (string, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return "", nil
	}
	if trimmed == "~" || strings.HasPrefix(trimmed, "~/") || strings.HasPrefix(trimmed, `~\`) {
		home, err := os.UserHomeDir()
		if err != nil {
			return "", err
		}
		if trimmed == "~" {
			return home, nil
		}
		return filepath.Join(home, trimmed[2:]), nil
	}
	return trimmed, nil
}

func cloneHTTPClient(base *http.Client) *http.Client {
	if base == nil {
		transport, ok := http.DefaultTransport.(*http.Transport)
		if ok {
			return &http.Client{Transport: transport.Clone()}
		}
		return &http.Client{}
	}
	cloned := *base
	if transport, ok := base.Transport.(*http.Transport); ok && transport != nil {
		cloned.Transport = transport.Clone()
	}
	return &cloned
}

func ensureTrailingSlash(raw string) string {
	if strings.HasSuffix(raw, "/") {
		return raw
	}
	return raw + "/"
}

func (b *Backend) buildGenerateConfig(req tukamodel.Request, modelName string, systemInstruction *genai.Content) (*genai.GenerateContentConfig, error) {
	cfg := &genai.GenerateContentConfig{
		SystemInstruction: systemInstruction,
		ResponseMIMEType:  strings.TrimSpace(req.ResponseMIMEType),
	}

	// Main and title requests supply their own limits. Leave other calls uncapped.
	if req.MaxOutputTokens > 0 {
		cfg.MaxOutputTokens = int32(req.MaxOutputTokens)
	}
	if req.Temperature != nil && !isGemini4Model(modelName) {
		t := *req.Temperature
		cfg.Temperature = &t
	}

	thinkingCfg, err := buildThinkingConfig(modelName, req.Thinking, req.AllowDowngrade)
	if err != nil {
		return nil, err
	}
	cfg.ThinkingConfig = thinkingCfg

	var tools []*genai.Tool
	if len(req.Tools) > 0 {
		decls := make([]*genai.FunctionDeclaration, 0, len(req.Tools))
		for _, td := range req.Tools {
			if strings.TrimSpace(td.Name) == "" {
				return nil, contracts.E(contracts.ErrInvalidArgument, "tool name is required", nil)
			}
			var schemaObj any
			if len(td.Parameters) > 0 {
				if err := json.Unmarshal(td.Parameters, &schemaObj); err != nil {
					return nil, contracts.E(contracts.ErrInvalidArgument, fmt.Sprintf("invalid tool schema for %q", td.Name), err)
				}
			}
			if schemaObj == nil {
				schemaObj = map[string]any{"type": "object"}
			}
			decls = append(decls, &genai.FunctionDeclaration{
				Name:                 td.Name,
				Description:          td.Description,
				ParametersJsonSchema: schemaObj,
			})
		}
		tools = append(tools, &genai.Tool{FunctionDeclarations: decls})
	}

	for _, ht := range req.HostedTools {
		switch ht.Type {
		case tukamodel.HostedToolWebSearch:
			// Gemini 2.x generateContent rejects combining GoogleSearch with functionDeclarations.
			if len(req.Tools) > 0 && isGemini25Model(modelName) {
				continue
			}
			tools = append(tools, &genai.Tool{GoogleSearch: &genai.GoogleSearch{}})
		case tukamodel.HostedToolCode:
			if len(req.Tools) > 0 && isGemini25Model(modelName) {
				continue
			}
			tools = append(tools, &genai.Tool{CodeExecution: &genai.ToolCodeExecution{}})
		default:
			return nil, contracts.E(contracts.ErrUnsupportedCapability, fmt.Sprintf("Gemini does not support hosted tool %q", ht.Type), nil)
		}
	}
	if len(tools) > 0 {
		cfg.Tools = tools
	}
	if req.ToolChoice == tukamodel.ToolChoiceNone && len(req.Tools) > 0 {
		cfg.ToolConfig = &genai.ToolConfig{
			FunctionCallingConfig: &genai.FunctionCallingConfig{
				Mode: genai.FunctionCallingConfigModeNone,
			},
		}
	}

	return cfg, nil
}

func buildThinkingConfig(modelName string, req tukamodel.ThinkingRequest, allowDowngrade bool) (*genai.ThinkingConfig, error) {
	if req.Level == tukamodel.ThinkingAuto || strings.Contains(strings.ToLower(modelName), "gemini-2.0") {
		return nil, nil
	}
	if isGemini25Model(modelName) {
		return buildGemini25ThinkingConfig(modelName, req), nil
	}

	// Gemini 4 (e.g. gemini-4-hydrogen) and Gemini 3 use ThinkingLevel.
	// Note: Gemini 4 Hydrogen supports LOW / MEDIUM / HIGH / XHIGH only;
	// MINIMAL or custom ThinkingBudget causes HTTP 400 validation errors.
	if req.Level == "" || req.Level == tukamodel.ThinkingOff {
		return &genai.ThinkingConfig{
			ThinkingLevel:   genai.ThinkingLevelLow,
			IncludeThoughts: false,
		}, nil
	}

	mapped, err := tukamodel.MapThinking(ProviderID, req.Level, allowDowngrade || req.AllowEnable)
	if err != nil {
		return nil, err
	}
	if mapped == "none" {
		return &genai.ThinkingConfig{
			ThinkingLevel:   genai.ThinkingLevelLow,
			IncludeThoughts: false,
		}, nil
	}
	return &genai.ThinkingConfig{
		ThinkingLevel:   genai.ThinkingLevel(mapped),
		IncludeThoughts: true,
	}, nil
}

func buildGemini25ThinkingConfig(modelName string, req tukamodel.ThinkingRequest) *genai.ThinkingConfig {
	if req.Level == "" || req.Level == tukamodel.ThinkingOff {
		if strings.Contains(strings.ToLower(modelName), "flash") && !req.AllowEnable {
			zero := int32(0)
			return &genai.ThinkingConfig{
				IncludeThoughts: false,
				ThinkingBudget:  &zero,
			}
		}
		return &genai.ThinkingConfig{
			IncludeThoughts: false,
		}
	}
	// generateContent on 2.5 accepts a token budget rather than a level.
	budget := int32(16384)
	switch req.Level {
	case tukamodel.ThinkingLow:
		budget = 1024
	case tukamodel.ThinkingMedium:
		budget = 4096
	}
	return &genai.ThinkingConfig{IncludeThoughts: true, ThinkingBudget: &budget}
}

func isGemini4Model(modelName string) bool {
	lower := strings.ToLower(strings.TrimSpace(modelName))
	return strings.Contains(lower, "gemini-4")
}

func isGemini25Model(modelName string) bool {
	lower := strings.ToLower(strings.TrimSpace(modelName))
	return strings.Contains(lower, "gemini-2.5") || strings.Contains(lower, "gemini-2.0")
}

type opaquePartEnvelope struct {
	Kind string      `json:"kind"`
	Part *genai.Part `json:"part"`
}

func (b *Backend) buildContents(ctx context.Context, messages []tukamodel.Message) ([]*genai.Content, *genai.Content, error) {
	var systemParts []*genai.Part
	var contents []*genai.Content

	appendContent := func(role string, parts []*genai.Part) {
		if len(parts) == 0 {
			return
		}
		if len(contents) > 0 && contents[len(contents)-1].Role == role {
			contents[len(contents)-1].Parts = append(contents[len(contents)-1].Parts, parts...)
			return
		}
		contents = append(contents, &genai.Content{Role: role, Parts: parts})
	}

	for _, msg := range messages {
		switch msg.Role {
		case "system":
			if strings.TrimSpace(msg.Content) != "" {
				systemParts = append(systemParts, genai.NewPartFromText(msg.Content))
			}

		case "user":
			parts, err := b.buildUserParts(ctx, msg)
			if err != nil {
				return nil, nil, err
			}
			appendContent(genai.RoleUser, parts)

		case "assistant":
			parts, err := b.buildAssistantParts(msg)
			if err != nil {
				return nil, nil, err
			}
			appendContent(genai.RoleModel, parts)

		case "tool":
			part, err := b.buildToolResponsePart(ctx, msg)
			if err != nil {
				return nil, nil, err
			}
			// Adjacent tool responses are merged into a single RoleUser Content so
			// parallel function calls receive all FunctionResponses in one turn.
			appendContent(genai.RoleUser, []*genai.Part{part})

		default:
			return nil, nil, contracts.E(contracts.ErrInvalidArgument, fmt.Sprintf("unsupported message role %q", msg.Role), nil)
		}
	}

	var systemInstruction *genai.Content
	if len(systemParts) > 0 {
		systemInstruction = &genai.Content{Parts: systemParts}
	}
	return contents, systemInstruction, nil
}

func (b *Backend) buildUserParts(ctx context.Context, msg tukamodel.Message) ([]*genai.Part, error) {
	parts := make([]*genai.Part, 0, 1+len(msg.Images)+len(msg.Files))
	if msg.Content != "" {
		parts = append(parts, genai.NewPartFromText(msg.Content))
	}

	for _, img := range msg.Images {
		part, err := b.buildImagePart(ctx, img)
		if err != nil {
			return nil, err
		}
		parts = append(parts, part)
	}

	for _, file := range msg.Files {
		part, err := b.buildFilePart(ctx, file)
		if err != nil {
			return nil, err
		}
		parts = append(parts, part)
	}
	return parts, nil
}

func (b *Backend) buildImagePart(ctx context.Context, img tukamodel.ImageInput) (*genai.Part, error) {
	mimeType := strings.TrimSpace(img.MIMEType)
	if len(img.Data) > 0 {
		if mimeType == "" {
			mimeType = "image/png"
		}
		return genai.NewPartFromBytes(img.Data, mimeType), nil
	}
	imageURL := strings.TrimSpace(img.URL)
	if imageURL == "" {
		return nil, contracts.E(contracts.ErrInvalidArgument, "Gemini image input requires data or URL", nil)
	}
	if _, ok := localmedia.ParseReference(imageURL); ok {
		if b.cfg.MediaReader == nil {
			return nil, contracts.E(contracts.ErrUnavailable, "local media store is not configured", nil)
		}
		data, resolvedMIME, err := b.cfg.MediaReader(ctx, imageURL)
		if err != nil {
			return nil, contracts.E(contracts.ErrUnavailable, "read local image input", err)
		}
		if resolvedMIME != "" {
			mimeType = resolvedMIME
		}
		if mimeType == "" {
			mimeType = "image/png"
		}
		return genai.NewPartFromBytes(data, mimeType), nil
	}
	if strings.HasPrefix(imageURL, "gs://") {
		if mimeType == "" {
			mimeType = "image/png"
		}
		return genai.NewPartFromURI(imageURL, mimeType), nil
	}
	data, fetchedMIME, err := b.downloadInputBytes(ctx, imageURL)
	if err != nil {
		return nil, err
	}
	if mimeType == "" {
		mimeType = fetchedMIME
	}
	if mimeType == "" {
		mimeType = "image/png"
	}
	return genai.NewPartFromBytes(data, mimeType), nil
}

func (b *Backend) buildFilePart(ctx context.Context, file tukamodel.FileInput) (*genai.Part, error) {
	fileURL := strings.TrimSpace(file.URL)
	mimeType := strings.TrimSpace(file.MIMEType)
	if fileURL == "" || mimeType == "" {
		return nil, contracts.E(contracts.ErrInvalidArgument, "Gemini file input requires URL and MIME type", nil)
	}
	if _, ok := localmedia.ParseReference(fileURL); ok {
		if b.cfg.MediaReader == nil {
			return nil, contracts.E(contracts.ErrUnavailable, "local media store is not configured", nil)
		}
		data, resolvedMIME, err := b.cfg.MediaReader(ctx, fileURL)
		if err != nil {
			return nil, contracts.E(contracts.ErrUnavailable, "read local file input", err)
		}
		if resolvedMIME != "" {
			mimeType = resolvedMIME
		}
		return genai.NewPartFromBytes(data, mimeType), nil
	}
	if strings.HasPrefix(fileURL, "gs://") {
		return genai.NewPartFromURI(fileURL, mimeType), nil
	}
	data, _, err := b.downloadInputBytes(ctx, fileURL)
	if err != nil {
		return nil, err
	}
	return genai.NewPartFromBytes(data, mimeType), nil
}

func (b *Backend) downloadInputBytes(ctx context.Context, rawURL string) ([]byte, string, error) {
	parsed, err := url.Parse(rawURL)
	if err != nil || (parsed.Scheme != "https" && parsed.Scheme != "http") || parsed.Host == "" {
		return nil, "", contracts.E(contracts.ErrInvalidArgument, "invalid remote attachment URL", err)
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, rawURL, nil)
	if err != nil {
		return nil, "", contracts.E(contracts.ErrInvalidArgument, "build attachment download request", err)
	}
	req.Header.Set("User-Agent", tukamodel.DefaultUserAgent)
	client := b.cfg.HTTPClient
	if client == nil {
		client = http.DefaultClient
	}
	resp, err := client.Do(req)
	if err != nil {
		return nil, "", contracts.E(contracts.ErrUnavailable, "download remote attachment", err)
	}
	defer func() { _ = resp.Body.Close() }()
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return nil, "", contracts.E(contracts.ErrUnavailable, fmt.Sprintf("download remote attachment returned HTTP %d", resp.StatusCode), nil)
	}
	limited := io.LimitReader(resp.Body, maxInputFileBytes+1)
	data, err := io.ReadAll(limited)
	if err != nil {
		return nil, "", contracts.E(contracts.ErrUnavailable, "read remote attachment body", err)
	}
	if int64(len(data)) > maxInputFileBytes {
		return nil, "", contracts.E(contracts.ErrInvalidArgument, "attachment exceeds 20 MiB limit", nil)
	}
	return data, strings.TrimSpace(strings.Split(resp.Header.Get("Content-Type"), ";")[0]), nil
}

// PromptInput projects the same assistant parts as the wire encoder. A
// replayed part can contain both plaintext and an opaque thought signature.
func (b *Backend) PromptInput(req tukamodel.Request) (tukamodel.Request, error) {
	req.Messages = slices.Clone(req.Messages)
	for i := range req.Messages {
		msg := &req.Messages[i]
		if len(msg.RawItems) == 0 || msg.Role != "assistant" {
			continue
		}
		parts, err := b.buildAssistantParts(*msg)
		if err != nil {
			return tukamodel.Request{}, err
		}
		msg.RawItems, msg.Content, msg.ToolCalls = nil, "", nil
		for _, part := range parts {
			if len(part.ThoughtSignature) > 0 || hostedPart(part) {
				msg.OpaqueReplay++
			}
			if part.Text != "" {
				msg.ReplayText = append(msg.ReplayText, part.Text)
			}
			if call := part.FunctionCall; call != nil {
				args, err := json.Marshal(call.Args)
				if err != nil {
					return tukamodel.Request{}, err
				}
				msg.ToolCalls = append(msg.ToolCalls, tukamodel.ToolCall{ID: call.ID, Name: call.Name, Arguments: args})
			}
		}
	}
	return req, nil
}

func (b *Backend) buildAssistantParts(msg tukamodel.Message) ([]*genai.Part, error) {
	// Replay preserved Gemini parts verbatim when available and consistent with
	// msg.ToolCalls so ThoughtSignatures survive multi-turn tool loops intact.
	replayed, replaySigsByCallID := decodeOpaqueParts(msg.RawItems)
	// genai v1.77 rejects Developer API search parts on Vertex input.
	// Keep the envelope intact so a later Developer API replay is lossless.
	if !b.cfg.UseDeveloperAPI {
		replayed = slices.DeleteFunc(replayed, func(p *genai.Part) bool { return p.ToolCall != nil || p.ToolResponse != nil })
	}
	// A historical tool can be filtered by ADK. Keep the positions of
	// the remaining parts, without resurrecting the removed call.
	replayed = slices.DeleteFunc(replayed, func(p *genai.Part) bool {
		return p.FunctionCall != nil && p.FunctionCall.ID != "" && !slices.ContainsFunc(msg.ToolCalls, func(call tukamodel.ToolCall) bool {
			return p.FunctionCall.ID == call.ID && p.FunctionCall.Name == call.Name
		})
	})
	if len(replayed) > 0 && toolCallsMatchParts(msg.ToolCalls, replayed) {
		if msg.SourceNote != "" {
			replayed = append(replayed, genai.NewPartFromText(msg.SourceNote))
		}
		return replayed, nil
	}

	parts := make([]*genai.Part, 0, 1+len(msg.ToolCalls))
	// ADK may have removed calls from the history. Retain independent
	// hosted exchanges without reviving filtered function calls.
	for _, part := range replayed {
		if hostedPart(part) {
			parts = append(parts, part)
		}
	}
	if msg.Content != "" {
		parts = append(parts, genai.NewPartFromText(msg.Content))
	}
	for _, call := range msg.ToolCalls {
		if call.Name == "" {
			return nil, contracts.E(contracts.ErrInvalidArgument, "Gemini function call replay requires tool name", nil)
		}
		var args map[string]any
		if len(call.Arguments) > 0 {
			if err := json.Unmarshal(call.Arguments, &args); err != nil {
				return nil, contracts.E(contracts.ErrInvalidArgument, "invalid Gemini function call arguments JSON", err)
			}
		}
		if args == nil {
			args = map[string]any{}
		}
		part := &genai.Part{
			FunctionCall: &genai.FunctionCall{
				ID:   call.ID,
				Name: call.Name,
				Args: args,
			},
		}
		if sig, ok := replaySigsByCallID[call.ID]; ok && len(sig) > 0 {
			part.ThoughtSignature = append([]byte(nil), sig...)
		}
		parts = append(parts, part)
	}
	return parts, nil
}

func decodeOpaqueParts(raw json.RawMessage) ([]*genai.Part, map[string][]byte) {
	if len(raw) == 0 {
		return nil, nil
	}
	var items []json.RawMessage
	if err := json.Unmarshal(raw, &items); err != nil || len(items) == 0 {
		return nil, nil
	}
	parts := make([]*genai.Part, 0, len(items))
	sigsByCallID := make(map[string][]byte)
	for _, item := range items {
		var env opaquePartEnvelope
		if err := json.Unmarshal(item, &env); err != nil || env.Kind != opaquePartKind || env.Part == nil {
			return nil, nil
		}
		clean := sanitizeReplayPart(env.Part)
		if clean == nil {
			continue
		}
		if clean.FunctionCall != nil && clean.FunctionCall.ID != "" && len(clean.ThoughtSignature) > 0 {
			sigsByCallID[clean.FunctionCall.ID] = append([]byte(nil), clean.ThoughtSignature...)
		}
		parts = append(parts, clean)
	}
	return parts, sigsByCallID
}

func sanitizeReplayPart(part *genai.Part) *genai.Part {
	if part == nil {
		return nil
	}
	cp := *part
	// Vertex AI rejects PartMetadata on input parts.
	cp.PartMetadata = nil
	if len(cp.ThoughtSignature) == 0 && cp.FunctionCall == nil && cp.Text == "" && cp.InlineData == nil && cp.FileData == nil &&
		!hostedPart(&cp) {
		return nil
	}
	return &cp
}

func toolCallsMatchParts(calls []tukamodel.ToolCall, parts []*genai.Part) bool {
	var partCalls []*genai.FunctionCall
	for _, p := range parts {
		if p != nil && p.FunctionCall != nil {
			partCalls = append(partCalls, p.FunctionCall)
		}
	}
	if len(calls) != len(partCalls) {
		return false
	}
	for i := range calls {
		if calls[i].Name != partCalls[i].Name {
			return false
		}
		if calls[i].ID != "" && partCalls[i].ID != "" && calls[i].ID != partCalls[i].ID {
			return false
		}
	}
	return true
}

func (b *Backend) buildToolResponsePart(ctx context.Context, msg tukamodel.Message) (*genai.Part, error) {
	if strings.TrimSpace(msg.Name) == "" {
		return nil, contracts.E(contracts.ErrInvalidArgument, "Gemini tool response requires function name", nil)
	}
	var payload map[string]any
	trimmed := strings.TrimSpace(msg.Content)
	if trimmed != "" {
		if err := json.Unmarshal([]byte(trimmed), &payload); err != nil || payload == nil {
			payload = map[string]any{"output": msg.Content}
		}
	}
	if payload == nil {
		payload = map[string]any{}
	}
	var media []*genai.FunctionResponsePart
	for _, m := range msg.ToolMedia {
		p := &genai.FunctionResponsePart{}
		if b.cfg.UseDeveloperAPI {
			p.MediaProcessing = genai.MediaProcessing(m.MediaProcessing)
		}
		if _, local := localmedia.ParseReference(m.URL); local {
			if b.cfg.MediaReader == nil {
				return nil, contracts.E(contracts.ErrUnavailable, "local media store is not configured", nil)
			}
			data, resolved, err := b.cfg.MediaReader(ctx, m.URL)
			if err != nil {
				return nil, contracts.E(contracts.ErrUnavailable, "read local tool result", err)
			}
			m.Data = data
			if resolved != "" {
				m.MIMEType = resolved
			}
		}
		if len(m.Data) > 0 {
			p.InlineData = &genai.FunctionResponseBlob{Data: m.Data, MIMEType: m.MIMEType, DisplayName: m.Name}
		} else {
			p.FileData = &genai.FunctionResponseFileData{FileURI: m.URL, MIMEType: m.MIMEType, DisplayName: m.Name}
		}
		media = append(media, p)
	}
	return &genai.Part{
		FunctionResponse: &genai.FunctionResponse{
			Parts:    media,
			ID:       msg.ToolCallID,
			Name:     msg.Name,
			Response: payload,
		},
	}, nil
}

func (b *Backend) runStream(
	ctx context.Context,
	touch func(),
	client *genai.Client,
	modelName string,
	contents []*genai.Content,
	genCfg *genai.GenerateContentConfig,
	req tukamodel.Request,
	yield func(tukamodel.StreamEvent, error) bool,
) {
	stream := client.Models.GenerateContentStream(ctx, modelName, contents, genCfg)

	var (
		started            bool
		responseID         string
		responseModel      = modelName
		inThinking         bool
		inText             bool
		toolCallSeq        int
		visibleText        strings.Builder
		lastUsage          *contracts.TokenUsage
		initialInputTokens int64
		sawToolUsage       bool
		modelVersion       string
		finishReason       string
		hasToolCalls       bool
		emittedSearch      bool
		sources            tukamodel.SearchSources
		groundingMetadata  *genai.GroundingMetadata
		rawParts           partAccumulator
	)

	closeThinking := func() bool {
		if !inThinking {
			return true
		}
		inThinking = false
		return yield(tukamodel.StreamEvent{Type: tukamodel.EventThinkingEnd}, nil)
	}
	closeText := func() bool {
		if !inText {
			return true
		}
		inText = false
		return yield(tukamodel.StreamEvent{Type: tukamodel.EventTextEnd}, nil)
	}

	for resp, err := range stream {
		if err != nil {
			if ctx.Err() != nil {
				yield(tukamodel.StreamEvent{}, contracts.ContextError("Gemini stream", ctx.Err()))
				return
			}
			yield(tukamodel.StreamEvent{}, classifyError(err))
			return
		}
		if resp == nil {
			continue
		}
		touch()

		if resp.ResponseID != "" && responseID == "" {
			responseID = resp.ResponseID
		}
		if resp.ModelVersion != "" {
			responseModel = resp.ModelVersion
			modelVersion = resp.ModelVersion
		}
		if !started {
			started = true
			if !yield(tukamodel.StreamEvent{
				Type:       tukamodel.EventResponseStart,
				ResponseID: responseID,
				Model:      responseModel,
			}, nil) {
				return
			}
		}

		if resp.UsageMetadata != nil {
			u := mapUsage(resp.UsageMetadata)
			lastUsage = &u
			sawToolUsage = sawToolUsage || resp.UsageMetadata.ToolUsePromptTokenCount > 0
			if len(req.HostedTools) == 0 && !sawToolUsage {
				initialInputTokens = int64(resp.InitialPromptTokenCount())
			} else {
				initialInputTokens = 0
			}
		}

		if len(resp.Candidates) == 0 || resp.Candidates[0] == nil {
			continue
		}
		cand := resp.Candidates[0]
		if cand.FinishReason != "" && cand.FinishReason != genai.FinishReasonUnspecified {
			finishReason = mapFinishReason(cand.FinishReason)
		}
		if cand.GroundingMetadata != nil {
			groundingMetadata = cand.GroundingMetadata
			for _, chunk := range groundingMetadata.GroundingChunks {
				if chunk != nil && chunk.Web != nil {
					sources.Add(chunk.Web.URI, chunk.Web.Title)
				}
			}
			if !emittedSearch && len(cand.GroundingMetadata.WebSearchQueries) > 0 {
				emittedSearch = true
				searchCallID := "google_search_0"
				if responseID != "" {
					searchCallID = "google_search_" + responseID
				}
				if !yield(tukamodel.StreamEvent{
					Type: tukamodel.EventHostedToolStatus,
					HostedTool: &tukamodel.HostedToolStatus{
						Name:   "web_search",
						CallID: searchCallID,
						Status: "completed",
					},
				}, nil) {
					return
				}
			}
		}

		if cand.Content == nil {
			continue
		}
		for _, part := range cand.Content.Parts {
			if part == nil {
				continue
			}

			switch {
			case part.FunctionCall != nil:
				if !closeThinking() || !closeText() {
					return
				}
				callID := strings.TrimSpace(part.FunctionCall.ID)
				if callID == "" {
					prefix := responseID
					if prefix == "" {
						prefix = "gemini"
					}
					callID = fmt.Sprintf("call_%s_%d", prefix, toolCallSeq)
				}
				toolCallSeq++
				hasToolCalls = true

				args := part.FunctionCall.Args
				if args == nil {
					args = map[string]any{}
				}
				rawArgs, marshalErr := json.Marshal(args)
				if marshalErr != nil {
					yield(tukamodel.StreamEvent{}, contracts.E(contracts.ErrProviderProtocol, "marshal Gemini function call arguments", marshalErr))
					return
				}

				storedPart := *part
				storedPart.PartMetadata = nil
				storedCall := *part.FunctionCall
				storedCall.ID = callID
				storedCall.Args = args
				storedPart.FunctionCall = &storedCall
				rawParts.addPart(&storedPart)

				tc := &tukamodel.ToolCall{
					ID:        callID,
					Name:      part.FunctionCall.Name,
					Arguments: rawArgs,
				}
				if !yield(tukamodel.StreamEvent{Type: tukamodel.EventToolCallStart, ItemID: callID, ToolCall: tc}, nil) {
					return
				}
				if !yield(tukamodel.StreamEvent{Type: tukamodel.EventToolCallEnd, ItemID: callID, ToolCall: tc}, nil) {
					return
				}

			case part.Thought:
				rawParts.addPart(part)
				if part.Text == "" {
					continue
				}
				if !closeText() {
					return
				}
				if !inThinking {
					inThinking = true
					if !yield(tukamodel.StreamEvent{
						Type:    tukamodel.EventThinkingStart,
						RawType: "thought_summary",
					}, nil) {
						return
					}
				}
				if !yield(tukamodel.StreamEvent{
					Type:    tukamodel.EventThinkingDelta,
					Delta:   part.Text,
					RawType: "thought_summary",
				}, nil) {
					return
				}

			case part.Text != "":
				rawParts.addPart(part)
				if !closeThinking() {
					return
				}
				if !inText {
					inText = true
					if !yield(tukamodel.StreamEvent{Type: tukamodel.EventTextStart}, nil) {
						return
					}
				}
				visibleText.WriteString(part.Text)
				if !yield(tukamodel.StreamEvent{Type: tukamodel.EventTextDelta, Delta: part.Text}, nil) {
					return
				}

			case len(part.ThoughtSignature) > 0 || hostedPart(part):
				rawParts.addPart(part)
			}
		}
	}

	if !started {
		if !yield(tukamodel.StreamEvent{
			Type:       tukamodel.EventResponseStart,
			ResponseID: responseID,
			Model:      responseModel,
		}, nil) {
			return
		}
	}
	if !closeThinking() || !closeText() {
		return
	}
	if lastUsage != nil {
		if ctx.Err() != nil || finishReason != "stop" || modelVersion == "" || groundingMetadata != nil {
			initialInputTokens = 0
		}
		if !yield(tukamodel.StreamEvent{Type: tukamodel.EventUsage, Usage: lastUsage, InitialInputTokens: initialInputTokens}, nil) {
			return
		}
	}

	if finishReason == "" {
		if hasToolCalls {
			finishReason = "tool_call"
		} else {
			finishReason = "stop"
		}
	} else if hasToolCalls && finishReason == "stop" {
		finishReason = "tool_call"
	}

	var opaqueItems []json.RawMessage
	if req.Thinking.PreserveItems && rawParts.needsReplay() {
		var encodeErr error
		opaqueItems, encodeErr = rawParts.encodeOpaqueItems()
		if encodeErr != nil {
			yield(tukamodel.StreamEvent{}, contracts.E(contracts.ErrProviderProtocol, "encode Gemini thought continuation parts", encodeErr))
			return
		}
	}

	citations := extractGroundingCitations(groundingMetadata, visibleText.String())
	yield(tukamodel.StreamEvent{
		Type:         tukamodel.EventResponseDone,
		ResponseID:   responseID,
		Model:        responseModel,
		ModelVersion: modelVersion,
		Finish:       &tukamodel.Finish{Reason: finishReason},
		Citations:    citations, SearchSources: sources,
		OpaqueItems: opaqueItems,
	}, nil)
}

type partAccumulator struct {
	parts []*genai.Part
}

func (a *partAccumulator) addPart(part *genai.Part) {
	// Signatures are positional, including an empty trailing part. Only
	// coalesce unsigned text deltas belonging to the same kind of content.
	if len(part.ThoughtSignature) == 0 && part.FunctionCall == nil && !hostedPart(part) {
		if part.Text == "" {
			return
		}
		if len(a.parts) > 0 {
			last := a.parts[len(a.parts)-1]
			if last.Text != "" && last.Thought == part.Thought && len(last.ThoughtSignature) == 0 {
				last.Text += part.Text
				return
			}
		}
	}
	cp := *part
	cp.PartMetadata = nil
	cp.ThoughtSignature = slices.Clone(part.ThoughtSignature)
	a.parts = append(a.parts, &cp)
}

func hostedPart(p *genai.Part) bool {
	return p.ToolCall != nil || p.ToolResponse != nil || p.ExecutableCode != nil || p.CodeExecutionResult != nil
}

func (a *partAccumulator) needsReplay() bool {
	for _, p := range a.parts {
		if p != nil && (len(p.ThoughtSignature) > 0 || hostedPart(p)) {
			return true
		}
	}
	return false
}

func (a *partAccumulator) encodeOpaqueItems() ([]json.RawMessage, error) {
	items := make([]json.RawMessage, 0, len(a.parts))
	for _, p := range a.parts {
		if p == nil {
			continue
		}
		raw, err := json.Marshal(opaquePartEnvelope{Kind: opaquePartKind, Part: p})
		if err != nil {
			return nil, err
		}
		items = append(items, raw)
	}
	return items, nil
}

func mapUsage(u *genai.GenerateContentResponseUsageMetadata) contracts.TokenUsage {
	if u == nil {
		return contracts.TokenUsage{}
	}
	return contracts.TokenUsage{
		InputTokens:     int64(u.PromptTokenCount),
		CacheReadTokens: int64(u.CachedContentTokenCount),
		OutputTokens:    int64(u.CandidatesTokenCount),
		ReasoningTokens: int64(u.ThoughtsTokenCount),
		TotalTokens:     int64(u.TotalTokenCount),
	}.Normalized()
}

func mapFinishReason(reason genai.FinishReason) string {
	switch reason {
	case genai.FinishReasonStop:
		return "stop"
	case genai.FinishReasonMaxTokens:
		return "length"
	case genai.FinishReasonSafety,
		genai.FinishReasonRecitation,
		genai.FinishReasonBlocklist,
		genai.FinishReasonProhibitedContent,
		genai.FinishReasonSPII:
		return "content_filter"
	default:
		return strings.ToLower(string(reason))
	}
}

func extractGroundingCitations(meta *genai.GroundingMetadata, visibleText string) []tukamodel.Citation {
	if meta == nil || len(meta.GroundingSupports) == 0 || len(meta.GroundingChunks) == 0 || visibleText == "" {
		return nil
	}
	type dedupKey struct {
		start int64
		end   int64
		url   string
	}
	seen := make(map[dedupKey]struct{})
	citations := make([]tukamodel.Citation, 0, len(meta.GroundingSupports))
	textBytes := len(visibleText)

	for _, support := range meta.GroundingSupports {
		if support == nil || support.Segment == nil {
			continue
		}
		startByte := int(support.Segment.StartIndex)
		endByte := int(support.Segment.EndIndex)
		if startByte < 0 || endByte <= startByte || endByte > textBytes {
			continue
		}
		startRune := int64(utf8.RuneCountInString(visibleText[:startByte]))
		endRune := int64(utf8.RuneCountInString(visibleText[:endByte]))
		if endRune <= startRune {
			continue
		}
		for _, chunkIdx := range support.GroundingChunkIndices {
			idx := int(chunkIdx)
			if idx < 0 || idx >= len(meta.GroundingChunks) {
				continue
			}
			chunk := meta.GroundingChunks[idx]
			if chunk == nil || chunk.Web == nil {
				continue
			}
			uri := strings.TrimSpace(chunk.Web.URI)
			if uri == "" {
				continue
			}
			key := dedupKey{start: startRune, end: endRune, url: uri}
			if _, exists := seen[key]; exists {
				continue
			}
			seen[key] = struct{}{}
			citations = append(citations, tukamodel.Citation{
				StartIndex: startRune,
				EndIndex:   endRune,
				Title:      strings.TrimSpace(chunk.Web.Title),
				URL:        uri,
			})
		}
	}
	return citations
}

func classifyError(err error) *contracts.Error {
	if err == nil {
		return nil
	}
	var existing *contracts.Error
	if errors.As(err, &existing) {
		return existing
	}

	var apiErr genai.APIError
	if errors.As(err, &apiErr) {
		return classifyAPIError(apiErr.Code, apiErr.Status, apiErr.Message, err)
	}
	var apiErrPtr *genai.APIError
	if errors.As(err, &apiErrPtr) && apiErrPtr != nil {
		return classifyAPIError(apiErrPtr.Code, apiErrPtr.Status, apiErrPtr.Message, err)
	}

	if errors.Is(err, context.DeadlineExceeded) || errors.Is(err, context.Canceled) {
		return contracts.ContextError("Gemini request", err)
	}
	return &contracts.Error{
		Code:      contracts.ErrUnavailable,
		Message:   "Gemini request failed: " + err.Error(),
		Retryable: true,
		Cause:     err,
	}
}

func classifyAPIError(statusCode int, status, message string, cause error) *contracts.Error {
	detail := strings.TrimSpace(message)
	if detail == "" {
		detail = strings.TrimSpace(status)
	}
	if detail == "" {
		detail = fmt.Sprintf("HTTP %d", statusCode)
	}
	prefix := fmt.Sprintf("Gemini API error (%d): %s", statusCode, detail)

	switch statusCode {
	case http.StatusBadRequest:
		return contracts.E(contracts.ErrInvalidArgument, prefix, cause)
	case http.StatusUnauthorized:
		return contracts.E(contracts.ErrAuthRequired, prefix, cause)
	case http.StatusForbidden:
		return contracts.E(contracts.ErrPermissionDenied, prefix, cause)
	case http.StatusNotFound:
		return contracts.E(contracts.ErrInvalidArgument, prefix, cause)
	case http.StatusTooManyRequests:
		return &contracts.Error{
			Code:      contracts.ErrRateLimited,
			Message:   prefix,
			Retryable: true,
			Cause:     cause,
		}
	case http.StatusRequestTimeout, 499, http.StatusInternalServerError, http.StatusBadGateway, http.StatusServiceUnavailable, http.StatusGatewayTimeout:
		return &contracts.Error{
			Code:      contracts.ErrUnavailable,
			Message:   prefix,
			Retryable: true,
			Cause:     cause,
		}
	default:
		return contracts.E(contracts.ErrProviderProtocol, prefix, cause)
	}
}
