package runtime

import (
	"crypto/rand"
	"database/sql"
	"path/filepath"
	"testing"

	"github.com/arloor/tuka/daemon/internal/localdb"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

// Exercise ADK schema migrations and all physical reader connections with a
// real on-disk session. No profile, network, or OS credential store is used.
func TestEncryptedSessionRoundTrip(t *testing.T) {
	ctx := t.Context()
	path := filepath.Join(t.TempDir(), "tuka.db")
	services, err := NewPersistentServices(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	created, err := services.Sessions.Create(ctx, &session.CreateRequest{AppName: "test", UserID: "me", SessionID: "s", State: map[string]any{"title": "保留标题"}})
	if err != nil {
		t.Fatal(err)
	}
	const message = "保留这条会话消息"
	event := session.NewEvent(ctx, "inv")
	event.Author = "agent"
	event.Content = genai.NewContentFromText(message, genai.RoleModel)
	if err = services.Sessions.AppendEvent(ctx, created.Session, event); err != nil {
		t.Fatal(err)
	}
	if err = services.Close(); err != nil {
		t.Fatal(err)
	}
	key := make([]byte, 32)
	rand.Read(key)
	c := localdb.Credentials{Key: key, Provider: "external"}
	for _, encrypt := range []bool{true, false} {
		if err := localdb.Convert(ctx, path, c, encrypt); err != nil {
			t.Fatal(err)
		}
		var k []byte
		if encrypt {
			k = key
		}
		services, err = OpenPersistentServices(ctx, path, k, true)
		if err != nil {
			t.Fatal(err)
		}
		services.ReadDB().SetMaxIdleConns(0)
		for range 2 {
			var readers []*sql.Conn
			for range 4 {
				reader, err := services.ReadDB().Conn(ctx)
				if err != nil {
					t.Fatal(err)
				}
				var n int
				if err = reader.QueryRowContext(ctx, "PRAGMA cipher_status").Scan(&n); err != nil || (n == 1) != encrypt {
					t.Fatalf("cipher status: %d, %v", n, err)
				}
				if _, err = reader.ExecContext(ctx, "CREATE TABLE forbidden(x)"); err == nil {
					t.Fatal("reader is writable")
				}
				readers = append(readers, reader)
			}
			for _, reader := range readers {
				reader.Close()
			}
		}
		resp, err := services.Sessions.Get(ctx, &session.GetRequest{AppName: "test", UserID: "me", SessionID: "s"})
		if err != nil {
			t.Fatal(err)
		}
		if events := resp.Session.Events(); events.Len() != 1 || events.At(0).Content.Parts[0].Text != message {
			t.Fatal("lost session history")
		}
		if title, err := resp.Session.State().Get("title"); err != nil || title != "保留标题" {
			t.Fatal("lost session state", err)
		}
		if err = services.Close(); err != nil {
			t.Fatal(err)
		}
	}
}
