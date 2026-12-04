package main

import (
	"log/slog"
	"path/filepath"
	"testing"

	"github.com/arloor/tuka/daemon/internal/harness"
	"github.com/arloor/tuka/daemon/internal/localsettings"
	"github.com/arloor/tuka/daemon/internal/model/provider/gemini"
)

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
