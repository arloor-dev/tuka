package localsettings

import (
	"context"
	"database/sql"
	"os"
	"path/filepath"
	"runtime"
	"testing"

	"github.com/glebarez/sqlite"
)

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
}
