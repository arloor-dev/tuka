package main

import (
	"encoding/json"
	"log/slog"
	"os"
	"path/filepath"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/contextcompact"
	"github.com/arloor/tuka/daemon/internal/harness"
	"github.com/arloor/tuka/daemon/internal/localsettings"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/provider/gemini"
	"github.com/arloor/tuka/daemon/internal/model/provider/openairesponses"
	"github.com/arloor/tuka/daemon/internal/openaioauth"
)

func TestLoadConfigLocalCompactionRatioAppliesToAllProviders(t *testing.T) {
	dir := t.TempDir()
	env := map[string]string{
		"OPENAI_API_KEY": "fixture", "DEEPSEEK_API_KEY": "fixture",
		"OPENAI_SERVER_COMPACTION": "true",
		"GROK_API_KEY":             "fixture", "VERTEX_API_KEY": "fixture",
	}
	for _, tc := range []struct {
		name  string
		ratio float64
		want  float64
	}{
		{name: "unset uses harness default"},
		{name: "invalid uses harness default", ratio: 0.96},
		{name: "explicit value is preserved", ratio: 0.95, want: 0.95},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if err := localsettings.SaveFile(filepath.Join(dir, "config.json"), localsettings.FileConfig{
				Context: localsettings.ContextConfig{TriggerRatio: tc.ratio},
			}); err != nil {
				t.Fatal(err)
			}
			cfg, _, err := loadConfig(launchOptions{DataDir: dir, WorkspaceDir: dir, Token: "fixture"},
				func(key string) string { return env[key] }, slog.Default())
			if err != nil {
				t.Fatal(err)
			}
			if len(cfg.Models) != 4 {
				t.Fatalf("models = %d, want 4", len(cfg.Models))
			}
			for _, m := range cfg.Models {
				if !m.EnableLocalCompaction || m.TriggerRatio != tc.want {
					t.Errorf("%s: local=%t ratio=%v, want local=true ratio=%v", m.Provider, m.EnableLocalCompaction, m.TriggerRatio, tc.want)
				}
			}
		})
	}
}

func TestLoadConfigGeminiFromEnvAndFile(t *testing.T) {
	dir := t.TempDir()
	ws := filepath.Join(dir, "ws")

	t.Run("vertex project via env", func(t *testing.T) {
		env := map[string]string{
			"GOOGLE_CLOUD_PROJECT":  "my-gcp-project",
			"GOOGLE_CLOUD_LOCATION": "us-central1",
		}
		cfg, _, err := loadConfig(
			launchOptions{DataDir: dir, WorkspaceDir: ws, Token: "tok"},
			func(k string) string { return env[k] },
			slog.Default(),
		)
		if err != nil {
			t.Fatalf("loadConfig: %v", err)
		}
		if len(cfg.Models) != 1 {
			t.Fatalf("models = %d, want 1", len(cfg.Models))
		}
		m := cfg.Models[0]
		if m.ID != harness.ProviderGemini || m.Provider != harness.ProviderGemini {
			t.Fatalf("unexpected model id/provider: %+v", m)
		}
		if m.Model != gemini.DefaultModel {
			t.Fatalf("default model = %q, want %q", m.Model, gemini.DefaultModel)
		}
		if m.Project != "my-gcp-project" || m.Location != "us-central1" {
			t.Fatalf("project/location = %q/%q", m.Project, m.Location)
		}
		if m.WebSearchModel != harness.ProviderGemini {
			t.Fatalf("WebSearchModel = %q, want gemini", m.WebSearchModel)
		}
		if cfg.HTTP.DefaultModel != harness.ProviderGemini {
			t.Fatalf("DefaultModel = %q, want gemini", cfg.HTTP.DefaultModel)
		}
	})

	t.Run("vertex api key via config file", func(t *testing.T) {
		fileDir := t.TempDir()
		err := localsettings.SaveFile(filepath.Join(fileDir, "config.json"), localsettings.FileConfig{
			DefaultModel: "gemini",
			Gemini: localsettings.ProviderConfig{
				APIKey: "AIza-vertex-express-key",
				Model:  "gemini-4-hydrogen",
			},
		})
		if err != nil {
			t.Fatal(err)
		}
		cfg, _, err := loadConfig(
			launchOptions{DataDir: fileDir, WorkspaceDir: ws, Token: "tok"},
			func(string) string { return "" },
			slog.Default(),
		)
		if err != nil {
			t.Fatalf("loadConfig: %v", err)
		}
		if len(cfg.Models) != 1 || cfg.Models[0].Provider != harness.ProviderGemini || cfg.Models[0].APIKey != "AIza-vertex-express-key" {
			t.Fatalf("unexpected models: %+v", cfg.Models)
		}
		if cfg.Models[0].Location != gemini.DefaultLocation {
			t.Fatalf("location = %q, want %q", cfg.Models[0].Location, gemini.DefaultLocation)
		}
	})
}

func TestLoadConfigGoogleAIStudioUsesOnlyItsOwnProfile(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "config.json")
	file := localsettings.FileConfig{
		UseGoogleAIStudio: true,
		Gemini:            localsettings.ProviderConfig{APIKey: "vertex-key"},
		GoogleAIStudio:    localsettings.ProviderConfig{APIKey: "studio-key", Model: "studio-model"},
	}
	env := map[string]string{
		"VERTEX_API_KEY": "env-vertex-key", "GEMINI_API_KEY": "env-gemini-key",
		"GEMINI_MODEL": "env-model", "GOOGLE_CLOUD_PROJECT": "vertex-project",
		"GOOGLE_CLOUD_LOCATION": "us-central1", "GOOGLE_APPLICATION_CREDENTIALS": "vertex.json",
		"GOOGLE_VERTEX_BASE_URL": "https://vertex-proxy.example",
	}
	opts := launchOptions{DataDir: dir, WorkspaceDir: dir, Token: "tok"}
	if err := localsettings.SaveFile(path, file); err != nil {
		t.Fatal(err)
	}
	cfg, _, err := loadConfig(opts, func(k string) string { return env[k] }, slog.Default())
	if err != nil {
		t.Fatal(err)
	}
	if len(cfg.Models) != 1 {
		t.Fatalf("model count = %d, want 1", len(cfg.Models))
	}
	model := cfg.Models[0]
	if model.ID != harness.ProviderGemini || !model.GeminiAIStudio || model.APIKey != "studio-key" || model.Model != "studio-model" {
		t.Fatal("Gemini runtime did not use the AI Studio profile")
	}
	if model.BaseURL != "" || model.Project != "" || model.Location != "" || model.CredentialsFile != "" {
		t.Fatal("Google AI Studio inherited Vertex AI settings")
	}

	file.GoogleAIStudio.APIKey = ""
	if err := localsettings.SaveFile(path, file); err != nil {
		t.Fatal(err)
	}
	cfg, _, err = loadConfig(opts, func(k string) string { return env[k] }, slog.Default())
	if err != nil {
		t.Fatal(err)
	}
	if len(cfg.Models) != 0 {
		t.Fatal("Google AI Studio without a key fell back to Vertex AI credentials")
	}
}

func TestLoadConfigDeepSeekUsesFlashDespiteLegacyOverrides(t *testing.T) {
	dir := t.TempDir()
	if err := os.WriteFile(filepath.Join(dir, "config.json"), []byte(`{
		"deepseek": {"apiKey": "fixture", "baseUrl": "https://deepseek.example", "model": "deepseek-v4-pro", "visionModel": "old-vision"}
	}`), 0o600); err != nil {
		t.Fatal(err)
	}
	env := map[string]string{"DEEPSEEK_MODEL": "another-model", "DEEPSEEK_VISION_MODEL": "another-vision"}
	cfg, _, err := loadConfig(launchOptions{DataDir: dir, WorkspaceDir: dir, Token: "fixture"},
		func(key string) string { return env[key] }, slog.Default())
	if err != nil {
		t.Fatal(err)
	}
	if len(cfg.Models) != 1 {
		t.Fatalf("model count = %d, want 1", len(cfg.Models))
	}
	model := cfg.Models[0]
	if model.Provider != harness.ProviderDeepSeek || model.Model != "deepseek-flash" || model.BaseURL != "https://deepseek.example" {
		t.Fatalf("unexpected DeepSeek runtime: provider=%q model=%q base=%q", model.Provider, model.Model, model.BaseURL)
	}
}

func TestLoadConfigDefaultModelPrecedence(t *testing.T) {
	ws := filepath.Join(t.TempDir(), "ws")
	baseEnv := map[string]string{
		"DEEPSEEK_API_KEY":   "ds-key",
		"GROK_API_KEY":       "gr-key",
		"TUKA_DEFAULT_MODEL": "deepseek",
	}

	t.Run("uses env as initial fallback when config file has no defaultModel", func(t *testing.T) {
		dir := t.TempDir()
		cfg, _, err := loadConfig(
			launchOptions{DataDir: dir, WorkspaceDir: ws, Token: "tok", Headless: true},
			func(k string) string { return baseEnv[k] },
			slog.Default(),
		)
		if err != nil {
			t.Fatalf("loadConfig: %v", err)
		}
		if cfg.HTTP.DefaultModel != harness.ProviderDeepSeek {
			t.Fatalf("DefaultModel = %q, want deepseek", cfg.HTTP.DefaultModel)
		}
	})

	t.Run("persisted config.json defaultModel overrides TUKA_DEFAULT_MODEL", func(t *testing.T) {
		dir := t.TempDir()
		if err := localsettings.SaveFile(filepath.Join(dir, "config.json"), localsettings.FileConfig{
			DefaultModel: "grok",
		}); err != nil {
			t.Fatal(err)
		}
		cfg, _, err := loadConfig(
			launchOptions{DataDir: dir, WorkspaceDir: ws, Token: "tok", Headless: true},
			func(k string) string { return baseEnv[k] },
			slog.Default(),
		)
		if err != nil {
			t.Fatalf("loadConfig: %v", err)
		}
		if cfg.HTTP.DefaultModel != harness.ProviderGrok {
			t.Fatalf("DefaultModel = %q, want grok", cfg.HTTP.DefaultModel)
		}
	})

	t.Run("falls back to TUKA_DEFAULT_MODEL when persisted defaultModel is unconfigured", func(t *testing.T) {
		dir := t.TempDir()
		if err := localsettings.SaveFile(filepath.Join(dir, "config.json"), localsettings.FileConfig{
			DefaultModel: "openai",
		}); err != nil {
			t.Fatal(err)
		}
		cfg, _, err := loadConfig(
			launchOptions{DataDir: dir, WorkspaceDir: ws, Token: "tok", Headless: true},
			func(k string) string { return baseEnv[k] },
			slog.Default(),
		)
		if err != nil {
			t.Fatalf("loadConfig: %v", err)
		}
		if cfg.HTTP.DefaultModel != harness.ProviderDeepSeek {
			t.Fatalf("DefaultModel = %q, want deepseek", cfg.HTTP.DefaultModel)
		}
	})
}

func TestLoadConfigOpenAIChatGPTOAuthIsolationAndDefaults(t *testing.T) {
	dir := t.TempDir()
	ws := filepath.Join(dir, "ws")
	configPath := filepath.Join(dir, "config.json")
	if err := localsettings.SaveFile(configPath, localsettings.FileConfig{
		OpenAI: localsettings.ProviderConfig{
			AuthMode: localsettings.OpenAIAuthModeChatGPTOAuth,
			APIKey:   "sk-should-not-be-used",
			BaseURL:  "https://evil-proxy.example/v1",
		},
	}); err != nil {
		t.Fatal(err)
	}
	if err := openaioauth.SaveRecord(openaioauth.DefaultStorePath(dir), openaioauth.Record{
		HostID:        "urn:uuid:test-host",
		ClientID:      "oaiapp_test",
		AccessToken:   "at_test",
		RefreshToken:  "rt_test",
		GrantedScopes: []string{"openid", "offline_access", openaioauth.ScopeDirectPlanUsage},
	}); err != nil {
		t.Fatal(err)
	}
	env := map[string]string{
		"OPENAI_API_KEY":                  "sk-env-ignored",
		"OPENAI_BASE_URL":                 "https://env-proxy.example/v1",
		"OPENAI_MODEL":                    "env-model-ignored",
		"OPENAI_SERVER_COMPACTION":        "true",
		"OPENAI_PROMPT_CACHE_DIAGNOSTICS": "true",
	}

	t.Run("local desktop mode uses gpt-6.2-sol and locks official BaseURL", func(t *testing.T) {
		cfg, _, err := loadConfig(
			launchOptions{DataDir: dir, WorkspaceDir: ws, Token: "tok"},
			func(k string) string { return env[k] },
			slog.Default(),
		)
		if err != nil {
			t.Fatalf("loadConfig: %v", err)
		}
		if len(cfg.Models) != 1 {
			t.Fatalf("models = %d, want 1", len(cfg.Models))
		}
		m := cfg.Models[0]
		if !m.OpenAIOAuth || m.APIKey != "" {
			t.Fatalf("expected OpenAIOAuth=true and empty static APIKey, got %+v", m)
		}
		if !m.PromptCacheDiagnostics {
			t.Fatalf("expected PromptCacheDiagnostics=true when OPENAI_PROMPT_CACHE_DIAGNOSTICS=true")
		}
		if m.Model != "gpt-6.2-sol" {
			t.Fatalf("model = %q, want gpt-6.2-sol", m.Model)
		}
		if m.BaseURL != openairesponses.DefaultBaseURL {
			t.Fatalf("BaseURL = %q, want %q", m.BaseURL, openairesponses.DefaultBaseURL)
		}
		if !m.EnableLocalCompaction {
			t.Fatal("SIWC must use local compaction with the legacy environment setting")
		}
	})

	t.Run("headless mode disables ChatGPT OAuth completely", func(t *testing.T) {
		cfg, _, err := loadConfig(
			launchOptions{DataDir: dir, WorkspaceDir: ws, Token: "tok", Headless: true},
			func(k string) string { return env[k] },
			slog.Default(),
		)
		if err != nil {
			t.Fatalf("loadConfig: %v", err)
		}
		if len(cfg.Models) != 0 {
			t.Fatalf("expected no OpenAI model in headless OAuth mode, got %+v", cfg.Models)
		}
	})
	for _, tc := range []struct {
		name, file, model, level string
	}{
		{"legacy OAuth-only", `{"authMode":"chatgpt_oauth","model":"gpt-legacy","thinkingLevel":"low"}`, "gpt-legacy", "low"},
		{"independent OAuth", `{"authMode":"chatgpt_oauth","apiKey":"fixture","model":"gpt-api","thinkingLevel":"off","oauthModel":"gpt-oauth","oauthThinkingLevel":"auto"}`, "gpt-oauth", "auto"},
		{"independent API key", `{"authMode":"api_key","apiKey":"fixture","model":"gpt-api","thinkingLevel":"off","oauthModel":"gpt-oauth","oauthThinkingLevel":"auto"}`, "gpt-api", "off"},
		{"API key settings do not leak into OAuth", `{"authMode":"chatgpt_oauth","apiKey":"fixture","model":"gpt-api","thinkingLevel":"off"}`, openaioauth.DefaultModel, "high"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if err := os.WriteFile(configPath, []byte(`{"openai":`+tc.file+`}`), 0o600); err != nil {
				t.Fatal(err)
			}
			cfg, _, err := loadConfig(launchOptions{DataDir: dir, WorkspaceDir: ws, Token: "fixture"}, nil, slog.Default())
			if err != nil || len(cfg.Models) != 1 {
				t.Fatalf("models = %d, err = %v", len(cfg.Models), err)
			}
			if got := cfg.Models[0]; got.Model != tc.model || string(got.Thinking.Level) != tc.level {
				t.Fatalf("model = %q, level = %q, want %q and %q", got.Model, got.Thinking.Level, tc.model, tc.level)
			}
		})
	}

}

func TestLoadConfigIdleCompactionFromFileAndEnv(t *testing.T) {
	dir := t.TempDir()
	ws := filepath.Join(dir, "ws")

	t.Run("defaults when unset", func(t *testing.T) {
		cfg, _, err := loadConfig(
			launchOptions{DataDir: dir, WorkspaceDir: ws, Token: "tok"},
			func(string) string { return "" },
			slog.Default(),
		)
		if err != nil {
			t.Fatal(err)
		}
		if cfg.IdleCompaction.Enabled ||
			cfg.IdleCompaction.IdleAfter != 20*time.Minute ||
			cfg.IdleCompaction.MinTokens != localsettings.DefaultIdleCompactionMinTokens {
			t.Fatalf("unexpected default IdleCompaction: %+v", cfg.IdleCompaction)
		}
	})

	t.Run("file config and env overrides", func(t *testing.T) {
		if err := localsettings.SaveFile(filepath.Join(dir, "config.json"), localsettings.FileConfig{
			Context: localsettings.ContextConfig{
				IdleCompactionEnabled:   true,
				IdleCompactionMinutes:   30,
				IdleCompactionMinTokens: 60_000,
			},
		}); err != nil {
			t.Fatal(err)
		}
		cfg, _, err := loadConfig(
			launchOptions{DataDir: dir, WorkspaceDir: ws, Token: "tok"},
			func(string) string { return "" },
			slog.Default(),
		)
		if err != nil {
			t.Fatal(err)
		}
		if !cfg.IdleCompaction.Enabled ||
			cfg.IdleCompaction.IdleAfter != 30*time.Minute ||
			cfg.IdleCompaction.MinTokens != 60_000 {
			t.Fatalf("unexpected file IdleCompaction: %+v", cfg.IdleCompaction)
		}

		env := map[string]string{
			"TUKA_IDLE_COMPACTION_ENABLED":    "false",
			"TUKA_IDLE_COMPACTION_MINUTES":    "12",
			"TUKA_IDLE_COMPACTION_MIN_TOKENS": "35000",
		}
		cfg, _, err = loadConfig(
			launchOptions{DataDir: dir, WorkspaceDir: ws, Token: "tok"},
			func(k string) string { return env[k] },
			slog.Default(),
		)
		if err != nil {
			t.Fatal(err)
		}
		if cfg.IdleCompaction.Enabled ||
			cfg.IdleCompaction.IdleAfter != 12*time.Minute ||
			cfg.IdleCompaction.MinTokens != 35_000 {
			t.Fatalf("unexpected env-overridden IdleCompaction: %+v", cfg.IdleCompaction)
		}
	})
}

func TestLoadConfigMemoryEnabled(t *testing.T) {
	dir := t.TempDir()
	options := launchOptions{DataDir: dir, WorkspaceDir: filepath.Join(dir, "ws"), Token: "fixture"}
	for _, tc := range []struct {
		file   bool
		env    string
		expect bool
	}{
		{false, "", false},
		{true, "", true},
		{false, "true", true},
		{true, "false", false},
		{true, "invalid", true},
	} {
		if err := localsettings.SaveFile(filepath.Join(dir, "config.json"), localsettings.FileConfig{
			Memory: localsettings.MemoryConfig{Enabled: tc.file},
		}); err != nil {
			t.Fatal(err)
		}
		cfg, _, err := loadConfig(options, func(key string) string {
			if key == "TUKA_MEMORY_ENABLED" {
				return tc.env
			}
			return ""
		}, slog.Default())
		if err != nil || cfg.Memory.Enabled != tc.expect {
			t.Fatalf("file=%t env=%q memory=%+v err=%v", tc.file, tc.env, cfg.Memory, err)
		}
	}
}

func TestProviderThinkingSettingsReachMainModels(t *testing.T) {
	dir := t.TempDir()
	store, err := localsettings.New(t.Context(), dir, "", nil)
	if err != nil {
		t.Fatal(err)
	}
	var patch localsettings.UpdateRequest
	if err := json.Unmarshal([]byte(`{"deepseek":{"apiKey":"fixture","thinkingLevel":"low"},"grok":{"apiKey":"fixture","thinkingLevel":"medium"},"openai":{"apiKey":"fixture","thinkingLevel":"off"},"gemini":{"apiKey":"fixture","thinkingLevel":"xhigh"},"googleAiStudio":{"apiKey":"fixture","thinkingLevel":"minimal"}}`), &patch); err != nil {
		t.Fatal(err)
	}
	restart, err := store.Update(t.Context(), patch)
	if err != nil || !restart {
		t.Fatalf("restart=%t err=%v", restart, err)
	}
	for _, studio := range []bool{false, true} {
		if _, err := store.Update(t.Context(), localsettings.UpdateRequest{UseGoogleAIStudio: &studio}); err != nil {
			t.Fatal(err)
		}
		cfg, _, err := loadConfig(launchOptions{DataDir: dir, WorkspaceDir: dir, Token: "fixture"}, nil, slog.Default())
		if err != nil || len(cfg.Models) != 4 {
			t.Fatalf("models=%d err=%v", len(cfg.Models), err)
		}
		want := map[string]string{"deepseek": "low", "grok": "medium", "openai": "off", "gemini": "xhigh"}
		if studio {
			want["gemini"] = "minimal"
		}
		for _, m := range cfg.Models {
			if string(m.Thinking.Level) != want[m.Provider] || !m.Thinking.PreserveItems {
				t.Errorf("%s: %+v", m.Provider, m.Thinking)
			}
		}
	}
}

func TestCompactionModeFileAndEnv(t *testing.T) {
	dir := t.TempDir()
	boolPtr := func(v bool) *bool { return &v }
	for _, tc := range []struct {
		file      *bool
		env       string
		retention int
		want      contextcompact.Mode
	}{
		{nil, "", 0, contextcompact.ModeCacheSafeFork},
		{nil, "false", 0, contextcompact.ModeLegacy},
		{nil, "bad", 0, contextcompact.ModeCacheSafeFork},
		{boolPtr(false), "", 0, contextcompact.ModeLegacy},
		{boolPtr(true), "", -1, contextcompact.ModeCacheSafeFork},
		{boolPtr(true), "false", 8, contextcompact.ModeLegacy},
		{boolPtr(false), "1", 5, contextcompact.ModeCacheSafeFork},
		{boolPtr(false), "bad", 0, contextcompact.ModeLegacy},
	} {
		env := map[string]string{"TUKA_COMPACTION_CACHE_SAFE_FORK": tc.env, "OPENAI_API_KEY": "fixture", "DEEPSEEK_API_KEY": "fixture", "GROK_API_KEY": "fixture", "VERTEX_API_KEY": "fixture"}
		if err := localsettings.SaveFile(filepath.Join(dir, "config.json"), localsettings.FileConfig{Context: localsettings.ContextConfig{CacheSafeForkEnabled: tc.file, EventRetentionSize: tc.retention}}); err != nil {
			t.Fatal(err)
		}
		cfg, _, err := loadConfig(launchOptions{DataDir: dir, WorkspaceDir: dir, Token: "fixture"}, func(key string) string { return env[key] }, slog.Default())
		if err != nil || len(cfg.Models) != 4 {
			t.Fatalf("models=%d err=%v", len(cfg.Models), err)
		}
		for _, m := range cfg.Models {
			if m.CompactionMode != tc.want || (m.EventRetentionSize != nil) != (tc.retention > 0) || m.EventRetentionSize != nil && *m.EventRetentionSize != tc.retention {
				t.Errorf("%s mode=%s retention=%v for %+v", m.Provider, m.CompactionMode, m.EventRetentionSize, tc)
			}
		}
	}
}

func TestLoadConfigDeepSeekWebSearchModesAndPriority(t *testing.T) {
	ws := filepath.Join(t.TempDir(), "ws")
	findDeepSeek := func(t *testing.T, models []harness.ModelConfig) harness.ModelConfig {
		t.Helper()
		for _, m := range models {
			if m.Provider == harness.ProviderDeepSeek {
				return m
			}
		}
		t.Fatalf("deepseek model not found in %+v", models)
		return harness.ModelConfig{}
	}

	t.Run("default mode uses deepseek native search and ignores hosted models", func(t *testing.T) {
		dir := t.TempDir()
		cfg, _, err := loadConfig(launchOptions{DataDir: dir, WorkspaceDir: ws, Token: "tok"}, func(k string) string {
			return map[string]string{
				"DEEPSEEK_API_KEY": "ds-key",
				"OPENAI_API_KEY":   "oa-key",
				"VERTEX_API_KEY":   "gm-key",
			}[k]
		}, slog.Default())
		if err != nil {
			t.Fatal(err)
		}
		ds := findDeepSeek(t, cfg.Models)
		if !ds.DeepSeekNativeSearch || ds.WebSearchModel != "" {
			t.Fatalf("expected native search by default, got native=%v model=%q", ds.DeepSeekNativeSearch, ds.WebSearchModel)
		}
	})

	t.Run("hosted mode follows default openai > gemini > grok priority", func(t *testing.T) {
		dir := t.TempDir()
		if err := localsettings.SaveFile(filepath.Join(dir, "config.json"), localsettings.FileConfig{
			DeepSeek: localsettings.ProviderConfig{
				APIKey:        "ds-key",
				WebSearchMode: localsettings.DeepSeekWebSearchModeHosted,
			},
			Grok:   localsettings.ProviderConfig{APIKey: "gr-key"},
			Gemini: localsettings.ProviderConfig{APIKey: "gm-key"},
		}); err != nil {
			t.Fatal(err)
		}
		cfg, _, err := loadConfig(launchOptions{DataDir: dir, WorkspaceDir: ws, Token: "tok"}, nil, slog.Default())
		if err != nil {
			t.Fatal(err)
		}
		ds := findDeepSeek(t, cfg.Models)
		if ds.DeepSeekNativeSearch || ds.WebSearchModel != harness.ProviderGemini {
			t.Fatalf("expected gemini ahead of grok by default priority, got native=%v model=%q", ds.DeepSeekNativeSearch, ds.WebSearchModel)
		}
	})

	t.Run("default unified order falls through deepseek_native > openai > gemini > grok", func(t *testing.T) {
		const id = "responses-1234567890abcdef1234567890abcdef"
		cases := []struct {
			name   string
			env    map[string]string
			native bool
			model  string
		}{
			{
				name:   "all configured picks deepseek native",
				env:    map[string]string{"DEEPSEEK_API_KEY": "ds", "OPENAI_API_KEY": "oa", "VERTEX_API_KEY": "gm", "GROK_API_KEY": "gr"},
				native: true,
			},
			{
				name:  "missing deepseek falls through to openai",
				env:   map[string]string{"OPENAI_API_KEY": "oa", "VERTEX_API_KEY": "gm", "GROK_API_KEY": "gr"},
				model: harness.ProviderOpenAI,
			},
			{
				name:  "missing deepseek and openai falls through to gemini",
				env:   map[string]string{"VERTEX_API_KEY": "gm", "GROK_API_KEY": "gr"},
				model: harness.ProviderGemini,
			},
			{
				name:  "only grok available falls through to grok",
				env:   map[string]string{"GROK_API_KEY": "gr"},
				model: harness.ProviderGrok,
			},
		}
		for _, tc := range cases {
			t.Run(tc.name, func(t *testing.T) {
				dir := t.TempDir()
				c := localsettings.ResponsesConnection{
					ConnectionFields: localsettings.ConnectionFields{ID: id, Name: "router", Model: "org/X", BaseURL: "https://example.invalid/v1"},
					APIKey:           "third-fixture",
				}
				if err := localsettings.SaveFile(filepath.Join(dir, "config.json"), localsettings.FileConfig{ThirdPartyResponses: []localsettings.ResponsesConnection{c}}); err != nil {
					t.Fatal(err)
				}
				cfg, _, err := loadConfig(launchOptions{DataDir: dir, WorkspaceDir: ws, Token: "tok"}, func(k string) string { return tc.env[k] }, slog.Default())
				if err != nil {
					t.Fatal(err)
				}
				var found bool
				for _, m := range cfg.Models {
					if m.ID != id {
						continue
					}
					found = true
					if !m.Thinking.Summary || !m.Thinking.PreserveItems {
						t.Error("third-party main chat must request summaries and preserve replay")
					}
					if m.DeepSeekNativeSearch != tc.native || m.WebSearchModel != tc.model {
						t.Fatalf("got native=%v model=%q, want native=%v model=%q", m.DeepSeekNativeSearch, m.WebSearchModel, tc.native, tc.model)
					}
				}
				if !found {
					t.Fatal("third-party connection not loaded")
				}
			})
		}
	})

	t.Run("custom priority order picks first configured provider", func(t *testing.T) {
		dir := t.TempDir()
		if err := localsettings.SaveFile(filepath.Join(dir, "config.json"), localsettings.FileConfig{
			DeepSeek: localsettings.ProviderConfig{
				APIKey:            "ds-key",
				WebSearchMode:     localsettings.DeepSeekWebSearchModeHosted,
				WebSearchPriority: []string{"gemini", "openai", "grok"},
			},
			Grok:   localsettings.ProviderConfig{APIKey: "gr-key"},
			Gemini: localsettings.ProviderConfig{APIKey: "gm-key"},
			OpenAI: localsettings.ProviderConfig{APIKey: "oa-key"},
		}); err != nil {
			t.Fatal(err)
		}
		cfg, _, err := loadConfig(launchOptions{DataDir: dir, WorkspaceDir: ws, Token: "tok"}, nil, slog.Default())
		if err != nil {
			t.Fatal(err)
		}
		ds := findDeepSeek(t, cfg.Models)
		if ds.DeepSeekNativeSearch || ds.WebSearchModel != harness.ProviderGemini {
			t.Fatalf("expected gemini by custom priority, got native=%v model=%q", ds.DeepSeekNativeSearch, ds.WebSearchModel)
		}
	})

	t.Run("deepseek native mode enables standalone search and ignores hosted models", func(t *testing.T) {
		dir := t.TempDir()
		if err := localsettings.SaveFile(filepath.Join(dir, "config.json"), localsettings.FileConfig{
			DeepSeek: localsettings.ProviderConfig{
				APIKey:        "ds-key",
				WebSearchMode: localsettings.DeepSeekWebSearchModeNative,
			},
			Grok: localsettings.ProviderConfig{APIKey: "gr-key"},
		}); err != nil {
			t.Fatal(err)
		}
		cfg, _, err := loadConfig(launchOptions{DataDir: dir, WorkspaceDir: ws, Token: "tok"}, nil, slog.Default())
		if err != nil {
			t.Fatal(err)
		}
		ds := findDeepSeek(t, cfg.Models)
		if !ds.DeepSeekNativeSearch || ds.WebSearchModel != "" {
			t.Fatalf("expected native search only, got native=%v model=%q", ds.DeepSeekNativeSearch, ds.WebSearchModel)
		}
	})

	t.Run("env overrides mode and priority", func(t *testing.T) {
		dir := t.TempDir()
		if err := localsettings.SaveFile(filepath.Join(dir, "config.json"), localsettings.FileConfig{
			DeepSeek: localsettings.ProviderConfig{
				APIKey:        "ds-key",
				WebSearchMode: localsettings.DeepSeekWebSearchModeNative,
			},
			Grok:   localsettings.ProviderConfig{APIKey: "gr-key"},
			OpenAI: localsettings.ProviderConfig{APIKey: "oa-key"},
		}); err != nil {
			t.Fatal(err)
		}
		env := map[string]string{
			"DEEPSEEK_WEB_SEARCH_MODE":     "hosted_model",
			"DEEPSEEK_WEB_SEARCH_PRIORITY": "openai,grok",
		}
		cfg, _, err := loadConfig(launchOptions{DataDir: dir, WorkspaceDir: ws, Token: "tok"}, func(k string) string { return env[k] }, slog.Default())
		if err != nil {
			t.Fatal(err)
		}
		ds := findDeepSeek(t, cfg.Models)
		if ds.DeepSeekNativeSearch || ds.WebSearchModel != harness.ProviderOpenAI {
			t.Fatalf("expected env-overridden openai hosted search, got native=%v model=%q", ds.DeepSeekNativeSearch, ds.WebSearchModel)
		}
	})
}

func TestOpenCodeGoConflictingLegacySearchAndDefaults(t *testing.T) {
	dir := t.TempDir()
	env := map[string]string{"OPENCODE_API_KEY": "go-fixture", "DEEPSEEK_API_KEY": "ds-fixture", "OPENAI_API_KEY": "oa-fixture", "GROK_API_KEY": "grok-fixture", "TUKA_DEFAULT_MODEL": "opencode-go"}
	for _, tc := range []struct{ mode, want string }{{"", ""}, {"hosted_model", "openai"}} {
		file := localsettings.FileConfig{
			DeepSeek:   localsettings.ProviderConfig{WebSearchMode: "hosted_model"},
			OpenCodeGo: localsettings.ProviderConfig{BaseURL: "https://ignored.invalid", WebSearchMode: tc.mode, WebSearchPriority: []string{"gemini", "openai", "grok"}},
		}
		if err := localsettings.SaveFile(filepath.Join(dir, "config.json"), file); err != nil {
			t.Fatal(err)
		}
		cfg, _, err := loadConfig(launchOptions{DataDir: dir, WorkspaceDir: dir, Token: "fixture"}, func(k string) string { return env[k] }, slog.Default())
		if err != nil {
			t.Fatal(err)
		}
		if cfg.HTTP.DefaultModel != "opencode-go" || len(cfg.Models) != 4 {
			t.Fatal("OpenCode Go not available as independent default")
		}
		for _, m := range cfg.Models {
			switch m.Provider {
			case harness.ProviderDeepSeek:
				if m.WebSearchModel != "openai" || m.DeepSeekNativeSearch {
					t.Error("DeepSeek search preference changed")
				}
			case harness.ProviderOpenCodeGo:
				if m.Thinking.Level != "auto" || !m.Thinking.PreserveItems || !m.Thinking.Summary || m.Model != "deepseek-v4.1-flash" || m.BaseURL != openairesponses.OpenCodeGoBaseURL || m.APIKey != "go-fixture" || m.OpenAIOAuth || len(m.HostedTools) != 0 {
					t.Error("incorrect OpenCode Go profile")
				}
				if m.WebSearchModel != tc.want || m.DeepSeekNativeSearch != (tc.want == "") {
					t.Error("wrong OpenCode Go search selection")
				}
			}
		}
	}
}

func TestPresentationModelsOrder(t *testing.T) {
	models := []harness.ModelConfig{
		{ID: harness.ProviderDeepSeek},
		{ID: harness.ProviderGrok},
		{ID: harness.ProviderOpenAI},
		{ID: harness.ProviderGemini},
		{ID: harness.ProviderOpenCodeGo},
	}
	ordered := presentationModels(models)
	want := []string{
		harness.ProviderOpenAI,
		harness.ProviderDeepSeek,
		harness.ProviderOpenCodeGo,
		harness.ProviderGemini,
		harness.ProviderGrok,
	}
	if len(ordered) != len(want) {
		t.Fatalf("len=%d want=%d", len(ordered), len(want))
	}
	for i, id := range want {
		if ordered[i].ID != id {
			t.Fatalf("ordered[%d]=%q want=%q", i, ordered[i].ID, id)
		}
	}
}

func TestPauseArtifactWritesConfig(t *testing.T) {
	dir := t.TempDir()
	env := map[string]string{"TUKA_PAUSE_ARTIFACT_WRITES": "true"}
	opts := launchOptions{DataDir: dir, WorkspaceDir: dir, Token: "fixture"}
	cfg, _, err := loadConfig(opts, func(k string) string { return env[k] }, slog.Default())
	if err != nil || !cfg.PauseArtifactWrites {
		t.Fatalf("write pause not configured: %v", err)
	}
	env["TUKA_PAUSE_ARTIFACT_WRITES"] = "typo"
	if _, _, err = loadConfig(opts, func(k string) string { return env[k] }, slog.Default()); err == nil {
		t.Fatal("invalid write pause accepted")
	}
}

func TestUnifiedSearchBorrowers(t *testing.T) {
	const id = "responses-1234567890abcdef1234567890abcdef"
	env := map[string]string{"DEEPSEEK_API_KEY": "ds-fixture", "OPENCODE_API_KEY": "go-fixture", "GROK_API_KEY": "grok-fixture", "OPENAI_API_KEY": "oa-fixture", "VERTEX_API_KEY": "gm-fixture", "DEEPSEEK_WEB_SEARCH_MODE": "hosted_model", "DEEPSEEK_WEB_SEARCH_PRIORITY": "gemini,grok,openai"}
	for _, want := range []string{"deepseek_native", "openai", "grok", "gemini", ""} {
		t.Run("source="+want, func(t *testing.T) {
			dir := t.TempDir()
			policy := &localsettings.SearchPolicy{}
			for _, src := range []string{"deepseek_native", "openai", "grok", "gemini"} {
				policy.Sources = append(policy.Sources, localsettings.SearchSource{ID: src, Enabled: src == want || (src == "gemini" && want != "")})
			}
			c := localsettings.ResponsesConnection{ConnectionFields: localsettings.ConnectionFields{ID: id, Name: "router", Model: "org/X", BaseURL: "https://example.invalid/v1"}, APIKey: "third-fixture"}
			if err := localsettings.SaveFile(filepath.Join(dir, "config.json"), localsettings.FileConfig{WebSearch: policy, ThirdPartyResponses: []localsettings.ResponsesConnection{c}}); err != nil {
				t.Fatal(err)
			}
			cfg, _, err := loadConfig(launchOptions{DataDir: dir, WorkspaceDir: dir, Token: "fixture"}, func(k string) string { return env[k] }, slog.Default())
			if err != nil {
				t.Fatal(err)
			}
			count := 0
			for _, m := range cfg.Models {
				got := m.WebSearchModel
				if m.DeepSeekNativeSearch {
					if got != "" {
						t.Fatal("multiple search sources")
					}
					got = "deepseek_native"
				}
				switch m.ID {
				case id, "deepseek", "opencode-go":
					count++
					if got != want {
						t.Errorf("%s: got %s, want %s", m.ID, got, want)
					}
				case harness.ProviderGemini:
					if got != harness.ProviderGemini {
						t.Error("Gemini lost its own search")
					}
				default:
					if got != "" {
						t.Errorf("hosted provider %s borrowing search", m.ID)
					}
				}
			}
			if count != 3 {
				t.Fatalf("only %d borrowers", count)
			}
		})
	}
}

func TestThirdPartyHostedWebSearchSkipsUnifiedSearch(t *testing.T) {
	const id = "responses-abcdef0123456789abcdef0123456789"
	dir := t.TempDir()
	c := localsettings.ResponsesConnection{
		ConnectionFields: localsettings.ConnectionFields{
			ID:          id,
			Name:        "Kimi Code",
			Model:       "kimi-k3.1-pro",
			BaseURL:     "https://api.kimi.ai/coding/v1",
			HostedTools: []tukamodel.HostedToolType{tukamodel.HostedToolWebSearch},
		},
		APIKey: "kimi-fixture",
	}
	if err := localsettings.SaveFile(filepath.Join(dir, "config.json"), localsettings.FileConfig{
		ThirdPartyResponses: []localsettings.ResponsesConnection{c},
	}); err != nil {
		t.Fatal(err)
	}
	env := map[string]string{"DEEPSEEK_API_KEY": "ds-fixture", "OPENAI_API_KEY": "oa-fixture"}
	cfg, _, err := loadConfig(launchOptions{DataDir: dir, WorkspaceDir: dir, Token: "fixture"}, func(k string) string { return env[k] }, slog.Default())
	if err != nil {
		t.Fatal(err)
	}
	for _, m := range cfg.Models {
		if m.ID != id {
			continue
		}
		if len(m.HostedTools) != 1 || m.HostedTools[0].Type != tukamodel.HostedToolWebSearch {
			t.Fatalf("HostedTools = %#v", m.HostedTools)
		}
		if m.WebSearchModel != "" || m.DeepSeekNativeSearch {
			t.Fatalf("hosted web_search connection should not borrow unified search: %+v", m)
		}
		return
	}
	t.Fatal("third-party connection missing from resolved models")
}
