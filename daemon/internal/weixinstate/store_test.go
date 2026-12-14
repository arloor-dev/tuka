package weixinstate

import (
	"context"
	"database/sql"
	"errors"
	"testing"
	"time"

	"github.com/glebarez/sqlite"
)

func openTestDB(t *testing.T) *sql.DB {
	t.Helper()
	db, err := sql.Open(sqlite.DriverName, ":memory:")
	if err != nil {
		t.Fatalf("open sqlite: %v", err)
	}
	t.Cleanup(func() { _ = db.Close() })
	return db
}

func TestStoreAccountLifecycleAndContextTokens(t *testing.T) {
	ctx := context.Background()
	store, err := NewStore(ctx, openTestDB(t))
	if err != nil {
		t.Fatalf("NewStore: %v", err)
	}

	if _, err := store.ActiveAccount(ctx); !errors.Is(err, ErrNotFound) {
		t.Fatalf("expected ErrNotFound, got %v", err)
	}

	first := Account{
		AccountID:   "bot-1@im.bot",
		OwnerUserID: "local",
		ILinkUserID: "wx-user-1",
		BotToken:    "tok-1",
		BaseURL:     "https://ilinkai.weixin.qq.com",
		CDNBaseURL:  "https://novac2c.cdn.weixin.qq.com/c2c",
	}
	if err := store.SaveAccount(ctx, first); err != nil {
		t.Fatalf("SaveAccount first: %v", err)
	}
	if err := store.SaveContextToken(ctx, first.AccountID, "wx-user-1", "ctx-1"); err != nil {
		t.Fatalf("SaveContextToken: %v", err)
	}
	if err := store.UpdateSyncBuf(ctx, first.AccountID, "sync-abc"); err != nil {
		t.Fatalf("UpdateSyncBuf: %v", err)
	}

	loaded, err := store.AccountByOwner(ctx, "local")
	if err != nil {
		t.Fatalf("AccountByOwner: %v", err)
	}
	if loaded.SyncBuf != "sync-abc" || loaded.BotToken != "tok-1" {
		t.Fatalf("unexpected account: %+v", loaded)
	}
	if tok, ok, err := store.GetContextToken(ctx, first.AccountID, "wx-user-1"); err != nil || !ok || tok != "ctx-1" {
		t.Fatalf("GetContextToken = (%q, %v, %v)", tok, ok, err)
	}

	pauseUntil := time.Now().UTC().Add(time.Hour).Truncate(time.Millisecond)
	if err := store.SetPausedUntil(ctx, first.AccountID, pauseUntil); err != nil {
		t.Fatalf("SetPausedUntil: %v", err)
	}
	loaded, _ = store.ActiveAccount(ctx)
	if !loaded.PausedUntil.Equal(pauseUntil) {
		t.Fatalf("PausedUntil = %v, want %v", loaded.PausedUntil, pauseUntil)
	}

	// Re-login with a new bot account ID for the same owner must clean up the old account & context tokens.
	second := Account{
		AccountID:   "bot-2@im.bot",
		OwnerUserID: "local",
		ILinkUserID: "wx-user-1",
		BotToken:    "tok-2",
		BaseURL:     "https://ilinkai.weixin.qq.com",
		CDNBaseURL:  "https://novac2c.cdn.weixin.qq.com/c2c",
	}
	if err := store.SaveAccount(ctx, second); err != nil {
		t.Fatalf("SaveAccount second: %v", err)
	}
	if _, ok, err := store.GetContextToken(ctx, first.AccountID, "wx-user-1"); err != nil || ok {
		t.Fatalf("expected old context token to be purged, got ok=%v err=%v", ok, err)
	}
	tokens, err := store.ListBotTokens(ctx, 10)
	if err != nil || len(tokens) != 1 || tokens[0] != "tok-2" {
		t.Fatalf("ListBotTokens = (%v, %v)", tokens, err)
	}

	sel := store.SelectionStore()
	if err := sel.Set(ctx, "dm:wx-user-1", "local", "sess-123"); err != nil {
		t.Fatalf("SelectionStore.Set: %v", err)
	}
	if got, ok, err := sel.Get(ctx, "dm:wx-user-1", "local"); err != nil || !ok || got != "sess-123" {
		t.Fatalf("SelectionStore.Get = (%q, %v, %v)", got, ok, err)
	}
	if err := sel.Clear(ctx, "dm:wx-user-1", "local"); err != nil {
		t.Fatalf("SelectionStore.Clear: %v", err)
	}
	if _, ok, err := sel.Get(ctx, "dm:wx-user-1", "local"); err != nil || ok {
		t.Fatalf("expected cleared selection, got ok=%v err=%v", ok, err)
	}

	removed, err := store.DeleteByOwner(ctx, "local")
	if err != nil || !removed {
		t.Fatalf("DeleteByOwner = (%v, %v)", removed, err)
	}
	if _, err := store.ActiveAccount(ctx); !errors.Is(err, ErrNotFound) {
		t.Fatalf("expected ErrNotFound after delete, got %v", err)
	}
}
