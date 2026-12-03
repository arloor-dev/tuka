package feishuselection

import (
	"context"
	"database/sql"
	"testing"

	"github.com/glebarez/sqlite"
)

func TestStorePersistsAndIsolatesSelections(t *testing.T) {
	db, err := sql.Open(sqlite.DriverName, "file:feishu-selections?mode=memory&cache=shared")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = db.Close() })
	ctx := context.Background()
	if err := Migrate(ctx, db); err != nil {
		t.Fatal(err)
	}
	store, err := New(db)
	if err != nil {
		t.Fatal(err)
	}

	if err := store.Set(ctx, "group:chat-1", "owner-1", "session-1"); err != nil {
		t.Fatal(err)
	}
	if err := store.Set(ctx, "group:chat-1", "owner-2", "session-2"); err != nil {
		t.Fatal(err)
	}
	if err := store.Set(ctx, "topic:chat-1:thread-1", "owner-1", "session-3"); err != nil {
		t.Fatal(err)
	}
	if err := store.Set(ctx, "group:chat-1", "owner-1", "session-4"); err != nil {
		t.Fatal(err)
	}

	for _, test := range []struct {
		scope, owner, want string
	}{
		{"group:chat-1", "owner-1", "session-4"},
		{"group:chat-1", "owner-2", "session-2"},
		{"topic:chat-1:thread-1", "owner-1", "session-3"},
	} {
		got, ok, err := store.Get(ctx, test.scope, test.owner)
		if err != nil {
			t.Fatal(err)
		}
		if !ok || got != test.want {
			t.Fatalf("Get(%q, %q) = (%q, %v), want (%q, true)", test.scope, test.owner, got, ok, test.want)
		}
	}
	if err := store.Clear(ctx, "group:chat-1", "owner-1"); err != nil {
		t.Fatal(err)
	}
	if got, ok, err := store.Get(ctx, "group:chat-1", "owner-1"); err != nil || ok || got != "" {
		t.Fatalf("selection after Clear = (%q, %v, %v)", got, ok, err)
	}
}
