package feishubind

import (
	"context"
	"database/sql"
	"errors"
	"path/filepath"
	"testing"
	"time"

	"github.com/glebarez/sqlite"
)

func openTestSQLite(t *testing.T) *sql.DB {
	t.Helper()
	db, err := sql.Open(sqlite.DriverName, "file:"+filepath.ToSlash(filepath.Join(t.TempDir(), "bind.db")))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = db.Close() })
	return db
}

func TestSQLitePairingCodeFlow(t *testing.T) {
	ctx := context.Background()
	store, err := NewStore(ctx, openTestSQLite(t))
	if err != nil {
		t.Fatal(err)
	}
	svc, err := NewService(store)
	if err != nil {
		t.Fatal(err)
	}

	code, expiresAt, err := svc.CreatePairingCode(ctx, "ou_test_123")
	if err != nil {
		t.Fatal(err)
	}
	if len(code) != pairingCodeLength || !expiresAt.After(time.Now().UTC()) {
		t.Fatalf("unexpected pairing code=%q expiresAt=%v", code, expiresAt)
	}

	pending, err := svc.ListPending(ctx)
	if err != nil || len(pending) != 1 || pending[0].Value != code {
		t.Fatalf("pending = %+v, err=%v", pending, err)
	}

	// Confirm with lowercase/whitespace works.
	binding, err := svc.Confirm(ctx, "  "+code+" ", "local")
	if err != nil {
		t.Fatal(err)
	}
	if binding.OpenID != "ou_test_123" || binding.UserID != "local" {
		t.Fatalf("binding = %+v", binding)
	}

	// Token is consumed after confirm.
	if _, err := svc.Confirm(ctx, code, "local"); !errors.Is(err, ErrTokenInvalid) {
		t.Fatalf("expected ErrTokenInvalid on reuse, got %v", err)
	}

	userID, ok, err := svc.BoundUserID(ctx, "ou_test_123")
	if err != nil || !ok || userID != "local" {
		t.Fatalf("BoundUserID = %q, %v, %v", userID, ok, err)
	}

	if got := svc.ResolveSkillUserID(ctx, PrivateUserPrefix+"ou_test_123"); got != "local" {
		t.Fatalf("ResolveSkillUserID = %q, want local", got)
	}

	removed, err := svc.UnbindUser(ctx, "local")
	if err != nil || !removed {
		t.Fatalf("UnbindUser = %v, %v", removed, err)
	}
}
