// Package localsettings persists single-user desktop configuration in a local
// 0600 JSON file (<data_dir>/config.json) and dynamic preferences such as
// default_model in SQLite (tuka_app_settings).
package localsettings

import (
	"bytes"
	"cmp"
	"context"
	"crypto/rand"
	"crypto/sha256"
	"database/sql"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"strings"
	"sync"
	"time"

	"github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/provider/deepseek"
	"github.com/arloor/tuka/daemon/internal/model/provider/gemini"
	"github.com/arloor/tuka/daemon/internal/model/provider/grok"
	"github.com/arloor/tuka/daemon/internal/model/provider/openairesponses"
	"github.com/arloor/tuka/daemon/internal/openaioauth"
)

var ErrInvalidThinking = errors.New("不支持的思考等级")
var ErrInvalidDefaultModel = errors.New("不支持的默认模型")
var ErrInvalidWebSearch = errors.New("不支持的联网搜索配置")
var ErrNotFound = errors.New("setting not found")

const (
	KeyDefaultModel             = "default_model"
	KeyModelChoices             = "model_choices"
	OpenAIAuthModeAPIKey        = "api_key"
	OpenAIAuthModeChatGPTOAuth  = "chatgpt_oauth"
	DeepSeekWebSearchModeNative = "deepseek_native"
	DeepSeekWebSearchModeHosted = "hosted_model"
)

var defaultDeepSeekWebSearchPriority = []string{"openai", "gemini", "grok"}

// DefaultDeepSeekWebSearchPriority returns a fresh copy of the default hosted
// web search provider priority order for DeepSeek.
func DefaultDeepSeekWebSearchPriority() []string {
	return append([]string(nil), defaultDeepSeekWebSearchPriority...)
}

// NormalizeDeepSeekWebSearchMode normalizes persisted/request DeepSeek webSearchMode values.
func NormalizeDeepSeekWebSearchMode(mode string) string {
	if strings.EqualFold(strings.TrimSpace(mode), DeepSeekWebSearchModeHosted) {
		return DeepSeekWebSearchModeHosted
	}
	return DeepSeekWebSearchModeNative
}

// ValidateDeepSeekWebSearchMode validates a requested DeepSeek webSearchMode value.
func ValidateDeepSeekWebSearchMode(mode string) (string, error) {
	switch strings.ToLower(strings.TrimSpace(mode)) {
	case "", DeepSeekWebSearchModeNative:
		return DeepSeekWebSearchModeNative, nil
	case DeepSeekWebSearchModeHosted:
		return DeepSeekWebSearchModeHosted, nil
	default:
		return "", ErrInvalidWebSearch
	}
}

// NormalizeDeepSeekWebSearchPriority deduplicates known candidate providers in order
// and appends any missing default candidates.
func NormalizeDeepSeekWebSearchPriority(priority []string) []string {
	out := make([]string, 0, len(defaultDeepSeekWebSearchPriority))
	seen := make(map[string]struct{}, len(defaultDeepSeekWebSearchPriority))
	for _, raw := range priority {
		name := strings.ToLower(strings.TrimSpace(raw))
		if !slices.Contains(defaultDeepSeekWebSearchPriority, name) {
			continue
		}
		if _, dup := seen[name]; dup {
			continue
		}
		seen[name] = struct{}{}
		out = append(out, name)
	}
	for _, fallback := range defaultDeepSeekWebSearchPriority {
		if _, ok := seen[fallback]; !ok {
			out = append(out, fallback)
		}
	}
	return out
}

// ValidateDeepSeekWebSearchPriority validates and normalizes a requested priority list,
// rejecting unknown provider entries.
func ValidateDeepSeekWebSearchPriority(priority []string) ([]string, error) {
	for _, raw := range priority {
		name := strings.ToLower(strings.TrimSpace(raw))
		if !slices.Contains(defaultDeepSeekWebSearchPriority, name) {
			return nil, ErrInvalidWebSearch
		}
	}
	return NormalizeDeepSeekWebSearchPriority(priority), nil
}

// NormalizeOpenAIAuthMode normalizes persisted/request OpenAI authMode values.
func NormalizeOpenAIAuthMode(mode string) string {
	if strings.EqualFold(strings.TrimSpace(mode), OpenAIAuthModeChatGPTOAuth) {
		return OpenAIAuthModeChatGPTOAuth
	}
	return OpenAIAuthModeAPIKey
}

// ProviderConfig holds credentials and tuning for one LLM provider.
type ProviderConfig struct {
	AuthMode        string              `json:"authMode,omitempty"`
	APIKey          string              `json:"apiKey,omitempty"`
	BaseURL         string              `json:"baseUrl,omitempty"`
	Model           string              `json:"model,omitempty"`
	ThinkingLevel   model.ThinkingLevel `json:"thinkingLevel,omitempty"`
	Project         string              `json:"project,omitempty"`
	Location        string              `json:"location,omitempty"`
	CredentialsFile string              `json:"credentialsFile,omitempty"`
	MaxInputTokens  int64               `json:"maxInputTokens,omitempty"`
	MaxOutputTokens int32               `json:"maxOutputTokens,omitempty"`

	OAuthModel         string              `json:"oauthModel,omitempty"`
	OAuthThinkingLevel model.ThinkingLevel `json:"oauthThinkingLevel,omitempty"`

	WebSearchMode     string   `json:"webSearchMode,omitempty"`
	WebSearchPriority []string `json:"webSearchPriority,omitempty"`
}

// MainThinking keeps existing installations on high unless explicitly changed.
func (p ProviderConfig) MainThinking() model.ThinkingLevel {
	switch p.ThinkingLevel {
	case model.ThinkingAuto, model.ThinkingOff, model.ThinkingMinimal, model.ThinkingLow, model.ThinkingMedium, model.ThinkingHigh, model.ThinkingXHigh, model.ThinkingMax:
		return p.ThinkingLevel
	}
	return model.ThinkingHigh
}

func (p ProviderConfig) legacyOAuthModel() bool {
	return p.OAuthModel == "" && p.APIKey == "" && p.BaseURL == ""
}

// OAuthSettings resolves legacy OAuth-only tuning without inheriting API Key tuning.
func (p ProviderConfig) OAuthSettings() (string, model.ThinkingLevel) {
	id, level := strings.TrimSpace(p.OAuthModel), p.OAuthThinkingLevel
	if p.legacyOAuthModel() {
		id = strings.TrimSpace(p.Model)
		level = cmp.Or(level, p.MainThinking())
	}
	return cmp.Or(id, openaioauth.DefaultModel), cmp.Or(level, model.ThinkingHigh)
}

// FeishuConfig holds local Feishu WebSocket channel settings and access controls.
type FeishuConfig struct {
	AppID               string   `json:"appId,omitempty"`
	AppSecret           string   `json:"appSecret,omitempty"`
	AllowUnboundDM      bool     `json:"allowUnboundDm,omitempty"`
	AllowedGroupChatIDs []string `json:"allowedGroupChatIds,omitempty"`
}

// MemoryConfig configures local Markdown long-term memory.
type MemoryConfig struct {
	Enabled bool `json:"enabled"`
}

type MemoryUpdateRequest struct {
	Enabled *bool `json:"enabled,omitempty"`
}

// UnmarshalJSON accepts two retired fields from older clients while keeping
// the settings endpoint strict about all other unknown fields.
func (m *MemoryUpdateRequest) UnmarshalJSON(data []byte) error {
	var patch struct {
		Enabled     *bool           `json:"enabled"`
		LegacyModel json.RawMessage `json:"model"`
		LegacyDelay json.RawMessage `json:"idleSeconds"`
	}
	decoder := json.NewDecoder(bytes.NewReader(data))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(&patch); err != nil {
		return err
	}
	m.Enabled = patch.Enabled
	return nil
}

// TelemetryConfig configures optional APMPlus OTLP export.
type TelemetryConfig struct {
	Endpoint     string `json:"endpoint,omitempty"`
	APIKey       string `json:"apiKey,omitempty"`
	ServiceName  string `json:"serviceName,omitempty"`
	TraceContent *bool  `json:"traceContent,omitempty"`
}

// ContextConfig configures foreground and background idle context compaction.
type ContextConfig struct {
	TriggerRatio            float64 `json:"triggerRatio,omitempty"`
	IdleCompactionEnabled   bool    `json:"idleCompactionEnabled,omitempty"`
	IdleCompactionMinutes   int     `json:"idleCompactionMinutes,omitempty"`
	IdleCompactionMinTokens int     `json:"idleCompactionMinTokens,omitempty"`
}

const (
	DefaultIdleCompactionMinutes   = 20
	MinIdleCompactionMinutes       = 1
	MaxIdleCompactionMinutes       = 1440
	DefaultIdleCompactionMinTokens = 85_000
	MinIdleCompactionMinTokens     = 5_000
	MaxIdleCompactionMinTokens     = 500_000
)

// NormalizeIdleCompactionMinutes clamps configured idle compaction delay minutes
// into the supported range, falling back to DefaultIdleCompactionMinutes when unset.
func NormalizeIdleCompactionMinutes(minutes int) int {
	if minutes <= 0 {
		return DefaultIdleCompactionMinutes
	}
	if minutes < MinIdleCompactionMinutes {
		return MinIdleCompactionMinutes
	}
	if minutes > MaxIdleCompactionMinutes {
		return MaxIdleCompactionMinutes
	}
	return minutes
}

// NormalizeIdleCompactionMinTokens clamps configured minimum context tokens
// into the supported range, falling back to DefaultIdleCompactionMinTokens when unset.
func NormalizeIdleCompactionMinTokens(tokens int) int {
	if tokens <= 0 {
		return DefaultIdleCompactionMinTokens
	}
	if tokens < MinIdleCompactionMinTokens {
		return MinIdleCompactionMinTokens
	}
	if tokens > MaxIdleCompactionMinTokens {
		return MaxIdleCompactionMinTokens
	}
	return tokens
}

// ContextUpdateRequest updates context compaction settings via PUT /api/chat/settings.
type ContextUpdateRequest struct {
	TriggerRatio            *float64 `json:"triggerRatio,omitempty"`
	IdleCompactionEnabled   *bool    `json:"idleCompactionEnabled,omitempty"`
	IdleCompactionMinutes   *int     `json:"idleCompactionMinutes,omitempty"`
	IdleCompactionMinTokens *int     `json:"idleCompactionMinTokens,omitempty"`
}

// RemoteAccessConfig configures optional remote Web/Android access to tukad.
type RemoteAccessConfig struct {
	AllowRemoteTerminal *bool        `json:"allowRemoteTerminal,omitempty"`
	Enabled             bool         `json:"enabled"`
	Addr                string       `json:"addr,omitempty"`
	Token               string       `json:"token,omitempty"`
	PublicBaseURL       string       `json:"publicBaseUrl,omitempty"`
	AllowedOrigins      []string     `json:"allowedOrigins,omitempty"`
	Tunnel              TunnelConfig `json:"tunnel,omitzero"`
}

func (c RemoteAccessConfig) TerminalEnabled() bool {
	return c.AllowRemoteTerminal == nil || *c.AllowRemoteTerminal
}

// RemoteAccessView is the redacted view of RemoteAccessConfig returned to UI.
type RemoteAccessView struct {
	AllowRemoteTerminal *bool       `json:"allowRemoteTerminal,omitempty"`
	Enabled             bool        `json:"enabled"`
	Addr                string      `json:"addr"`
	HasToken            bool        `json:"hasToken"`
	TokenMasked         string      `json:"tokenMasked,omitempty"`
	PublicBaseURL       string      `json:"publicBaseUrl,omitempty"`
	AllowedOrigins      []string    `json:"allowedOrigins"`
	Tunnel              *TunnelView `json:"tunnel,omitempty"`
}

// RemoteAccessUpdateRequest updates remote access settings via PUT /api/chat/settings.
type RemoteAccessUpdateRequest struct {
	AllowRemoteTerminal *bool                `json:"allowRemoteTerminal,omitempty"`
	Enabled             *bool                `json:"enabled,omitempty"`
	Addr                *string              `json:"addr,omitempty"`
	PublicBaseURL       *string              `json:"publicBaseUrl,omitempty"`
	AllowedOrigins      []string             `json:"allowedOrigins,omitempty"`
	HasAllowedOrigins   bool                 `json:"hasAllowedOrigins,omitempty"`
	Tunnel              *TunnelUpdateRequest `json:"tunnel,omitempty"`
}

const DefaultRemoteAddr = "127.0.0.1:18789"

// FileConfig is the full local configuration stored in <data_dir>/config.json.
type FileConfig struct {
	ThirdPartyResponses []ResponsesConnection `json:"thirdPartyResponses,omitempty"`
	WebSearch           *SearchPolicy         `json:"webSearch,omitempty"`
	DefaultModel        string                `json:"defaultModel,omitempty"`
	SubagentModels      SubagentModelsConfig  `json:"subagentModels,omitzero"`
	WorkspaceDir        string                `json:"workspaceDir,omitempty"`
	DeepSeek            ProviderConfig        `json:"deepseek,omitempty"`
	OpenAI              ProviderConfig        `json:"openai,omitempty"`
	OpenCodeGo          ProviderConfig        `json:"opencode-go,omitempty"`
	Grok                ProviderConfig        `json:"grok,omitempty"`
	Gemini              ProviderConfig        `json:"gemini,omitempty"`
	Feishu              FeishuConfig          `json:"feishu,omitempty"`
	Memory              MemoryConfig          `json:"memory,omitempty"`
	Context             ContextConfig         `json:"context,omitempty"`
	Telemetry           TelemetryConfig       `json:"telemetry,omitempty"`
	RemoteAccess        RemoteAccessConfig    `json:"remoteAccess,omitempty"`

	GoogleAIStudio    ProviderConfig `json:"googleAiStudio,omitempty"`
	UseGoogleAIStudio bool           `json:"useGoogleAiStudio,omitempty"`
}

// ProviderView is the redacted view of ProviderConfig returned to desktop UI.
type ProviderView struct {
	ThinkingLevels  []model.ThinkingLevel `json:"thinkingLevels,omitempty"`
	AuthMode        string                `json:"authMode,omitempty"`
	HasAPIKey       bool                  `json:"hasApiKey"`
	APIKeyMasked    string                `json:"apiKeyMasked,omitempty"`
	BaseURL         string                `json:"baseUrl,omitempty"`
	Model           string                `json:"model,omitempty"`
	ThinkingLevel   model.ThinkingLevel   `json:"thinkingLevel,omitempty"`
	Project         string                `json:"project,omitempty"`
	Location        string                `json:"location,omitempty"`
	CredentialsFile string                `json:"credentialsFile,omitempty"`
	MaxInputTokens  int64                 `json:"maxInputTokens,omitempty"`
	MaxOutputTokens int32                 `json:"maxOutputTokens,omitempty"`

	DefaultModel        string                `json:"defaultModel,omitempty"`
	OAuthDefaultModel   string                `json:"oauthDefaultModel,omitempty"`
	OAuthThinkingLevels []model.ThinkingLevel `json:"oauthThinkingLevels,omitempty"`
	OAuthModel          string                `json:"oauthModel,omitempty"`
	OAuthThinkingLevel  model.ThinkingLevel   `json:"oauthThinkingLevel,omitempty"`

	WebSearchMode     string   `json:"webSearchMode,omitempty"`
	WebSearchPriority []string `json:"webSearchPriority,omitempty"`
}

// FeishuView is the redacted view of FeishuConfig returned to desktop UI.
type FeishuView struct {
	AppID               string   `json:"appId,omitempty"`
	HasAppSecret        bool     `json:"hasAppSecret"`
	AppSecretMasked     string   `json:"appSecretMasked,omitempty"`
	AllowUnboundDM      bool     `json:"allowUnboundDm"`
	AllowedGroupChatIDs []string `json:"allowedGroupChatIds"`
}

// PublicView is the secret-redacted settings snapshot served by GET /api/chat/settings.
type PublicView struct {
	ThirdPartyResponses  []ConnectionView     `json:"thirdPartyResponses,omitempty"`
	WebSearch            SearchView           `json:"webSearch,omitempty"`
	EnvironmentOverrides []string             `json:"environmentOverrides,omitempty"`
	Revision             string               `json:"revision,omitempty"`
	DefaultModel         string               `json:"defaultModel"`
	SubagentModels       SubagentModelsConfig `json:"subagentModels,omitzero"`
	WorkspaceDir         string               `json:"workspaceDir"`
	DataDir              string               `json:"dataDir"`
	DeepSeek             ProviderView         `json:"deepseek"`
	OpenAI               ProviderView         `json:"openai"`
	OpenCodeGo           ProviderView         `json:"opencode-go"`
	Grok                 ProviderView         `json:"grok"`
	Gemini               ProviderView         `json:"gemini"`
	Feishu               FeishuView           `json:"feishu"`
	Memory               MemoryConfig         `json:"memory"`
	Context              ContextConfig        `json:"context"`
	Telemetry            TelemetryConfig      `json:"telemetry"`
	RemoteAccess         RemoteAccessView     `json:"remoteAccess"`

	GoogleAIStudio    ProviderView        `json:"googleAiStudio"`
	UseGoogleAIStudio bool                `json:"useGoogleAiStudio"`
	OpenAIOAuth       *openaioauth.Status `json:"openAiOAuth,omitempty"`
}

// UpdateRequest is the partial/full settings update sent by PUT /api/chat/settings.
// Empty secret strings keep the existing stored value; set ClearAPIKey/ClearAppSecret
// to explicitly erase a stored credential.
type UpdateRequest struct {
	ThirdPartyResponses *ConnectionEdits             `json:"thirdPartyResponses,omitempty"`
	WebSearch           *SearchPolicy                `json:"webSearch,omitempty"`
	ExpectedRevision    string                       `json:"-"`
	RemoteEdit          bool                         `json:"-"`
	DefaultModel        *string                      `json:"defaultModel,omitempty"`
	SubagentModels      *SubagentModelsUpdateRequest `json:"subagentModels,omitempty"`
	WorkspaceDir        *string                      `json:"workspaceDir,omitempty"`
	DeepSeek            *ProviderUpdateRequest       `json:"deepseek,omitempty"`
	OpenAI              *ProviderUpdateRequest       `json:"openai,omitempty"`
	OpenCodeGo          *ProviderUpdateRequest       `json:"opencode-go,omitempty"`
	Grok                *ProviderUpdateRequest       `json:"grok,omitempty"`
	Gemini              *ProviderUpdateRequest       `json:"gemini,omitempty"`
	Feishu              *FeishuUpdateRequest         `json:"feishu,omitempty"`
	Memory              *MemoryUpdateRequest         `json:"memory,omitempty"`
	Context             *ContextUpdateRequest        `json:"context,omitempty"`
	RemoteAccess        *RemoteAccessUpdateRequest   `json:"remoteAccess,omitempty"`

	GoogleAIStudio    *ProviderUpdateRequest `json:"googleAiStudio,omitempty"`
	UseGoogleAIStudio *bool                  `json:"useGoogleAiStudio,omitempty"`
}

// HasNonDefaultModelFields reports whether the request mutates any setting other
// than the dynamic default model preference.
func (r UpdateRequest) HasNonDefaultModelFields() bool {
	return r.WorkspaceDir != nil ||
		r.SubagentModels != nil ||
		r.DeepSeek != nil ||
		r.OpenAI != nil ||
		r.OpenCodeGo != nil || r.ThirdPartyResponses != nil || r.WebSearch != nil ||
		r.Grok != nil ||
		r.Gemini != nil ||
		r.Feishu != nil ||
		r.Memory != nil ||
		r.Context != nil ||
		r.RemoteAccess != nil ||
		r.GoogleAIStudio != nil ||
		r.UseGoogleAIStudio != nil
}

type ProviderUpdateRequest struct {
	AuthMode        *string              `json:"authMode,omitempty"`
	APIKey          *string              `json:"apiKey,omitempty"`
	ClearAPIKey     bool                 `json:"clearApiKey,omitempty"`
	BaseURL         *string              `json:"baseUrl,omitempty"`
	Model           *string              `json:"model,omitempty"`
	ThinkingLevel   *model.ThinkingLevel `json:"thinkingLevel,omitempty"`
	Project         *string              `json:"project,omitempty"`
	Location        *string              `json:"location,omitempty"`
	CredentialsFile *string              `json:"credentialsFile,omitempty"`
	MaxInputTokens  *int64               `json:"maxInputTokens,omitempty"`
	MaxOutputTokens *int32               `json:"maxOutputTokens,omitempty"`

	OAuthModel         *string              `json:"oauthModel,omitempty"`
	OAuthThinkingLevel *model.ThinkingLevel `json:"oauthThinkingLevel,omitempty"`

	WebSearchMode     *string   `json:"webSearchMode,omitempty"`
	WebSearchPriority *[]string `json:"webSearchPriority,omitempty"`
}

type FeishuUpdateRequest struct {
	AppID               *string  `json:"appId,omitempty"`
	AppSecret           *string  `json:"appSecret,omitempty"`
	ClearAppSecret      bool     `json:"clearAppSecret,omitempty"`
	AllowUnboundDM      *bool    `json:"allowUnboundDm,omitempty"`
	AllowedGroupChatIDs []string `json:"allowedGroupChatIds,omitempty"`
	HasAllowedGroups    bool     `json:"hasAllowedGroups,omitempty"`
}

// ModelChoice is the effective concrete model and thinking level selected for
// one provider profile. It is persisted in SQLite so headless deployments with
// a read-only config.json can still update model defaults.
type ModelChoice struct {
	Model         string              `json:"model,omitempty"`
	ThinkingLevel model.ThinkingLevel `json:"thinkingLevel,omitempty"`
}

// Store owns <data_dir>/config.json and the tuka_app_settings SQLite table.
type Store struct {
	mu                   sync.RWMutex
	configPath           string
	dataDir              string
	db                   *sql.DB
	modelChoiceMemory    map[string]ModelChoice
	subagentModelsMemory *SubagentModelsConfig
}

const createSettingsTable = `CREATE TABLE IF NOT EXISTS tuka_app_settings (
	key TEXT PRIMARY KEY,
	value TEXT NOT NULL,
	updated_at TEXT NOT NULL
)`

// Migrate creates the tuka_app_settings table idempotently.
func Migrate(ctx context.Context, db *sql.DB) error {
	if db == nil {
		return fmt.Errorf("localsettings database handle is required")
	}
	if _, err := db.ExecContext(ctx, createSettingsTable); err != nil {
		return fmt.Errorf("create tuka_app_settings table: %w", err)
	}
	return nil
}

// New opens or initializes local settings backed by configPath and db.
func New(ctx context.Context, dataDir, configPath string, db *sql.DB) (*Store, error) {
	if strings.TrimSpace(configPath) == "" {
		configPath = filepath.Join(dataDir, "config.json")
	}
	if db != nil {
		if err := Migrate(ctx, db); err != nil {
			return nil, err
		}
	}
	return &Store{
		configPath: configPath,
		dataDir:    dataDir,
		db:         db,
	}, nil
}

// LoadFile reads config.json from disk, returning an empty FileConfig if absent.
func LoadFile(configPath string) (FileConfig, error) {
	raw, err := os.ReadFile(configPath)
	if errors.Is(err, os.ErrNotExist) {
		return FileConfig{}, nil
	}
	if err != nil {
		return FileConfig{}, fmt.Errorf("read config %q: %w", configPath, err)
	}
	if len(strings.TrimSpace(string(raw))) == 0 {
		return FileConfig{}, nil
	}
	var cfg FileConfig
	if err := json.Unmarshal(raw, &cfg); err != nil {
		return FileConfig{}, fmt.Errorf("parse config %q: %w", configPath, err)
	}
	if cfg.WebSearch != nil && !cfg.WebSearch.valid() {
		return FileConfig{}, ErrInvalidWebSearch
	}
	if err := cfg.validateConnections(); err != nil {
		return FileConfig{}, err
	}
	if cfg.SubagentModels, err = NormalizeSubagentModels(cfg.SubagentModels); err != nil {
		return FileConfig{}, err
	}
	return cfg, nil
}

// SaveFile atomically writes config.json with 0600 permissions.
func SaveFile(configPath string, cfg FileConfig) error {
	dir := filepath.Dir(configPath)
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return fmt.Errorf("create config directory: %w", err)
	}
	// DeepSeek always uses Flash; discard model selections left by older versions.
	cfg.DeepSeek.Model = ""
	encoded, err := json.MarshalIndent(cfg, "", "  ")
	if err != nil {
		return fmt.Errorf("encode config: %w", err)
	}
	encoded = append(encoded, '\n')
	tmp, err := os.CreateTemp(dir, ".tuka-config-*")
	if err != nil {
		return fmt.Errorf("create temp config: %w", err)
	}
	tmpPath := tmp.Name()
	if _, err := tmp.Write(encoded); err != nil {
		_ = tmp.Close()
		_ = os.Remove(tmpPath)
		return fmt.Errorf("write temp config: %w", err)
	}
	if err := tmp.Close(); err != nil {
		_ = os.Remove(tmpPath)
		return fmt.Errorf("close temp config: %w", err)
	}
	if err := os.Chmod(tmpPath, 0o600); err != nil {
		_ = os.Remove(tmpPath)
		return fmt.Errorf("chmod temp config: %w", err)
	}
	if err := os.Rename(tmpPath, configPath); err != nil {
		_ = os.Remove(tmpPath)
		return fmt.Errorf("replace config: %w", err)
	}
	return nil
}

// ConfigPath returns the path to config.json.
func (s *Store) ConfigPath() string { return s.configPath }

// Load returns the full local FileConfig merged with dynamic SQLite preferences.
func (s *Store) Load(ctx context.Context) (FileConfig, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	next, err := s.candidateLocked(ctx)
	if err != nil {
		return FileConfig{}, err
	}
	return next.merged(), nil
}

func (next Candidate) merged() FileConfig {
	cfg := next.File
	if next.Default != "" {
		cfg.DefaultModel = next.Default
	}
	if next.SubagentModels != nil {
		cfg.SubagentModels = *next.SubagentModels
	}
	applyModelChoices(&cfg, next.Choices)
	return cfg
}

func (s *Store) readModelChoicesLocked(ctx context.Context) (map[string]ModelChoice, error) {
	choices := make(map[string]ModelChoice)
	raw, err := s.getKV(ctx, KeyModelChoices)
	if err != nil && !errors.Is(err, ErrNotFound) {
		return nil, err
	}
	if strings.TrimSpace(raw) != "" {
		if err := json.Unmarshal([]byte(raw), &choices); err != nil {
			return nil, err
		}
		if choices == nil {
			choices = make(map[string]ModelChoice)
		}
	}
	for source, choice := range s.modelChoiceMemory {
		choices[source] = choice
	}
	return choices, nil
}

func (s *Store) writeModelChoicesLocked(ctx context.Context, choices map[string]ModelChoice) error {
	if len(choices) == 0 {
		s.modelChoiceMemory = nil
		if s.db != nil {
			_, err := s.db.ExecContext(ctx, "DELETE FROM tuka_app_settings WHERE key = ?", KeyModelChoices)
			return err
		}
		return nil
	}
	raw, err := json.Marshal(choices)
	if err != nil {
		return err
	}
	if s.db != nil {
		if err := s.setKV(ctx, KeyModelChoices, string(raw)); err != nil {
			return err
		}
	} else {
		s.modelChoiceMemory = make(map[string]ModelChoice, len(choices))
		for k, v := range choices {
			s.modelChoiceMemory[k] = v
		}
	}
	return nil
}

func applyModelChoices(cfg *FileConfig, choices map[string]ModelChoice) {
	if len(choices) == 0 {
		return
	}
	cfg.ThirdPartyResponses = slices.Clone(cfg.ThirdPartyResponses)
	for i, c := range cfg.ThirdPartyResponses {
		if choice, ok := choices[c.ID]; ok {
			if choice.Model != "" {
				c.Model = choice.Model
			}
			c.ThinkingLevel = cmp.Or(choice.ThinkingLevel, model.ThinkingAuto)
			cfg.ThirdPartyResponses[i] = c
		}
	}
	if choice, ok := choices["deepseek"]; ok {
		cfg.DeepSeek.ThinkingLevel = choice.ThinkingLevel
	}
	if choice, ok := choices["openai"]; ok {
		cfg.OpenAI.Model = strings.TrimSpace(choice.Model)
		cfg.OpenAI.ThinkingLevel = choice.ThinkingLevel
	}
	if choice, ok := choices["openaiOAuth"]; ok {
		cfg.OpenAI.OAuthModel = strings.TrimSpace(choice.Model)
		cfg.OpenAI.OAuthThinkingLevel = choice.ThinkingLevel
	}
	if choice, ok := choices["opencode-go"]; ok {
		cfg.OpenCodeGo.Model = strings.TrimSpace(choice.Model)
		cfg.OpenCodeGo.ThinkingLevel = choice.ThinkingLevel
	}
	if choice, ok := choices["grok"]; ok {
		cfg.Grok.Model = strings.TrimSpace(choice.Model)
		cfg.Grok.ThinkingLevel = choice.ThinkingLevel
	}
	if choice, ok := choices["gemini"]; ok {
		cfg.Gemini.Model = strings.TrimSpace(choice.Model)
		cfg.Gemini.ThinkingLevel = choice.ThinkingLevel
	}
	if choice, ok := choices["googleAiStudio"]; ok {
		cfg.GoogleAIStudio.Model = strings.TrimSpace(choice.Model)
		cfg.GoogleAIStudio.ThinkingLevel = choice.ThinkingLevel
	}
}

// ModelChoice returns the persisted SQLite override for a provider profile.
func (s *Store) ModelChoice(ctx context.Context, source string) (ModelChoice, bool, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	choices, err := s.readModelChoicesLocked(ctx)
	choice, ok := choices[source]
	return choice, ok, err
}

// SetModelChoice persists a provider profile's model and thinking level without
// writing config.json. Empty model/thinking values clear the override.
func (s *Store) SetModelChoice(ctx context.Context, source string, choice ModelChoice) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	choices, err := s.readModelChoicesLocked(ctx)
	if err != nil {
		return err
	}
	if strings.TrimSpace(choice.Model) == "" && choice.ThinkingLevel == "" {
		delete(choices, source)
	} else {
		choices[source] = ModelChoice{
			Model:         strings.TrimSpace(choice.Model),
			ThinkingLevel: choice.ThinkingLevel,
		}
	}
	return s.writeModelChoicesLocked(ctx, choices)
}

func updateLegacyModelOverrides(choices map[string]ModelChoice, req UpdateRequest) bool {
	changed := false
	patch := func(source string, modelField *string, levelField *model.ThinkingLevel) {
		if modelField == nil && levelField == nil {
			return
		}
		choice, ok := choices[source]
		if !ok {
			return
		}
		if modelField != nil && source != "deepseek" {
			nextModel := strings.TrimSpace(*modelField)
			if choice.Model != nextModel {
				choice.Model = nextModel
				if levelField == nil {
					choice.ThinkingLevel = ""
				}
				changed = true
			}
		}
		if levelField != nil && choice.ThinkingLevel != *levelField {
			choice.ThinkingLevel = *levelField
			changed = true
		}
		if strings.TrimSpace(choice.Model) == "" && choice.ThinkingLevel == "" {
			delete(choices, source)
		} else {
			choices[source] = choice
		}
	}
	if p := req.DeepSeek; p != nil {
		patch("deepseek", nil, p.ThinkingLevel)
	}
	if p := req.OpenAI; p != nil {
		patch("openai", p.Model, p.ThinkingLevel)
		patch("openaiOAuth", p.OAuthModel, p.OAuthThinkingLevel)
	}
	if edits := req.ThirdPartyResponses; edits != nil {
		for _, id := range edits.Remove {
			delete(choices, id)
			changed = true
		}
		for _, p := range edits.Update {
			patch(p.ID, p.Model, p.ThinkingLevel)
		}
	}
	if p := req.OpenCodeGo; p != nil {
		patch("opencode-go", p.Model, p.ThinkingLevel)
	}
	if p := req.Grok; p != nil {
		patch("grok", p.Model, p.ThinkingLevel)
	}
	if p := req.Gemini; p != nil {
		patch("gemini", p.Model, p.ThinkingLevel)
	}
	if p := req.GoogleAIStudio; p != nil {
		patch("googleAiStudio", p.Model, p.ThinkingLevel)
	}
	return changed
}

// Public returns the secret-redacted settings view for the desktop UI.
func (s *Store) Public(ctx context.Context, effectiveWorkspace, effectiveDefaultModel string) (PublicView, error) {
	cfg, err := s.Load(ctx)
	if err != nil {
		return PublicView{}, err
	}
	workspace := strings.TrimSpace(cfg.WorkspaceDir)
	if workspace == "" {
		workspace = effectiveWorkspace
	}
	defaultModel := strings.TrimSpace(cfg.DefaultModel)
	if defaultModel == "" {
		defaultModel = effectiveDefaultModel
	}
	groups := cfg.Feishu.AllowedGroupChatIDs
	if groups == nil {
		groups = []string{}
	}
	telemetryView := cfg.Telemetry
	if telemetryView.APIKey != "" {
		telemetryView.APIKey = maskSecret(telemetryView.APIKey)
	}
	remoteAddr := strings.TrimSpace(cfg.RemoteAccess.Addr)
	if remoteAddr == "" {
		remoteAddr = DefaultRemoteAddr
	}
	remoteOrigins := cfg.RemoteAccess.AllowedOrigins
	if remoteOrigins == nil {
		remoteOrigins = []string{}
	}
	tunnelRelayView := strings.TrimSpace(cfg.RemoteAccess.Tunnel.RelayURL)
	if _, err := NormalizeTunnelRelayURL(tunnelRelayView); err != nil {
		tunnelRelayView = ""
	}
	t := cfg.RemoteAccess.Tunnel
	var tunnelInstanceView, tunnelPublicBaseView string
	if _, id, err := t.DeviceKey(); err == nil && id == t.InstanceID {
		tunnelInstanceView = id
		if t.PublicBaseURL == DefaultTunnelPublicBaseURL(tunnelRelayView, id) {
			tunnelPublicBaseView = t.PublicBaseURL
		}
	}
	tunnelToken := strings.TrimSpace(t.AccessToken)
	deepSeek := redactProvider(cfg.DeepSeek)
	deepSeek.Model = deepseek.DefaultModel
	deepSeek.DefaultModel = deepseek.DefaultModel
	deepSeek.WebSearchMode = NormalizeDeepSeekWebSearchMode(cfg.DeepSeek.WebSearchMode)
	deepSeek.WebSearchPriority = NormalizeDeepSeekWebSearchPriority(cfg.DeepSeek.WebSearchPriority)
	openAI := redactProvider(cfg.OpenAI)
	openAI.DefaultModel = cmp.Or(strings.TrimSpace(os.Getenv("OPENAI_MODEL")), openairesponses.DefaultModel)
	openAI.ThinkingLevels = openairesponses.InferredLevels("openai", cmp.Or(strings.TrimSpace(os.Getenv("OPENAI_MODEL")), openAI.Model, openAI.DefaultModel))
	openAI.OAuthDefaultModel = openaioauth.DefaultModel
	oauthID, oauthLevel := cfg.OpenAI.OAuthSettings()
	if cfg.OpenAI.legacyOAuthModel() && NormalizeOpenAIAuthMode(cfg.OpenAI.AuthMode) == OpenAIAuthModeChatGPTOAuth {
		openAI.OAuthModel = cfg.OpenAI.Model
		openAI.OAuthThinkingLevel = oauthLevel
	}
	openAI.OAuthThinkingLevels = openairesponses.InferredLevels("openai", oauthID)
	oc := redactProvider(cfg.OpenCodeGo)
	oc.ThinkingLevel = cmp.Or(oc.ThinkingLevel, model.ThinkingAuto)
	oc.DefaultModel = cmp.Or(strings.TrimSpace(os.Getenv("OPENCODE_MODEL")), openairesponses.OpenCodeGoModel)
	oc.ThinkingLevels = openairesponses.InferredLevels("opencode-go", cmp.Or(oc.Model, oc.DefaultModel))
	oc.WebSearchMode = NormalizeDeepSeekWebSearchMode(cfg.OpenCodeGo.WebSearchMode)
	oc.WebSearchPriority = NormalizeDeepSeekWebSearchPriority(cfg.OpenCodeGo.WebSearchPriority)
	grokView := redactProvider(cfg.Grok)
	grokView.DefaultModel = cmp.Or(strings.TrimSpace(os.Getenv("GROK_MODEL")), grok.DefaultModel)
	grokView.ThinkingLevels = openairesponses.InferredLevels("grok", cmp.Or(strings.TrimSpace(os.Getenv("GROK_MODEL")), grokView.Model, grokView.DefaultModel))
	geminiView := redactProvider(cfg.Gemini)
	geminiView.DefaultModel = cmp.Or(strings.TrimSpace(os.Getenv("GEMINI_MODEL")), gemini.DefaultModel)
	geminiView.ThinkingLevels = gemini.ThinkingLevels(cmp.Or(strings.TrimSpace(os.Getenv("GEMINI_MODEL")), geminiView.Model, geminiView.DefaultModel))
	studio := redactProvider(cfg.GoogleAIStudio)
	studio.DefaultModel = gemini.DefaultModel
	studio.ThinkingLevels = gemini.ThinkingLevels(cmp.Or(studio.Model, studio.DefaultModel))
	deepSeek.ThinkingLevels = openairesponses.DeepSeekProfile().ThinkingLevels
	contextView := cfg.Context
	contextView.IdleCompactionMinutes = NormalizeIdleCompactionMinutes(contextView.IdleCompactionMinutes)
	contextView.IdleCompactionMinTokens = NormalizeIdleCompactionMinTokens(contextView.IdleCompactionMinTokens)
	return PublicView{
		Revision:            configRevision(cfg),
		DefaultModel:        defaultModel,
		SubagentModels:      cfg.SubagentModels,
		WorkspaceDir:        workspace,
		DataDir:             s.dataDir,
		DeepSeek:            deepSeek,
		OpenAI:              openAI,
		Grok:                grokView,
		OpenCodeGo:          oc,
		ThirdPartyResponses: cfg.connectionViews(),
		WebSearch:           cfg.SearchSettings(os.Getenv),
		Gemini:              geminiView,
		Feishu: FeishuView{
			AppID:               cfg.Feishu.AppID,
			HasAppSecret:        strings.TrimSpace(cfg.Feishu.AppSecret) != "",
			AppSecretMasked:     maskSecret(cfg.Feishu.AppSecret),
			AllowUnboundDM:      cfg.Feishu.AllowUnboundDM,
			AllowedGroupChatIDs: groups,
		},
		Memory:    cfg.Memory,
		Context:   contextView,
		Telemetry: telemetryView,
		RemoteAccess: RemoteAccessView{
			AllowRemoteTerminal: new(cfg.RemoteAccess.TerminalEnabled()),
			Enabled:             cfg.RemoteAccess.Enabled,
			Addr:                remoteAddr,
			HasToken:            strings.TrimSpace(cfg.RemoteAccess.Token) != "",
			TokenMasked:         maskSecret(cfg.RemoteAccess.Token),
			PublicBaseURL:       strings.TrimSpace(cfg.RemoteAccess.PublicBaseURL),
			AllowedOrigins:      remoteOrigins,
			Tunnel: &TunnelView{
				Enabled:           cfg.RemoteAccess.Tunnel.Enabled,
				RelayURL:          tunnelRelayView,
				InstanceID:        tunnelInstanceView,
				PublicBaseURL:     tunnelPublicBaseView,
				HasAccessToken:    tunnelToken != "",
				AccessTokenMasked: maskSecret(tunnelToken),
			},
		},

		GoogleAIStudio:    studio,
		UseGoogleAIStudio: cfg.UseGoogleAIStudio,
	}, nil
}

// Update merges changes into config.json and SQLite and reports whether a daemon restart is required.
func (s *Store) Update(ctx context.Context, req UpdateRequest) (bool, error) {
	return s.UpdateWithDefaultCheck(ctx, req, nil)
}

// UpdateWithDefaultCheck validates a requested default before committing any changes.
func (s *Store) UpdateWithDefaultCheck(ctx context.Context, req UpdateRequest, available func(string) bool) (restartRequired bool, err error) {
	return s.UpdatePrepared(ctx, req, available, nil)
}

// UpdatePrepared computes the candidate including SQLite overrides under the
// revision lock. A failed preparation or write never publishes a new runtime.
func (s *Store) UpdatePrepared(ctx context.Context, req UpdateRequest, available func(string) bool, prepare Prepare) (restartRequired bool, err error) {
	for _, p := range []*ProviderUpdateRequest{req.DeepSeek, req.OpenCodeGo} {
		if p == nil {
			continue
		}
		if p.WebSearchMode != nil {
			if _, err := ValidateDeepSeekWebSearchMode(*p.WebSearchMode); err != nil {
				return false, err
			}
		}
		if p.WebSearchPriority != nil {
			if _, err := ValidateDeepSeekWebSearchPriority(*p.WebSearchPriority); err != nil {
				return false, err
			}
		}
	}
	if p := req.OpenAI; p != nil && p.OAuthThinkingLevel != nil {
		if level := *p.OAuthThinkingLevel; level != "" && level != model.ThinkingAuto {
			if _, err := model.MapThinking("openai", level, false); err != nil {
				return false, ErrInvalidThinking
			}
		}
	}
	for _, item := range []struct {
		provider string
		patch    *ProviderUpdateRequest
	}{
		{"deepseek", req.DeepSeek}, {"openai", req.OpenAI}, {"grok_responses", req.Grok}, {"openai", req.OpenCodeGo},
		{"gemini", req.Gemini}, {"gemini", req.GoogleAIStudio},
	} {
		p := item.patch
		if p == nil || p.ThinkingLevel == nil || *p.ThinkingLevel == "" {
			continue
		}
		level := *p.ThinkingLevel
		if item.provider == "deepseek" {
			if !slices.Contains(openairesponses.DeepSeekProfile().ThinkingLevels, level) {
				return false, ErrInvalidThinking
			}
		} else if level != model.ThinkingAuto {
			if _, err := model.MapThinking(item.provider, level, false); err != nil {
				return false, ErrInvalidThinking
			}
		}
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	next, err := s.candidateLocked(ctx)
	if err != nil {
		return false, err
	}
	cfg := next.File
	if next.SubagentModels != nil {
		cfg.SubagentModels = *next.SubagentModels
	}
	if req.RemoteEdit {
		current := next.merged()
		if req.ExpectedRevision == "" || req.ExpectedRevision != configRevision(current) {
			return false, ErrSettingsConflict
		}
		if err := validateRemoteSecrets(cfg, req); err != nil {
			return false, err
		}
	}
	original := cfg
	if req.WebSearch != nil {
		if !req.WebSearch.valid() {
			return false, ErrInvalidWebSearch
		}
		cfg.WebSearch = req.WebSearch
		restartRequired = true
	}
	if cfg.WebSearch != nil {
		for _, p := range []*ProviderUpdateRequest{req.DeepSeek, req.OpenCodeGo} {
			if p != nil && (p.WebSearchMode != nil || p.WebSearchPriority != nil) {
				return false, ErrSearchConflict
			}
		}
	}
	if req.ThirdPartyResponses != nil {
		if err := cfg.editConnections(*req.ThirdPartyResponses); err != nil {
			return false, err
		}
		restartRequired = true
		current := cmp.Or(next.Default, cfg.DefaultModel)
		if model.IsResponsesConnection(current) && cfg.Connection(current).APIKey == "" && req.DefaultModel == nil {
			empty := ""
			req.DefaultModel = &empty
		}
	}
	if req.SubagentModels != nil {
		subChanged, err := applySubagentModelsUpdate(&cfg.SubagentModels, *req.SubagentModels)
		if err != nil {
			return false, err
		}
		if subChanged {
			restartRequired = true
		}
	}
	// Desktop sends all roles together. Clear stale references after applying the
	// patch so a simultaneous reassignment to another connection survives.
	if edits := req.ThirdPartyResponses; edits != nil && len(edits.Remove) > 0 {
		for _, spec := range []*SubagentModelSpec{&cfg.SubagentModels.Coding, &cfg.SubagentModels.Browser, &cfg.SubagentModels.Computer} {
			if slices.Contains(edits.Remove, spec.Provider) {
				*spec = SubagentModelSpec{}
			}
		}
	}
	if req.WorkspaceDir != nil {
		next := strings.TrimSpace(*req.WorkspaceDir)
		if next != cfg.WorkspaceDir {
			cfg.WorkspaceDir = next
			restartRequired = true
		}
	}
	if req.DeepSeek != nil {
		patch := *req.DeepSeek
		patch.Model = nil // Older desktop clients may still send this field.
		if applyProviderUpdate(&cfg.DeepSeek, patch) {
			restartRequired = true
		}
	}
	if req.OpenAI != nil {
		patch := *req.OpenAI
		// Preserve legacy OAuth-only tuning when the two profiles are edited independently.
		separatesProfiles := patch.OAuthModel != nil || patch.OAuthThinkingLevel != nil ||
			(patch.APIKey != nil && strings.TrimSpace(*patch.APIKey) != "") ||
			(patch.BaseURL != nil && strings.TrimSpace(*patch.BaseURL) != "") ||
			(patch.AuthMode != nil && NormalizeOpenAIAuthMode(*patch.AuthMode) != OpenAIAuthModeChatGPTOAuth)
		if separatesProfiles && cfg.OpenAI.legacyOAuthModel() && NormalizeOpenAIAuthMode(cfg.OpenAI.AuthMode) == OpenAIAuthModeChatGPTOAuth &&
			(cfg.OpenAI.Model != "" || cfg.OpenAI.ThinkingLevel != "") {
			cfg.OpenAI.OAuthModel = cfg.OpenAI.Model
			cfg.OpenAI.OAuthThinkingLevel = cmp.Or(cfg.OpenAI.OAuthThinkingLevel, cfg.OpenAI.ThinkingLevel)
			cfg.OpenAI.Model, cfg.OpenAI.ThinkingLevel = "", ""
			restartRequired = true
		}
		if applyProviderUpdate(&cfg.OpenAI, patch) {
			restartRequired = true
		}
	}
	if req.OpenCodeGo != nil {
		patch := *req.OpenCodeGo
		patch.BaseURL = nil // Go subscription credentials only ever go to the fixed gateway.
		if applyProviderUpdate(&cfg.OpenCodeGo, patch) {
			restartRequired = true
		}
	}
	if req.Grok != nil {
		if applyProviderUpdate(&cfg.Grok, *req.Grok) {
			restartRequired = true
		}
	}
	if req.Gemini != nil {
		if applyProviderUpdate(&cfg.Gemini, *req.Gemini) {
			restartRequired = true
		}
	}
	if req.GoogleAIStudio != nil && applyProviderUpdate(&cfg.GoogleAIStudio, *req.GoogleAIStudio) {
		restartRequired = true
	}
	if req.UseGoogleAIStudio != nil && cfg.UseGoogleAIStudio != *req.UseGoogleAIStudio {
		cfg.UseGoogleAIStudio = *req.UseGoogleAIStudio
		restartRequired = true
	}
	if req.Feishu != nil {
		if applyFeishuUpdate(&cfg.Feishu, *req.Feishu) {
			restartRequired = true
		}
	}
	if patch := req.Memory; patch != nil && patch.Enabled != nil && cfg.Memory.Enabled != *patch.Enabled {
		cfg.Memory.Enabled = *patch.Enabled
		restartRequired = true
	}
	if req.Context != nil {
		if applyContextUpdate(&cfg.Context, *req.Context) {
			restartRequired = true
		}
	}
	if req.RemoteAccess != nil {
		if err := applyRemoteAccessConfigUpdate(&cfg, *req.RemoteAccess); err != nil {
			return false, err
		}
	}
	if req.DefaultModel != nil {
		dm := strings.ToLower(strings.TrimSpace(*req.DefaultModel))
		if model.IsResponsesConnection(dm) && cfg.Connection(dm).APIKey == "" {
			return false, ErrInvalidDefaultModel
		}
		if prepare == nil && dm == "" && req.ThirdPartyResponses != nil {
			// Without a live builder the file and optional availability check
			// are the only evidence of a remaining usable connection.
			for _, c := range cfg.ThirdPartyResponses {
				if c.APIKey != "" {
					return false, ErrInvalidDefaultModel
				}
			}
			for id, key := range map[string]string{"deepseek": cfg.DeepSeek.APIKey, "opencode-go": cfg.OpenCodeGo.APIKey, "grok": cfg.Grok.APIKey, "openai": cfg.OpenAI.APIKey, "gemini": cfg.Gemini.APIKey} {
				if key != "" || available != nil && available(id) {
					return false, ErrInvalidDefaultModel
				}
			}
			if cfg.UseGoogleAIStudio && cfg.GoogleAIStudio.APIKey != "" {
				return false, ErrInvalidDefaultModel
			}
		} else if prepare == nil && available != nil && (dm == "" || (!available(dm) && !providerConnectionChanged(dm, original, cfg))) {
			return false, ErrInvalidDefaultModel
		}
		cfg.DefaultModel = dm
	}
	next.File = cfg
	saveSubagents := cfg.SubagentModels != original.SubagentModels
	if saveSubagents {
		subCopy := cfg.SubagentModels
		next.SubagentModels = &subCopy
	}
	if req.DefaultModel != nil {
		next.Default, next.RequireDefault = cfg.DefaultModel, true
	}
	changed := updateLegacyModelOverrides(next.Choices, req)
	var publish func()
	if prepare != nil {
		publish, err = prepare(ctx, next)
		if err != nil {
			return false, err
		}
	}
	if err = s.commitLocked(ctx, next, writes{file: true, choices: changed, defaultModel: req.DefaultModel != nil, subagentModels: saveSubagents}); err != nil {
		return false, err
	}
	if publish != nil {
		publish()
		return cfg.Memory.Enabled != original.Memory.Enabled, nil
	}
	return restartRequired || changed, nil
}

func providerConnectionChanged(provider string, before, after FileConfig) bool {
	if model.IsResponsesConnection(provider) {
		return !reflect.DeepEqual(before.Connection(provider), after.Connection(provider))
	}
	type providerConnection struct {
		AuthMode        string
		APIKey          string
		BaseURL         string
		Project         string
		Location        string
		CredentialsFile string
	}
	connection := func(p ProviderConfig) providerConnection {
		return providerConnection{
			AuthMode:        NormalizeOpenAIAuthMode(p.AuthMode),
			APIKey:          p.APIKey,
			BaseURL:         p.BaseURL,
			Project:         p.Project,
			Location:        p.Location,
			CredentialsFile: p.CredentialsFile,
		}
	}
	switch provider {
	case "deepseek":
		return connection(before.DeepSeek) != connection(after.DeepSeek)
	case "openai":
		return connection(before.OpenAI) != connection(after.OpenAI)
	case "opencode-go":
		return connection(before.OpenCodeGo) != connection(after.OpenCodeGo)
	case "grok":
		return connection(before.Grok) != connection(after.Grok)
	case "gemini":
		if before.UseGoogleAIStudio != after.UseGoogleAIStudio {
			return true
		}
		if after.UseGoogleAIStudio {
			return connection(before.GoogleAIStudio) != connection(after.GoogleAIStudio)
		}
		return connection(before.Gemini) != connection(after.Gemini)
	default:
		return false
	}
}

// Context returns the current ContextConfig with idle compaction defaults applied.
func (s *Store) Context(ctx context.Context) (ContextConfig, error) {
	cfg, err := s.Load(ctx)
	if err != nil {
		return ContextConfig{}, err
	}
	cfg.Context.IdleCompactionMinutes = NormalizeIdleCompactionMinutes(cfg.Context.IdleCompactionMinutes)
	cfg.Context.IdleCompactionMinTokens = NormalizeIdleCompactionMinTokens(cfg.Context.IdleCompactionMinTokens)
	return cfg.Context, nil
}

// RemoteAccess returns the current RemoteAccessConfig (with default addr applied).
func (s *Store) RemoteAccess(ctx context.Context) (RemoteAccessConfig, error) {
	cfg, err := s.Load(ctx)
	if err != nil {
		return RemoteAccessConfig{}, err
	}
	if strings.TrimSpace(cfg.RemoteAccess.Addr) == "" {
		cfg.RemoteAccess.Addr = DefaultRemoteAddr
	}
	return cfg.RemoteAccess, nil
}

// EnsureRemoteToken guarantees a persistent >=32-byte hex remote token exists in config.json.
func (s *Store) EnsureRemoteToken(ctx context.Context) (RemoteAccessConfig, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	cfg, err := LoadFile(s.configPath)
	if err != nil {
		return RemoteAccessConfig{}, err
	}
	changed := false
	if strings.TrimSpace(cfg.RemoteAccess.Addr) == "" {
		cfg.RemoteAccess.Addr = DefaultRemoteAddr
		changed = true
	}
	if len(strings.TrimSpace(cfg.RemoteAccess.Token)) < 32 {
		cfg.RemoteAccess.Token = generateRandomTokenHex(32)
		changed = true
	}
	if changed {
		if err := SaveFile(s.configPath, cfg); err != nil {
			return RemoteAccessConfig{}, err
		}
	}
	return cfg.RemoteAccess, nil
}

// RotateRemoteToken replaces the persisted remote access token with a fresh random value.
func (s *Store) RotateRemoteToken(ctx context.Context) (RemoteAccessConfig, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	cfg, err := LoadFile(s.configPath)
	if err != nil {
		return RemoteAccessConfig{}, err
	}
	if strings.TrimSpace(cfg.RemoteAccess.Addr) == "" {
		cfg.RemoteAccess.Addr = DefaultRemoteAddr
	}
	cfg.RemoteAccess.Token = generateRandomTokenHex(32)
	if err := SaveFile(s.configPath, cfg); err != nil {
		return RemoteAccessConfig{}, err
	}
	return cfg.RemoteAccess, nil
}

func applyContextUpdate(dst *ContextConfig, patch ContextUpdateRequest) (restartRequired bool) {
	if patch.TriggerRatio != nil && *patch.TriggerRatio != dst.TriggerRatio {
		dst.TriggerRatio = *patch.TriggerRatio
		restartRequired = true
	}
	if patch.IdleCompactionEnabled != nil {
		dst.IdleCompactionEnabled = *patch.IdleCompactionEnabled
	}
	if patch.IdleCompactionMinutes != nil {
		dst.IdleCompactionMinutes = NormalizeIdleCompactionMinutes(*patch.IdleCompactionMinutes)
	}
	if patch.IdleCompactionMinTokens != nil {
		dst.IdleCompactionMinTokens = NormalizeIdleCompactionMinTokens(*patch.IdleCompactionMinTokens)
	}
	return restartRequired
}

func generateRandomTokenHex(numBytes int) string {
	b := make([]byte, numBytes)
	_, _ = rand.Read(b)
	return hex.EncodeToString(b)
}

// SetOpenAIAuthMode persists OpenAI's authMode in config.json without touching other fields.
func (s *Store) SetOpenAIAuthMode(ctx context.Context, mode string) (bool, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	cfg, err := LoadFile(s.configPath)
	if err != nil {
		return false, err
	}
	next := NormalizeOpenAIAuthMode(mode)
	prev := NormalizeOpenAIAuthMode(cfg.OpenAI.AuthMode)
	if prev == next && strings.TrimSpace(cfg.OpenAI.AuthMode) == next {
		return false, nil
	}
	cfg.OpenAI.AuthMode = next
	if err := SaveFile(s.configPath, cfg); err != nil {
		return false, err
	}
	return prev != next, nil
}

// DefaultModel implements feishu.DefaultModelResolver.
func (s *Store) DefaultModel(ctx context.Context, _ string) (string, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	if val, err := s.getKV(ctx, KeyDefaultModel); err == nil && strings.TrimSpace(val) != "" {
		return strings.ToLower(strings.TrimSpace(val)), nil
	}
	cfg, err := LoadFile(s.configPath)
	if err != nil {
		return "", err
	}
	dm := strings.ToLower(strings.TrimSpace(cfg.DefaultModel))
	if dm == "" {
		return "", ErrNotFound
	}
	return dm, nil
}

// SetDefaultModel updates only the dynamic default model without requiring a daemon restart.
func (s *Store) SetDefaultModel(ctx context.Context, modelID string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	cfg, err := LoadFile(s.configPath)
	if err != nil {
		return err
	}
	cfg.DefaultModel = strings.ToLower(strings.TrimSpace(modelID))
	return s.commitLocked(ctx, Candidate{File: cfg, Default: cfg.DefaultModel}, writes{file: true, defaultModel: true})
}

// SetDefaultModelOnly persists the dynamic default model exclusively in SQLite
// without touching config.json (used in headless cloud deployments where
// config.json may be absent or mounted read-only).
func (s *Store) SetDefaultModelOnly(ctx context.Context, modelID string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	dm := strings.ToLower(strings.TrimSpace(modelID))
	return s.setKV(ctx, KeyDefaultModel, dm)
}

func (s *Store) getKV(ctx context.Context, key string) (string, error) {
	if s.db == nil {
		return "", ErrNotFound
	}
	var val string
	err := s.db.QueryRowContext(ctx, "SELECT value FROM tuka_app_settings WHERE key = ?", key).Scan(&val)
	if errors.Is(err, sql.ErrNoRows) {
		return "", ErrNotFound
	}
	return val, err
}

const upsertSetting = `
	INSERT INTO tuka_app_settings (key, value, updated_at)
	VALUES (?, ?, ?)
	ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at`

func (s *Store) setKV(ctx context.Context, key, val string) error {
	if s.db == nil {
		return nil
	}
	_, err := s.db.ExecContext(ctx, upsertSetting, key, val, time.Now().UTC().Format(time.RFC3339Nano))
	return err
}

func applyProviderUpdate(dst *ProviderConfig, patch ProviderUpdateRequest) bool {
	changed := false
	if patch.AuthMode != nil {
		val := NormalizeOpenAIAuthMode(*patch.AuthMode)
		if val != NormalizeOpenAIAuthMode(dst.AuthMode) || strings.TrimSpace(dst.AuthMode) != val {
			dst.AuthMode = val
			changed = true
		}
	}
	if patch.ClearAPIKey && dst.APIKey != "" {
		dst.APIKey = ""
		changed = true
	} else if patch.APIKey != nil {
		val := strings.TrimSpace(*patch.APIKey)
		if val != "" && val != dst.APIKey {
			dst.APIKey = val
			changed = true
		}
	}
	if patch.BaseURL != nil {
		val := strings.TrimSpace(*patch.BaseURL)
		if val != dst.BaseURL {
			dst.BaseURL = val
			changed = true
		}
	}
	if patch.Model != nil {
		val := strings.TrimSpace(*patch.Model)
		if val != dst.Model {
			dst.Model = val
			dst.ThinkingLevel = ""
			changed = true
		}
	}
	if patch.ThinkingLevel != nil && *patch.ThinkingLevel != dst.ThinkingLevel {
		dst.ThinkingLevel = *patch.ThinkingLevel
		changed = true
	}
	if patch.OAuthModel != nil {
		if val := strings.TrimSpace(*patch.OAuthModel); val != dst.OAuthModel {
			dst.OAuthModel = val
			dst.OAuthThinkingLevel = ""
			changed = true
		}
	}
	if patch.OAuthThinkingLevel != nil && *patch.OAuthThinkingLevel != dst.OAuthThinkingLevel {
		dst.OAuthThinkingLevel = *patch.OAuthThinkingLevel
		changed = true
	}
	if patch.Project != nil {
		val := strings.TrimSpace(*patch.Project)
		if val != dst.Project {
			dst.Project = val
			changed = true
		}
	}
	if patch.Location != nil {
		val := strings.TrimSpace(*patch.Location)
		if val != dst.Location {
			dst.Location = val
			changed = true
		}
	}
	if patch.CredentialsFile != nil {
		val := strings.TrimSpace(*patch.CredentialsFile)
		if val != dst.CredentialsFile {
			dst.CredentialsFile = val
			changed = true
		}
	}
	if patch.MaxInputTokens != nil && *patch.MaxInputTokens != dst.MaxInputTokens {
		dst.MaxInputTokens = *patch.MaxInputTokens
		changed = true
	}
	if patch.MaxOutputTokens != nil && *patch.MaxOutputTokens != dst.MaxOutputTokens {
		dst.MaxOutputTokens = *patch.MaxOutputTokens
		changed = true
	}
	if patch.WebSearchMode != nil {
		val := NormalizeDeepSeekWebSearchMode(*patch.WebSearchMode)
		if val != NormalizeDeepSeekWebSearchMode(dst.WebSearchMode) {
			changed = true
		}
		dst.WebSearchMode = val
	}
	if patch.WebSearchPriority != nil {
		next := NormalizeDeepSeekWebSearchPriority(*patch.WebSearchPriority)
		prev := NormalizeDeepSeekWebSearchPriority(dst.WebSearchPriority)
		if !slices.Equal(next, prev) {
			changed = true
		}
		dst.WebSearchPriority = next
	}
	return changed
}

func applyFeishuUpdate(dst *FeishuConfig, patch FeishuUpdateRequest) bool {
	changed := false
	if patch.AppID != nil {
		val := strings.TrimSpace(*patch.AppID)
		if val != dst.AppID {
			dst.AppID = val
			changed = true
		}
	}
	if patch.ClearAppSecret && dst.AppSecret != "" {
		dst.AppSecret = ""
		changed = true
	} else if patch.AppSecret != nil {
		val := strings.TrimSpace(*patch.AppSecret)
		if val != "" && val != dst.AppSecret {
			dst.AppSecret = val
			changed = true
		}
	}
	if patch.AllowUnboundDM != nil && *patch.AllowUnboundDM != dst.AllowUnboundDM {
		dst.AllowUnboundDM = *patch.AllowUnboundDM
		changed = true
	}
	if patch.HasAllowedGroups || patch.AllowedGroupChatIDs != nil {
		cleaned := make([]string, 0, len(patch.AllowedGroupChatIDs))
		for _, id := range patch.AllowedGroupChatIDs {
			if trimmed := strings.TrimSpace(id); trimmed != "" {
				cleaned = append(cleaned, trimmed)
			}
		}
		if !slices.Equal(dst.AllowedGroupChatIDs, cleaned) {
			dst.AllowedGroupChatIDs = cleaned
			changed = true
		}
	}
	return changed
}

func redactProvider(p ProviderConfig) ProviderView {
	return ProviderView{
		AuthMode:           p.AuthMode,
		OAuthModel:         p.OAuthModel,
		OAuthThinkingLevel: p.OAuthThinkingLevel,
		HasAPIKey:          strings.TrimSpace(p.APIKey) != "",
		APIKeyMasked:       maskSecret(p.APIKey),
		BaseURL:            p.BaseURL,
		Model:              p.Model,
		ThinkingLevel:      p.ThinkingLevel,
		Project:            p.Project,
		Location:           p.Location,
		CredentialsFile:    p.CredentialsFile,
		MaxInputTokens:     p.MaxInputTokens,
		MaxOutputTokens:    p.MaxOutputTokens,
	}
}

func maskSecret(secret string) string {
	trimmed := strings.TrimSpace(secret)
	if trimmed == "" {
		return ""
	}
	if len(trimmed) <= 6 {
		return "••••••"
	}
	return trimmed[:3] + "••••" + trimmed[len(trimmed)-4:]
}

var ErrSettingsConflict = errors.New("配置已被其他客户端修改，请刷新后再保存")
var ErrRemoteSecret = errors.New("远程更换服务地址或新增目录授权时，请换用不同的新密钥或明确清空旧密钥；环境变量凭据请在目标主机上修改")
var revisionSalt = func() (salt [32]byte) { _, _ = rand.Read(salt[:]); return }()

func configRevision(c FileConfig) string {
	b, _ := json.Marshal(c)
	return fmt.Sprintf("%x", sha256.Sum256(append(revisionSalt[:], b...)))
}
func validateRemoteSecrets(c FileConfig, r UpdateRequest) error {
	if r.ThirdPartyResponses != nil {
		for _, p := range r.ThirdPartyResponses.Update {
			old := c.Connection(p.ID)
			if p.BaseURL != nil {
				if base, err := model.ResponsesBaseURL(*p.BaseURL); err != nil || base != old.BaseURL {
					return ErrRemoteSecret
				}
			}
			catalog := old.CatalogURL
			if p.CatalogURL != nil {
				var err error
				catalog, err = model.ResponsesCatalogURL(*p.CatalogURL)
				if err != nil {
					return ErrConnection
				}
			}
			// A new authenticated destination or enabling sharing on an anonymous
			// catalog must never redirect the stored credential via a remote edit.
			sameOrigin := model.CatalogUsesKey(old.BaseURL, catalog, false)
			sendsKey := sameOrigin || (p.CatalogSendKey != nil && *p.CatalogSendKey)
			alreadyTrusted := catalog == old.CatalogURL && (sameOrigin || old.CatalogSendKey)
			if catalog == "" || !sendsKey || alreadyTrusted || old.APIKey == "" || p.ClearAPIKey {
				continue
			}
			if p.APIKey == nil || strings.TrimSpace(*p.APIKey) == "" || strings.TrimSpace(*p.APIKey) == old.APIKey {
				return ErrRemoteSecret
			}
		}
	}
	for _, item := range []struct {
		patch *ProviderUpdateRequest
		old   ProviderConfig
		env   []string
	}{
		{r.DeepSeek, c.DeepSeek, []string{"DEEPSEEK_API_KEY"}},
		{r.OpenAI, c.OpenAI, []string{"OPENAI_API_KEY"}},
		{r.Grok, c.Grok, []string{"GROK_API_KEY"}},
		{r.Gemini, c.Gemini, []string{"VERTEX_API_KEY", "GOOGLE_APPLICATION_CREDENTIALS", "GEMINI_API_KEY", "GOOGLE_API_KEY"}},
		{r.GoogleAIStudio, c.GoogleAIStudio, []string{"GOOGLE_API_KEY", "GEMINI_API_KEY"}},
		{r.OpenCodeGo, c.OpenCodeGo, []string{"OPENCODE_API_KEY"}},
	} {
		p := item.patch
		if p == nil || p.BaseURL == nil || strings.TrimRight(strings.TrimSpace(*p.BaseURL), "/") == strings.TrimRight(item.old.BaseURL, "/") {
			continue
		}
		for _, env := range item.env {
			if os.Getenv(env) != "" {
				return ErrRemoteSecret
			}
		}
		if item.old.APIKey != "" && !p.ClearAPIKey && (p.APIKey == nil || strings.TrimSpace(*p.APIKey) == "" || *p.APIKey == item.old.APIKey) {
			return ErrRemoteSecret
		}
		if item.old.CredentialsFile != "" && (p.CredentialsFile == nil || *p.CredentialsFile == item.old.CredentialsFile) {
			return ErrRemoteSecret
		}
	}
	if p := r.RemoteAccess; p != nil && p.Tunnel != nil {
		t := p.Tunnel
		old := c.RemoteAccess.Tunnel
		disabling := old.Enabled && t.Enabled != nil && !*t.Enabled
		if !disabling && t.RelayURL != nil && *t.RelayURL != old.RelayURL && old.AccessToken != "" && !t.ClearAccessToken &&
			(t.AccessToken == nil || strings.TrimSpace(*t.AccessToken) == "" || strings.TrimSpace(*t.AccessToken) == strings.TrimSpace(old.AccessToken)) {
			return ErrRemoteSecret
		}
	}
	if p := r.Feishu; p != nil && p.AppID != nil && *p.AppID != c.Feishu.AppID && (os.Getenv("FEISHU_APP_SECRET") != "" || (c.Feishu.AppSecret != "" && !p.ClearAppSecret && (p.AppSecret == nil || strings.TrimSpace(*p.AppSecret) == "" || *p.AppSecret == c.Feishu.AppSecret))) {
		return ErrRemoteSecret
	}
	return nil
}
