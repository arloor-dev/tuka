package runtime

import (
	"path/filepath"
	"testing"

	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

func TestTitleUpdatePreservesHistoryActivityAndRollback(t *testing.T) {
	ctx := t.Context()
	services, err := NewPersistentServices(ctx, filepath.Join(t.TempDir(), "titles.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer services.Close()
	s := services.Sessions.(*serializedSessionService)
	created, err := s.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "owner", SessionID: "chat", State: map[string]any{"modelProvider": "test", "title": "original"}})
	if err != nil {
		t.Fatal(err)
	}
	live := created.Session
	legacy := session.NewEvent(ctx, "metadata-old")
	legacy.Author = "system"
	legacy.Actions.StateDelta["title"] = "legacy"
	if err := s.AppendEvent(ctx, live, legacy); err != nil {
		t.Fatal(err)
	}
	first := session.NewEvent(ctx, "first")
	first.Author = "user"
	first.Content = genai.NewContentFromText("first", genai.RoleUser)
	if err := s.AppendEvent(ctx, live, first); err != nil {
		t.Fatal(err)
	}
	version := live.LastUpdateTime()
	const title = "标题 \"quoted\" 🐱"
	if ok, err := UpdateGeneratedTitle(ctx, s, "app", "owner", "chat", "legacy", title); err != nil || !ok {
		t.Fatalf("generated title: %v %v", ok, err)
	}
	req := &session.GetRequest{AppName: "app", UserID: "owner", SessionID: "chat"}
	got, err := s.Get(ctx, req)
	if err != nil {
		t.Fatal(err)
	}
	if !got.Session.LastUpdateTime().Equal(version) || got.Session.Events().Len() != 2 {
		t.Fatal("title advanced session version or added history")
	}
	page, err := services.Catalog.List(ctx, sessioncatalog.Query{AppName: "app", UserID: "owner", Title: "quoted", Limit: 5})
	if err != nil || len(page.Items) != 1 || page.Items[0].Title != title || page.Items[0].UpdatedAt.UnixMilli() != version.UnixMilli() {
		t.Fatalf("catalog after rename: %+v, %v", page, err)
	}
	second := session.NewEvent(ctx, "second")
	second.Author = "user"
	second.Content = genai.NewContentFromText("next", genai.RoleUser)
	second.Actions.StateDelta["other"] = "delta"
	if err := s.AppendEvent(ctx, live, second); err != nil {
		t.Fatal(err)
	}
	got, err = s.Get(ctx, req)
	if err != nil {
		t.Fatal(err)
	}
	for key, want := range map[string]string{"title": title, "other": "delta", "modelProvider": "test"} {
		if v, err := got.Session.State().Get(key); err != nil || v != want {
			t.Fatalf("%s=%v, %v", key, v, err)
		}
	}
	if err := s.Rollback(ctx, "app", "owner", "chat", second.ID, "test"); err != nil {
		t.Fatal(err)
	}
	got, err = s.Get(ctx, req)
	if err != nil {
		t.Fatal(err)
	}
	if v, _ := got.Session.State().Get("title"); v != title || got.Session.Events().Len() != 2 {
		t.Fatalf("legacy title restored by rollback: %v", v)
	}
}

func TestTitleCompareAndSetAndConcurrentRename(t *testing.T) {
	ctx := t.Context()
	svc, err := NewPersistentServices(ctx, filepath.Join(t.TempDir(), "titles.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer svc.Close()
	s := svc.Sessions
	created, err := s.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "owner", SessionID: "chat", State: map[string]any{"title": "initial"}})
	if err != nil {
		t.Fatal(err)
	}
	for _, key := range [][3]string{{"other", "owner", "chat"}, {"app", "other", "chat"}, {"app", "owner", "other"}} {
		if ok, err := UpdateGeneratedTitle(ctx, s, key[0], key[1], key[2], "initial", "bad"); ok || err != nil {
			t.Fatalf("wrong identity %v: %t, %v", key, ok, err)
		}
	}
	start := make(chan struct{})
	done := make(chan error, 2)
	go func() {
		<-start
		_, err := UpdateGeneratedTitle(ctx, s, "app", "owner", "chat", "initial", "auto")
		done <- err
	}()
	go func() { <-start; done <- RenameSession(ctx, s, created.Session, "manual") }()
	close(start)
	for range 2 {
		if err := <-done; err != nil {
			t.Fatal(err)
		}
	}
	if ok, err := UpdateGeneratedTitle(ctx, s, "app", "owner", "chat", "initial", "late"); ok || err != nil {
		t.Fatalf("late title: %v, %v", ok, err)
	}
	if ok, err := UpdateGeneratedTitle(ctx, s, "app", "owner", "chat", "", "late"); ok || err != nil {
		t.Fatalf("empty initial title bypassed comparison: %v, %v", ok, err)
	}
	got, err := s.Get(ctx, &session.GetRequest{AppName: "app", UserID: "owner", SessionID: "chat"})
	if err != nil {
		t.Fatal(err)
	}
	if v, _ := got.Session.State().Get("title"); v != "manual" || got.Session.Events().Len() != 0 {
		t.Fatalf("manual title=%v, history=%d", v, got.Session.Events().Len())
	}
	if err := s.Delete(ctx, &session.DeleteRequest{AppName: "app", UserID: "owner", SessionID: "chat"}); err != nil {
		t.Fatal(err)
	}
	if ok, err := UpdateGeneratedTitle(ctx, s, "app", "owner", "chat", "manual", "late"); ok || err != nil {
		t.Fatalf("deleted session: %v, %v", ok, err)
	}
}
