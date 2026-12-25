package localsettings

import (
	"context"
	"database/sql"
	"encoding/json"
	"os"
	"path/filepath"
	"reflect"
	"runtime"
	"slices"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/model"
	"gorm.io/driver/sqlite"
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

func TestLoadLegacyOpenAIConfig(t *testing.T) {
	path := filepath.Join(t.TempDir(), "config.json")
	if err := os.WriteFile(path, []byte(`{"openai":{"serverCompaction":true,"model":"gpt-test"}}`), 0o600); err != nil {
		t.Fatal(err)
	}
	cfg, err := LoadFile(path)
	if err != nil || cfg.OpenAI.Model != "gpt-test" {
		t.Fatalf("load legacy OpenAI settings: model=%q err=%v", cfg.OpenAI.Model, err)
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
	if !pub.UseGoogleAIStudio || !reflect.DeepEqual(pub.Gemini, vertexView) ||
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

func TestMemorySettingsLegacyFilesAndUpdates(t *testing.T) {
	for _, name := range []string{"config.json", "settings.json"} {
		t.Run(name, func(t *testing.T) {
			dir := t.TempDir()
			path := filepath.Join(dir, name)
			if err := os.WriteFile(path, []byte(`{"memory":{"enabled":true,"idleSeconds":90,"model":"legacy"}}`), 0o600); err != nil {
				t.Fatal(err)
			}
			store, err := New(t.Context(), dir, path, nil)
			if err != nil {
				t.Fatal(err)
			}
			cfg, err := store.Load(t.Context())
			if err != nil || !cfg.Memory.Enabled {
				t.Fatalf("load: %+v %v", cfg.Memory, err)
			}
			for _, tc := range []struct {
				input            string
				enabled, restart bool
			}{
				{`{"memory":{"idleSeconds":10,"model":"old"}}`, true, false},
				{`{"memory":{"enabled":false,"model":"legacy"}}`, false, true},
				{`{"memory":{"enabled":false}}`, false, false},
				{`{"memory":{"enabled":true}}`, true, true},
			} {
				var req UpdateRequest
				if err := json.Unmarshal([]byte(tc.input), &req); err != nil {
					t.Fatal(err)
				}
				restart, err := store.Update(t.Context(), req)
				if err != nil || restart != tc.restart {
					t.Fatalf("%s restart=%v err=%v", tc.input, restart, err)
				}
				view, err := store.Public(t.Context(), dir, "fixture")
				if err != nil || view.Memory.Enabled != tc.enabled {
					t.Fatalf("%s memory=%+v err=%v", tc.input, view.Memory, err)
				}
			}
		})
	}
}

func TestOpenAIOAuthSettingsAndOfflineMetadata(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "config.json")
	if err := os.WriteFile(path, []byte(`{"openai":{"authMode":"chatgpt_oauth","model":"gpt-5.6-terra","thinkingLevel":"low"}}`), 0o600); err != nil {
		t.Fatal(err)
	}
	store, err := New(t.Context(), dir, path, nil)
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("OPENAI_MODEL", "gpt-6-test")
	t.Setenv("GROK_MODEL", "grok-4.7")
	t.Setenv("GEMINI_MODEL", "gemini-3-pro")
	view, err := store.Public(t.Context(), dir, "openai")
	if err != nil {
		t.Fatal(err)
	}
	if view.OpenAI.OAuthModel != "gpt-5.6-terra" || view.OpenAI.OAuthThinkingLevel != "low" || view.OpenAI.OAuthDefaultModel != "gpt-6.2-sol" || len(view.OpenAI.OAuthThinkingLevels) == 0 {
		t.Fatalf("legacy OAuth view = %+v", view.OpenAI)
	}
	for _, tc := range []struct {
		view ProviderView
		id   string
	}{
		{view.OpenAI, "gpt-6-test"}, {view.Grok, "grok-4.7"}, {view.Gemini, "gemini-3-pro"}, {view.GoogleAIStudio, "gemini-4-hydrogen"},
	} {
		if tc.view.DefaultModel != tc.id || len(tc.view.ThinkingLevels) == 0 {
			t.Errorf("want offline metadata for %s, got %+v", tc.id, tc.view)
		}
	}
	for _, tc := range []struct {
		body      string
		wantErr   error
		wantModel string
		wantLevel string
	}{
		{`{"openai":{"oauthThinkingLevel":"invalid"}}`, ErrInvalidThinking, "", ""},
		{`{"openai":{"apiKey":"fixture","model":"gpt-api","thinkingLevel":"medium","oauthModel":"gpt-6-test","oauthThinkingLevel":"auto"}}`, nil, "gpt-6-test", "auto"},
		{`{"openai":{"oauthModel":""}}`, nil, "", ""},
	} {
		var patch UpdateRequest
		if err := json.Unmarshal([]byte(tc.body), &patch); err != nil {
			t.Fatal(err)
		}
		restart, err := store.Update(t.Context(), patch)
		if err != tc.wantErr || restart != (tc.wantErr == nil) {
			t.Fatalf("update %s: restart = %v, err = %v", tc.body, restart, err)
		}
		if err != nil {
			continue
		}
		cfg, err := store.Load(t.Context())
		if err != nil || cfg.OpenAI.OAuthModel != tc.wantModel || string(cfg.OpenAI.OAuthThinkingLevel) != tc.wantLevel ||
			cfg.OpenAI.Model != "gpt-api" || cfg.OpenAI.ThinkingLevel != "medium" {
			t.Fatalf("unexpected persisted model settings: model=%q level=%q oauthModel=%q oauthLevel=%q err=%v",
				cfg.OpenAI.Model, cfg.OpenAI.ThinkingLevel, cfg.OpenAI.OAuthModel, cfg.OpenAI.OAuthThinkingLevel, err)
		}
	}
}

func TestCacheSafeForkUpdateRequiresRestartOnlyOnChange(t *testing.T) {
	ctx := t.Context()
	dir := t.TempDir()
	store, err := New(ctx, dir, filepath.Join(dir, "config.json"), nil)
	if err != nil {
		t.Fatal(err)
	}
	initial, err := store.Public(ctx, dir, "fixture")
	if err != nil || initial.Context.CacheSafeForkEnabled == nil || !*initial.Context.CacheSafeForkEnabled {
		t.Fatalf("expected default cacheSafeForkEnabled=true, got context=%+v err=%v", initial.Context, err)
	}
	for _, tc := range []struct{ enabled, restart bool }{{true, false}, {false, true}, {false, false}, {true, true}} {
		restart, err := store.Update(ctx, UpdateRequest{Context: &ContextUpdateRequest{CacheSafeForkEnabled: &tc.enabled}})
		if err != nil || restart != tc.restart {
			t.Fatalf("enabled=%v restart=%v err=%v", tc.enabled, restart, err)
		}
		view, err := store.Public(ctx, dir, "fixture")
		if err != nil || view.Context.CacheSafeForkEnabled == nil || *view.Context.CacheSafeForkEnabled != tc.enabled || view.Context.UseCacheSafeFork() != tc.enabled {
			t.Fatalf("context=%+v err=%v", view.Context, err)
		}
	}
}

func TestDeepSeekWebSearchSettingsPersistenceAndValidation(t *testing.T) {
	ctx := t.Context()
	dir := t.TempDir()
	store, err := New(ctx, dir, filepath.Join(dir, "config.json"), nil)
	if err != nil {
		t.Fatal(err)
	}

	view, err := store.Public(ctx, dir, "deepseek")
	if err != nil {
		t.Fatal(err)
	}
	if view.DeepSeek.WebSearchMode != DeepSeekWebSearchModeNative {
		t.Fatalf("default webSearchMode = %q, want %q", view.DeepSeek.WebSearchMode, DeepSeekWebSearchModeNative)
	}
	wantDefault := []string{"openai", "gemini", "grok"}
	if strings.Join(view.DeepSeek.WebSearchPriority, ",") != strings.Join(wantDefault, ",") {
		t.Fatalf("default webSearchPriority = %v, want %v", view.DeepSeek.WebSearchPriority, wantDefault)
	}

	// Reject invalid mode and invalid priority provider.
	for _, body := range []string{
		`{"deepseek":{"webSearchMode":"unknown"}}`,
		`{"deepseek":{"webSearchPriority":["grok","deepseek"]}}`,
		`{"deepseek":{"webSearchPriority":["invalid"]}}`,
	} {
		var req UpdateRequest
		if err := json.Unmarshal([]byte(body), &req); err != nil {
			t.Fatal(err)
		}
		restart, err := store.Update(ctx, req)
		if err != ErrInvalidWebSearch || restart {
			t.Fatalf("body=%s: restart=%v err=%v, want ErrInvalidWebSearch", body, restart, err)
		}
	}

	// No-op update matching defaults should not require restart.
	var noop UpdateRequest
	if err := json.Unmarshal([]byte(`{"deepseek":{"webSearchMode":"deepseek_native","webSearchPriority":["openai","gemini","grok"]}}`), &noop); err != nil {
		t.Fatal(err)
	}
	restart, err := store.Update(ctx, noop)
	if err != nil || restart {
		t.Fatalf("noop update: restart=%v err=%v", restart, err)
	}

	// Switching to hosted mode and custom priority persists and requires restart.
	var update UpdateRequest
	if err := json.Unmarshal([]byte(`{"deepseek":{"webSearchMode":"hosted_model","webSearchPriority":["openai","gemini"]}}`), &update); err != nil {
		t.Fatal(err)
	}
	restart, err = store.Update(ctx, update)
	if err != nil || !restart {
		t.Fatalf("update: restart=%v err=%v", restart, err)
	}
	view, err = store.Public(ctx, dir, "deepseek")
	if err != nil {
		t.Fatal(err)
	}
	if view.DeepSeek.WebSearchMode != DeepSeekWebSearchModeHosted {
		t.Fatalf("webSearchMode = %q, want %q", view.DeepSeek.WebSearchMode, DeepSeekWebSearchModeHosted)
	}
	if got := strings.Join(view.DeepSeek.WebSearchPriority, ","); got != "openai,gemini,grok" {
		t.Fatalf("webSearchPriority = %q, want openai,gemini,grok", got)
	}
}

func TestOpenCodeGoSettings(t *testing.T) {
	ctx := t.Context()
	dir := t.TempDir()
	db, err := sql.Open(sqlite.DriverName, filepath.Join(dir, "app.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	store, err := New(ctx, dir, filepath.Join(dir, "config.json"), db)
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("OPENCODE_MODEL", "")
	var patch UpdateRequest
	if err := json.Unmarshal([]byte(`{"opencode-go":{"apiKey":"oc-secret-fixture","baseUrl":"https://ignored.invalid","webSearchMode":"hosted_model","webSearchPriority":["openai"]},"defaultModel":"opencode-go"}`), &patch); err != nil {
		t.Fatal(err)
	}
	if !patch.HasNonDefaultModelFields() {
		t.Fatal("remote credential patch not detected")
	}
	if restart, err := store.Update(ctx, patch); err != nil || !restart {
		t.Fatalf("restart=%v err=%v", restart, err)
	}
	if err := store.SetModelChoice(ctx, "opencode-go", ModelChoice{Model: "other", ThinkingLevel: "low"}); err != nil {
		t.Fatal(err)
	}
	view, err := store.Public(ctx, dir, "")
	if err != nil {
		t.Fatal(err)
	}
	raw, err := json.Marshal(view)
	if err != nil || strings.Contains(string(raw), "oc-secret-fixture") || !view.OpenCodeGo.HasAPIKey || view.OpenCodeGo.BaseURL != "" {
		t.Fatal("invalid public connection information")
	}
	if view.DefaultModel != "opencode-go" || view.OpenCodeGo.Model != "other" || view.OpenCodeGo.DefaultModel != "deepseek-v4.1-flash" || view.OpenCodeGo.ThinkingLevel != "low" || view.OpenAI.Model != "" {
		t.Fatal("model selection was not isolated")
	}
	if view.DeepSeek.WebSearchMode != "deepseek_native" || view.OpenCodeGo.WebSearchMode != "hosted_model" || strings.Join(view.OpenCodeGo.WebSearchPriority, ",") != "openai,gemini,grok" {
		t.Fatal("search preferences were not isolated")
	}
	invalid := "wrong"
	if _, err := store.Update(ctx, UpdateRequest{OpenCodeGo: &ProviderUpdateRequest{WebSearchMode: &invalid}}); err != ErrInvalidWebSearch {
		t.Fatal("invalid search mode accepted")
	}
}

func TestSelectRollsBackBothPreferencesOnFileFailure(t *testing.T) {
	ctx := t.Context()
	dir := t.TempDir()
	db, err := sql.Open(sqlite.DriverName, filepath.Join(dir, "settings.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	path := filepath.Join(dir, "config.json")
	store, err := New(ctx, dir, path, db)
	if err != nil {
		t.Fatal(err)
	}
	if err = store.SetDefaultModelOnly(ctx, "deepseek"); err != nil {
		t.Fatal(err)
	}
	published := false
	err = store.Select(ctx, "openai", ModelChoice{Model: "gpt-test"}, "openai", false, func(context.Context, Candidate) (func(), error) {
		// A directory at the destination forces atomic rename to fail, even as root.
		if err := os.Mkdir(path, 0700); err != nil {
			t.Fatal(err)
		}
		return func() { published = true }, nil
	})
	if err == nil || published {
		t.Fatal("published despite failed config write")
	}
	if got, err := store.getKV(ctx, KeyDefaultModel); err != nil || got != "deepseek" {
		t.Fatal("default preference was not rolled back")
	}
	if _, ok, err := store.ModelChoice(ctx, "openai"); err != nil || ok {
		t.Fatal("model preference was not rolled back")
	}
}

func TestResponsesEditsAndSearchMigration(t *testing.T) {
	ctx := t.Context()
	dir := t.TempDir()
	path := filepath.Join(dir, "config.json")
	store, err := New(ctx, dir, path, nil)
	if err != nil {
		t.Fatal(err)
	}
	var req UpdateRequest
	if err = json.Unmarshal([]byte(`{"thirdPartyResponses":{"create":[{"name":"Alpha","model":"a/b:free","apiKey":"test-only-a","baseUrl":"http://127.0.0.1:12345/v1/","hostedTools":[" web_search ","web_search"]},{"name":"Beta","model":"a/b:free","apiKey":"test-only-b","baseUrl":"https://gateway.invalid/api/v1"}]}}`), &req); err != nil {
		t.Fatal(err)
	}
	if _, err = store.Update(ctx, req); err != nil {
		t.Fatal(err)
	}
	v, err := store.Public(ctx, dir, "")
	if err != nil || len(v.ThirdPartyResponses) != 2 {
		t.Fatal(err)
	}
	a, b := v.ThirdPartyResponses[0], v.ThirdPartyResponses[1]
	raw, _ := json.Marshal(v)
	if a.ID == b.ID || a.ThinkingLevel != "auto" || strings.Contains(string(raw), "test-only") || !slices.Equal(a.HostedTools, []model.HostedToolType{model.HostedToolWebSearch}) || len(b.HostedTools) != 0 {
		t.Fatal("invalid public view")
	}
	endpoint := "https://different.invalid/v1"
	remote := UpdateRequest{RemoteEdit: true, ExpectedRevision: v.Revision, ThirdPartyResponses: &ConnectionEdits{Update: []ConnectionPatch{{ID: a.ID, BaseURL: &endpoint}}}}
	if _, err = store.Update(ctx, remote); err != ErrRemoteSecret {
		t.Fatalf("remote destination change: %v", err)
	}
	if err = store.SetModelChoice(ctx, a.ID, ModelChoice{Model: "changed", ThinkingLevel: "low"}); err != nil {
		t.Fatal(err)
	}
	remote.ThirdPartyResponses = &ConnectionEdits{Remove: []string{a.ID}}
	if _, err = store.Update(ctx, remote); err != ErrSettingsConflict {
		t.Fatalf("stale revision: %v", err)
	}
	for _, bad := range []string{"https://different.invalid", "https://user@example.org/v1", "http://example.org/v1", "https://example.org/responses"} {
		if _, err = store.Update(ctx, UpdateRequest{ThirdPartyResponses: &ConnectionEdits{Update: []ConnectionPatch{{ID: a.ID, BaseURL: &bad}}}}); err == nil {
			t.Fatal("accepted address change")
		}
	}
	if err = store.SetDefaultModel(ctx, a.ID); err != nil {
		t.Fatal(err)
	}
	if _, err = store.Update(ctx, UpdateRequest{ThirdPartyResponses: &ConnectionEdits{Remove: []string{a.ID}}}); err != ErrInvalidDefaultModel {
		t.Fatal("removed default without replacement")
	}
	badTools := []model.HostedToolType{"code_interpreter"}
	for _, invalid := range []ConnectionEdits{
		{Update: []ConnectionPatch{{ID: a.ID}, {ID: a.ID}}},
		{Update: []ConnectionPatch{{ID: a.ID, ClearAPIKey: true}}, Remove: []string{a.ID}},
		{Update: []ConnectionPatch{{ID: a.ID, HostedTools: &badTools}}},
		{Remove: []string{"responses-../invalid"}},
	} {
		if _, err = store.Update(ctx, UpdateRequest{ThirdPartyResponses: &invalid}); err != ErrConnection {
			t.Fatal("accepted bad edits")
		}
	}
	name, key := "renamed", "test-only-c"
	emptyTools := []model.HostedToolType{}
	webSearchTools := []model.HostedToolType{model.HostedToolWebSearch}
	if _, err = store.Update(ctx, UpdateRequest{ThirdPartyResponses: &ConnectionEdits{Update: []ConnectionPatch{{ID: a.ID, Name: &name, HostedTools: &emptyTools}, {ID: b.ID, APIKey: &key, HostedTools: &webSearchTools}}}}); err != nil {
		t.Fatal(err)
	}
	cfg, _ := store.Load(ctx)
	file, _ := LoadFile(path)
	if cfg.Connection(a.ID).Model != "changed" || file.Connection(a.ID).Model != "a/b:free" || file.Connection(b.ID).APIKey != key || cfg.Connection(a.ID).Name != name || len(cfg.Connection(a.ID).HostedTools) != 0 || !slices.Equal(cfg.Connection(b.ID).HostedTools, webSearchTools) {
		t.Fatal("overrides leaked")
	}
	cfg.DeepSeek.WebSearchMode = "hosted_model"
	cfg.OpenCodeGo.WebSearchMode = "deepseek_native"
	vSearch := cfg.SearchSettings(func(string) string { return "" })
	if len(vSearch.Legacy) != 2 || vSearch.For("deepseek").First([]string{"deepseek_native", "grok"}) != "grok" || vSearch.For(a.ID).First([]string{"deepseek_native", "grok"}) != "deepseek_native" {
		t.Fatal("legacy conflict")
	}
	if _, err = store.Update(ctx, UpdateRequest{WebSearch: &SearchPolicy{}}); err != ErrInvalidWebSearch {
		t.Fatal(err)
	}
	for i := range vSearch.Sources {
		vSearch.Sources[i].Enabled = false
	}
	if _, err = store.Update(ctx, UpdateRequest{WebSearch: &vSearch.SearchPolicy, ThirdPartyResponses: &ConnectionEdits{Remove: []string{a.ID}, Update: []ConnectionPatch{{ID: b.ID, ClearAPIKey: true}}}}); err != nil {
		t.Fatal(err)
	}
	if _, ok, _ := store.ModelChoice(ctx, a.ID); ok {
		t.Fatal("choice not removed")
	}
	mode := "hosted_model"
	if _, err = store.Update(ctx, UpdateRequest{DeepSeek: &ProviderUpdateRequest{WebSearchMode: &mode}}); err != ErrSearchConflict {
		t.Fatal(err)
	}
	cfg, _ = store.Load(ctx)
	if cfg.Connection(b.ID).APIKey != "" || cfg.SearchSettings(func(string) string { return mode }).First([]string{"grok"}) != "" {
		t.Fatal("disabled settings ignored")
	}
}
