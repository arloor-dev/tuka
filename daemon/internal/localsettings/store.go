// Package localsettings persists single-user desktop configuration in a local
// 0600 JSON file (<data_dir>/config.json) and dynamic preferences such as
// default_model in SQLite (tuka_app_settings).
package localsettings

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"time"
)

var ErrNotFound = errors.New("setting not found")

const (
	KeyDefaultModel = "default_model"
)

// ProviderConfig holds credentials and tuning for one LLM provider.
type ProviderConfig struct {
	APIKey          string `json:"apiKey,omitempty"`
	BaseURL         string `json:"baseUrl,omitempty"`
	Model           string `json:"model,omitempty"`
	VisionModel     string `json:"visionModel,omitempty"`
	Project         string `json:"project,omitempty"`
	Location        string `json:"location,omitempty"`
	CredentialsFile string `json:"credentialsFile,omitempty"`
	MaxInputTokens  int64  `json:"maxInputTokens,omitempty"`
	MaxOutputTokens int32  `json:"maxOutputTokens,omitempty"`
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
	Enabled bool   `json:"enabled"`
	Model   string `json:"model,omitempty"`
}

// TelemetryConfig configures optional APMPlus OTLP export.
type TelemetryConfig struct {
	Endpoint     string `json:"endpoint,omitempty"`
	APIKey       string `json:"apiKey,omitempty"`
	ServiceName  string `json:"serviceName,omitempty"`
	TraceContent *bool  `json:"traceContent,omitempty"`
}

// ContextConfig configures ADK tail-retention context compaction.
type ContextConfig struct {
	TriggerRatio       float64 `json:"triggerRatio,omitempty"`
	EventRetentionSize int     `json:"eventRetentionSize,omitempty"`
}

// FileConfig is the full local configuration stored in <data_dir>/config.json.
type FileConfig struct {
	DefaultModel string          `json:"defaultModel,omitempty"`
	WorkspaceDir string          `json:"workspaceDir,omitempty"`
	DeepSeek     ProviderConfig  `json:"deepseek,omitempty"`
	OpenAI       ProviderConfig  `json:"openai,omitempty"`
	Grok         ProviderConfig  `json:"grok,omitempty"`
	Gemini       ProviderConfig  `json:"gemini,omitempty"`
	Feishu       FeishuConfig    `json:"feishu,omitempty"`
	Memory       MemoryConfig    `json:"memory,omitempty"`
	Context      ContextConfig   `json:"context,omitempty"`
	Telemetry    TelemetryConfig `json:"telemetry,omitempty"`

	GoogleAIStudio    ProviderConfig `json:"googleAiStudio,omitempty"`
	UseGoogleAIStudio bool           `json:"useGoogleAiStudio,omitempty"`
}

// ProviderView is the redacted view of ProviderConfig returned to desktop UI.
type ProviderView struct {
	HasAPIKey       bool   `json:"hasApiKey"`
	APIKeyMasked    string `json:"apiKeyMasked,omitempty"`
	BaseURL         string `json:"baseUrl,omitempty"`
	Model           string `json:"model,omitempty"`
	VisionModel     string `json:"visionModel,omitempty"`
	Project         string `json:"project,omitempty"`
	Location        string `json:"location,omitempty"`
	CredentialsFile string `json:"credentialsFile,omitempty"`
	MaxInputTokens  int64  `json:"maxInputTokens,omitempty"`
	MaxOutputTokens int32  `json:"maxOutputTokens,omitempty"`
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
	DefaultModel string          `json:"defaultModel"`
	WorkspaceDir string          `json:"workspaceDir"`
	DataDir      string          `json:"dataDir"`
	DeepSeek     ProviderView    `json:"deepseek"`
	OpenAI       ProviderView    `json:"openai"`
	Grok         ProviderView    `json:"grok"`
	Gemini       ProviderView    `json:"gemini"`
	Feishu       FeishuView      `json:"feishu"`
	Memory       MemoryConfig    `json:"memory"`
	Context      ContextConfig   `json:"context"`
	Telemetry    TelemetryConfig `json:"telemetry"`

	GoogleAIStudio    ProviderView `json:"googleAiStudio"`
	UseGoogleAIStudio bool         `json:"useGoogleAiStudio"`
}

// UpdateRequest is the partial/full settings update sent by PUT /api/chat/settings.
// Empty secret strings keep the existing stored value; set ClearAPIKey/ClearAppSecret
// to explicitly erase a stored credential.
type UpdateRequest struct {
	DefaultModel *string                `json:"defaultModel,omitempty"`
	WorkspaceDir *string                `json:"workspaceDir,omitempty"`
	DeepSeek     *ProviderUpdateRequest `json:"deepseek,omitempty"`
	OpenAI       *ProviderUpdateRequest `json:"openai,omitempty"`
	Grok         *ProviderUpdateRequest `json:"grok,omitempty"`
	Gemini       *ProviderUpdateRequest `json:"gemini,omitempty"`
	Feishu       *FeishuUpdateRequest   `json:"feishu,omitempty"`
	Memory       *MemoryConfig          `json:"memory,omitempty"`
	Context      *ContextConfig         `json:"context,omitempty"`

	GoogleAIStudio    *ProviderUpdateRequest `json:"googleAiStudio,omitempty"`
	UseGoogleAIStudio *bool                  `json:"useGoogleAiStudio,omitempty"`
}

type ProviderUpdateRequest struct {
	APIKey          *string `json:"apiKey,omitempty"`
	ClearAPIKey     bool    `json:"clearApiKey,omitempty"`
	BaseURL         *string `json:"baseUrl,omitempty"`
	Model           *string `json:"model,omitempty"`
	VisionModel     *string `json:"visionModel,omitempty"`
	Project         *string `json:"project,omitempty"`
	Location        *string `json:"location,omitempty"`
	CredentialsFile *string `json:"credentialsFile,omitempty"`
	MaxInputTokens  *int64  `json:"maxInputTokens,omitempty"`
	MaxOutputTokens *int32  `json:"maxOutputTokens,omitempty"`
}

type FeishuUpdateRequest struct {
	AppID               *string  `json:"appId,omitempty"`
	AppSecret           *string  `json:"appSecret,omitempty"`
	ClearAppSecret      bool     `json:"clearAppSecret,omitempty"`
	AllowUnboundDM      *bool    `json:"allowUnboundDm,omitempty"`
	AllowedGroupChatIDs []string `json:"allowedGroupChatIds,omitempty"`
	HasAllowedGroups    bool     `json:"hasAllowedGroups,omitempty"`
}

// Store owns <data_dir>/config.json and the tuka_app_settings SQLite table.
type Store struct {
	mu         sync.RWMutex
	configPath string
	dataDir    string
	db         *sql.DB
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
	return cfg, nil
}

// SaveFile atomically writes config.json with 0600 permissions.
func SaveFile(configPath string, cfg FileConfig) error {
	dir := filepath.Dir(configPath)
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return fmt.Errorf("create config directory: %w", err)
	}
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
	cfg, err := LoadFile(s.configPath)
	if err != nil {
		return FileConfig{}, err
	}
	if dm, err := s.getKV(ctx, KeyDefaultModel); err == nil && dm != "" {
		cfg.DefaultModel = dm
	}
	return cfg, nil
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
	return PublicView{
		DefaultModel: defaultModel,
		WorkspaceDir: workspace,
		DataDir:      s.dataDir,
		DeepSeek:     redactProvider(cfg.DeepSeek),
		OpenAI:       redactProvider(cfg.OpenAI),
		Grok:         redactProvider(cfg.Grok),
		Gemini:       redactProvider(cfg.Gemini),
		Feishu: FeishuView{
			AppID:               cfg.Feishu.AppID,
			HasAppSecret:        strings.TrimSpace(cfg.Feishu.AppSecret) != "",
			AppSecretMasked:     maskSecret(cfg.Feishu.AppSecret),
			AllowUnboundDM:      cfg.Feishu.AllowUnboundDM,
			AllowedGroupChatIDs: groups,
		},
		Memory:    cfg.Memory,
		Context:   cfg.Context,
		Telemetry: telemetryView,

		GoogleAIStudio:    redactProvider(cfg.GoogleAIStudio),
		UseGoogleAIStudio: cfg.UseGoogleAIStudio,
	}, nil
}

// Update merges changes into config.json and SQLite and reports whether a daemon restart is required.
func (s *Store) Update(ctx context.Context, req UpdateRequest) (restartRequired bool, err error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	cfg, err := LoadFile(s.configPath)
	if err != nil {
		return false, err
	}
	if req.DefaultModel != nil {
		dm := strings.ToLower(strings.TrimSpace(*req.DefaultModel))
		cfg.DefaultModel = dm
		if err := s.setKV(ctx, KeyDefaultModel, dm); err != nil {
			return false, err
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
		if applyProviderUpdate(&cfg.DeepSeek, *req.DeepSeek) {
			restartRequired = true
		}
	}
	if req.OpenAI != nil {
		if applyProviderUpdate(&cfg.OpenAI, *req.OpenAI) {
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
	if req.Memory != nil {
		if cfg.Memory != *req.Memory {
			cfg.Memory = *req.Memory
			restartRequired = true
		}
	}
	if req.Context != nil {
		if cfg.Context != *req.Context {
			cfg.Context = *req.Context
			restartRequired = true
		}
	}
	if err := SaveFile(s.configPath, cfg); err != nil {
		return false, err
	}
	return restartRequired, nil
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
	dm := strings.ToLower(strings.TrimSpace(modelID))
	if err := s.setKV(ctx, KeyDefaultModel, dm); err != nil {
		return err
	}
	cfg, err := LoadFile(s.configPath)
	if err != nil {
		return err
	}
	cfg.DefaultModel = dm
	return SaveFile(s.configPath, cfg)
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

func (s *Store) setKV(ctx context.Context, key, val string) error {
	if s.db == nil {
		return nil
	}
	_, err := s.db.ExecContext(ctx, `
		INSERT INTO tuka_app_settings (key, value, updated_at)
		VALUES (?, ?, ?)
		ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at`,
		key, val, time.Now().UTC().Format(time.RFC3339Nano),
	)
	return err
}

func applyProviderUpdate(dst *ProviderConfig, patch ProviderUpdateRequest) bool {
	changed := false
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
			changed = true
		}
	}
	if patch.VisionModel != nil {
		val := strings.TrimSpace(*patch.VisionModel)
		if val != dst.VisionModel {
			dst.VisionModel = val
			changed = true
		}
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
		dst.AllowedGroupChatIDs = cleaned
		changed = true
	}
	return changed
}

func redactProvider(p ProviderConfig) ProviderView {
	return ProviderView{
		HasAPIKey:       strings.TrimSpace(p.APIKey) != "",
		APIKeyMasked:    maskSecret(p.APIKey),
		BaseURL:         p.BaseURL,
		Model:           p.Model,
		VisionModel:     p.VisionModel,
		Project:         p.Project,
		Location:        p.Location,
		CredentialsFile: p.CredentialsFile,
		MaxInputTokens:  p.MaxInputTokens,
		MaxOutputTokens: p.MaxOutputTokens,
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
