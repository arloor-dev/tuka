package localsettings

import (
	"context"
	"database/sql"
	"encoding/json"
	"os"
	"path/filepath"
	"runtime"
	"testing"

	"github.com/glebarez/sqlite"
)

func TestDeepSeekSettingsReportFlashWithoutPersistingAModelOverride(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "config.json")
	if err := os.WriteFile(path, []byte(`{"deepseek":{"apiKey":"fixture","model":"deepseek-v4-pro","visionModel":"old-vision"}}`), 0o600); err != nil {
		t.Fatal(err)
	}
	store, err := New(t.Context(), dir, path, nil)
	if err != nil {
		t.Fatal(err)
	}
	view, err := store.Public(t.Context(), dir, "deepseek")
	if err != nil || !view.DeepSeek.HasAPIKey || view.DeepSeek.Model != "deepseek-flash" {
		t.Fatalf("DeepSeek settings = %+v, err = %v", view.DeepSeek, err)
	}
	legacy := "deepseek-v4-flash"
	restart, err := store.Update(t.Context(), UpdateRequest{DeepSeek: &ProviderUpdateRequest{Model: &legacy}})
	if err != nil || restart {
		t.Fatalf("legacy model update: restart = %v, err = %v", restart, err)
	}
	raw, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	var file struct {
		DeepSeek map[string]json.RawMessage `json:"deepseek"`
	}
	if err := json.Unmarshal(raw, &file); err != nil {
		t.Fatal(err)
	}
	if file.DeepSeek["model"] != nil || file.DeepSeek["visionModel"] != nil || file.DeepSeek["apiKey"] == nil {
		t.Fatal("settings save must drop legacy model overrides and preserve the API key")
	}
}

func TestOpenAIServerCompactionUpdateAndPersistence(t *testing.T) {
	ctx := t.Context()
	dir := t.TempDir()
	db, err := sql.Open(sqlite.DriverName, "file:"+filepath.ToSlash(filepath.Join(dir, "tuka.db")))
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	store, err := New(ctx, dir, filepath.Join(dir, "config.json"), db)
	if err != nil {
		t.Fatal(err)
	}
	for _, step := range []struct {
		request string
		enabled bool
		restart bool
	}{
		{request: `{"openai":{"serverCompaction":true}}`, enabled: true, restart: true},
		{request: `{"openai":{"serverCompaction":true}}`, enabled: true},
		{request: `{"openai":{}}`, enabled: true},
		{request: `{"openai":{"serverCompaction":false}}`, restart: true},
	} {
		var update UpdateRequest
		if err := json.Unmarshal([]byte(step.request), &update); err != nil {
			t.Fatal(err)
		}
		restart, err := store.Update(ctx, update)
		if err != nil || restart != step.restart {
			t.Fatalf("%s: restart = %t, err = %v, want restart = %t", step.request, restart, err, step.restart)
		}
		persisted, err := LoadFile(store.ConfigPath())
		if err != nil {
			t.Fatal(err)
		}
		view, err := store.Public(ctx, dir, "openai")
		if err != nil {
			t.Fatal(err)
		}
		if persisted.OpenAI.ServerCompaction != step.enabled || view.OpenAI.ServerCompaction != step.enabled {
			t.Fatalf("%s: serverCompaction file=%t, view=%t, want %t",
				step.request, persisted.OpenAI.ServerCompaction, view.OpenAI.ServerCompaction, step.enabled)
		}
	}
}

func TestSettingsPersistenceAndRedaction(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	db, err := sql.Open(sqlite.DriverName, "file:"+filepath.ToSlash(filepath.Join(dir, "tuka.db")))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = db.Close() }()

	store, err := New(ctx, dir, filepath.Join(dir, "config.json"), db)
	if err != nil {
		t.Fatal(err)
	}

	apiKey := "sk-secret-1234567890"
	dm := "openai"
	restart, err := store.Update(ctx, UpdateRequest{
		DefaultModel: &dm,
		OpenAI:       &ProviderUpdateRequest{APIKey: &apiKey},
	})
	if err != nil {
		t.Fatal(err)
	}
	if !restart {
		t.Fatalf("expected restartRequired=true when API key changes")
	}

	info, err := os.Stat(store.ConfigPath())
	if err != nil {
		t.Fatal(err)
	}
	if runtime.GOOS != "windows" && info.Mode().Perm() != 0o600 {
		t.Fatalf("config permissions = %o, want 0600", info.Mode().Perm())
	}

	pub, err := store.Public(ctx, "/tmp/ws", "deepseek")
	if err != nil {
		t.Fatal(err)
	}
	if !pub.OpenAI.HasAPIKey || pub.OpenAI.APIKeyMasked == apiKey {
		t.Fatalf("expected redacted API key, got %+v", pub.OpenAI)
	}
	if pub.DefaultModel != "openai" {
		t.Fatalf("defaultModel = %q, want openai", pub.DefaultModel)
	}

	resolved, err := store.DefaultModel(ctx, "local")
	if err != nil || resolved != "openai" {
		t.Fatalf("DefaultModel = %q, %v", resolved, err)
	}

	// Updating defaultModel alone must not require restart.
	dm2 := "deepseek"
	restart, err = store.Update(ctx, UpdateRequest{DefaultModel: &dm2})
	if err != nil {
		t.Fatal(err)
	}
	if restart {
		t.Fatalf("expected restartRequired=false when only defaultModel changes")
	}

	// Gemini GCP Vertex AI settings persist project, location, credentialsFile and redact apiKey.
	gmProject := "my-gcp-project"
	gmLocation := "global"
	gmCreds := "/tmp/sa.json"
	gmModel := "gemini-4-hydrogen"
	gmKey := "AIza-secret-vertex-key-9999"
	restart, err = store.Update(ctx, UpdateRequest{
		Gemini: &ProviderUpdateRequest{
			APIKey:          &gmKey,
			Project:         &gmProject,
			Location:        &gmLocation,
			CredentialsFile: &gmCreds,
			Model:           &gmModel,
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	if !restart {
		t.Fatalf("expected restartRequired=true when Gemini settings change")
	}
	pub, err = store.Public(ctx, "/tmp/ws", "deepseek")
	if err != nil {
		t.Fatal(err)
	}
	if !pub.Gemini.HasAPIKey || pub.Gemini.APIKeyMasked == gmKey {
		t.Fatalf("expected redacted Gemini API key, got %+v", pub.Gemini)
	}
	if pub.Gemini.Project != gmProject || pub.Gemini.Location != gmLocation || pub.Gemini.CredentialsFile != gmCreds || pub.Gemini.Model != gmModel {
		t.Fatalf("unexpected Gemini public view: %+v", pub.Gemini)
	}
	if pub.UseGoogleAIStudio {
		t.Fatal("existing Gemini config must default to Vertex AI")
	}
	vertexView := pub.Gemini
	studioKey, studioModel := "studio-secret-key", "studio-model"
	useStudio := true
	restart, err = store.Update(ctx, UpdateRequest{
		UseGoogleAIStudio: &useStudio,
		GoogleAIStudio:    &ProviderUpdateRequest{APIKey: &studioKey, Model: &studioModel},
	})
	if err != nil || !restart {
		t.Fatalf("enable Studio mode: restart=%t, err=%v", restart, err)
	}
	pub, err = store.Public(ctx, "/tmp/ws", "deepseek")
	if err != nil {
		t.Fatal(err)
	}
	if !pub.UseGoogleAIStudio || pub.Gemini != vertexView ||
		!pub.GoogleAIStudio.HasAPIKey || pub.GoogleAIStudio.APIKeyMasked == studioKey ||
		pub.GoogleAIStudio.Model != studioModel {
		t.Fatal("settings did not preserve and redact the two profiles separately")
	}
	useStudio = false
	restart, err = store.Update(ctx, UpdateRequest{UseGoogleAIStudio: &useStudio})
	if err != nil || !restart {
		t.Fatalf("switch back to Vertex AI: restart=%t, err=%v", restart, err)
	}
	persisted, err := LoadFile(store.ConfigPath())
	if err != nil {
		t.Fatal(err)
	}
	if persisted.UseGoogleAIStudio || persisted.Gemini.APIKey != gmKey || persisted.GoogleAIStudio.APIKey != studioKey {
		t.Fatal("switching back to Vertex AI changed saved Gemini keys")
	}
}

func TestIdleCompactionSettingsPatchPreservesContextFieldsWithoutRestart(t *testing.T) {
	ctx := t.Context()
	dir := t.TempDir()
	db, err := sql.Open(sqlite.DriverName, "file:"+filepath.ToSlash(filepath.Join(dir, "tuka.db")))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = db.Close() }()
	path := filepath.Join(dir, "config.json")
	if err := SaveFile(path, FileConfig{
		Context: ContextConfig{
			TriggerRatio:       0.85,
			EventRetentionSize: 12,
		},
	}); err != nil {
		t.Fatal(err)
	}
	store, err := New(ctx, dir, path, db)
	if err != nil {
		t.Fatal(err)
	}

	pub, err := store.Public(ctx, dir, "openai")
	if err != nil {
		t.Fatal(err)
	}
	if DefaultIdleCompactionMinTokens != 85_000 {
		t.Fatalf("DefaultIdleCompactionMinTokens = %d, want 85000", DefaultIdleCompactionMinTokens)
	}
	if pub.Context.IdleCompactionEnabled ||
		pub.Context.IdleCompactionMinutes != DefaultIdleCompactionMinutes ||
		pub.Context.IdleCompactionMinTokens != DefaultIdleCompactionMinTokens {
		t.Fatalf("unexpected default idle compaction public view: %+v", pub.Context)
	}

	enabled := true
	minutes := 15
	minTokens := 40_000
	restart, err := store.Update(ctx, UpdateRequest{
		Context: &ContextUpdateRequest{
			IdleCompactionEnabled:   &enabled,
			IdleCompactionMinutes:   &minutes,
			IdleCompactionMinTokens: &minTokens,
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	if restart {
		t.Fatal("updating idle compaction fields must not require a daemon restart")
	}

	persisted, err := LoadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	if persisted.Context.TriggerRatio != 0.85 || persisted.Context.EventRetentionSize != 12 {
		t.Fatalf("existing context fields were clobbered: %+v", persisted.Context)
	}
	if !persisted.Context.IdleCompactionEnabled ||
		persisted.Context.IdleCompactionMinutes != 15 ||
		persisted.Context.IdleCompactionMinTokens != 40_000 {
		t.Fatalf("unexpected persisted idle compaction settings: %+v", persisted.Context)
	}

	// Out-of-range values clamp cleanly without restart.
	tooLong := 99999
	tooSmallTokens := 100
	restart, err = store.Update(ctx, UpdateRequest{
		Context: &ContextUpdateRequest{
			IdleCompactionMinutes:   &tooLong,
			IdleCompactionMinTokens: &tooSmallTokens,
		},
	})
	if err != nil || restart {
		t.Fatalf("clamped idle compaction update: restart=%t err=%v", restart, err)
	}
	ctxCfg, err := store.Context(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if ctxCfg.IdleCompactionMinutes != MaxIdleCompactionMinutes ||
		ctxCfg.IdleCompactionMinTokens != MinIdleCompactionMinTokens {
		t.Fatalf("unexpected clamped context config: %+v", ctxCfg)
	}

	// Modifying triggerRatio still requires a restart.
	newRatio := 0.80
	restart, err = store.Update(ctx, UpdateRequest{
		Context: &ContextUpdateRequest{TriggerRatio: &newRatio},
	})
	if err != nil || !restart {
		t.Fatalf("triggerRatio update: restart=%t err=%v, want restart=true", restart, err)
	}
}

func TestMemoryIdleSettingsPatchAndLegacyClients(t *testing.T) {
	dir := t.TempDir()
	store, err := New(t.Context(), dir, filepath.Join(dir, "config.json"), nil)
	if err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		input   string
		want    MemoryConfig
		restart bool
	}{
		{`{"memory":{"enabled":true,"model":"fixture"}}`, MemoryConfig{Enabled: true, Model: "fixture", IdleSeconds: 60}, true},
		{`{"memory":{"idleSeconds":1}}`, MemoryConfig{Enabled: true, Model: "fixture", IdleSeconds: 15}, false},
		{`{"memory":{"idleSeconds":9000}}`, MemoryConfig{Enabled: true, Model: "fixture", IdleSeconds: 3600}, false},
		{`{"memory":{"enabled":true,"model":""}}`, MemoryConfig{Enabled: true, IdleSeconds: 3600}, true},
		{`{"memory":{"idleSeconds":0}}`, MemoryConfig{Enabled: true, IdleSeconds: 60}, false},
		{`{"memory":{"enabled":false}}`, MemoryConfig{IdleSeconds: 60}, true},
	} {
		var req UpdateRequest
		if err := json.Unmarshal([]byte(tc.input), &req); err != nil {
			t.Fatal(err)
		}
		restart, err := store.Update(t.Context(), req)
		if err != nil || restart != tc.restart {
			t.Fatalf("%s restart=%v err=%v", tc.input, restart, err)
		}
		mem, err := store.Memory(t.Context())
		if err != nil || mem != tc.want {
			t.Fatalf("%s memory=%+v want=%+v err=%v", tc.input, mem, tc.want, err)
		}
		view, err := store.Public(t.Context(), dir, "fixture")
		if err != nil || view.Memory != mem {
			t.Fatalf("%s public memory=%+v err=%v", tc.input, view.Memory, err)
		}
	}
}
