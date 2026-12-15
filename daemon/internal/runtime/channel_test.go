package runtime

import (
	"context"
	"errors"
	"path/filepath"
	"testing"

	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"google.golang.org/adk/v2/session"
)

func TestChannelRunReloadsSelectionAndReleasesOnFailure(t *testing.T) {
	ctx := t.Context()
	services, err := NewPersistentServices(ctx, filepath.Join(t.TempDir(), "sessions.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer services.Close()
	s := services.Sessions.(*serializedSessionService)
	created, err := s.Create(ctx, &session.CreateRequest{
		AppName: "app", UserID: "owner", SessionID: "shared",
		State: map[string]any{"modelProvider": "old", "source": "weixin", "weixinEmpty": true},
	})
	if err != nil {
		t.Fatal(err)
	}
	selected := created.Session
	rollback, err := s.BeginRollback(ctx, "app", "owner", "shared")
	if err != nil {
		t.Fatal(err)
	}
	if err := SetEmptyChannelModel(ctx, s, selected, "new"); !errors.Is(err, ErrSessionBusy) {
		t.Fatalf("model switch during rollback: %v", err)
	}
	if _, err := BeginChannelRun(ctx, s, "app", "owner", selected); !errors.Is(err, ErrSessionBusy) {
		t.Fatalf("turn during rollback: %v", err)
	}
	rollback()

	if err := SetEmptyChannelModel(ctx, s, selected, " NEW "); err != nil {
		t.Fatal(err)
	}
	if err := SetEmptyChannelModel(ctx, s, selected, "new"); err != nil {
		t.Fatal(err)
	}
	turn, err := BeginChannelRun(ctx, s, "app", "owner", selected)
	if err != nil {
		t.Fatal(err)
	}
	defer turn.Close()
	if provider, _ := turn.Current.State().Get("modelProvider"); provider != "new" || !sessioncatalog.IsEmptyChannel(turn.Current) {
		t.Fatalf("stale provider or lost placeholder: %v", provider)
	}
	ev := session.NewEvent(ctx, "first")
	ev.Author = "user"
	ev.Actions.StateDelta["weixinEmpty"] = false
	if err := s.AppendEvent(ctx, turn.Current, ev); err != nil {
		t.Fatal(err)
	}
	if !s.CancelRun("app", "owner", "shared") || !errors.Is(turn.Context.Err(), context.Canceled) {
		t.Fatal("turn was not cancellable")
	}
	if err := SetEmptyChannelModel(ctx, s, selected, "old"); !errors.Is(err, ErrSessionBusy) {
		t.Fatalf("model switch during cleanup: %v", err)
	}
	turn.Close()

	next, err := BeginChannelRun(ctx, s, "app", "owner", selected)
	if err != nil {
		t.Fatal(err)
	}
	if sessioncatalog.IsEmptyChannel(next.Current) {
		t.Fatal("stale selection would reinitialize an existing conversation")
	}
	turn.Close()
	if !s.RunActive("app", "owner", "shared") {
		t.Fatal("old cleanup released a subsequent run")
	}
	next.Close()
	stored, err := s.Get(ctx, &session.GetRequest{AppName: "app", UserID: "owner", SessionID: "shared"})
	if err != nil || stored.Session.Events().Len() != 2 {
		t.Fatalf("expected one model event and one turn, got %v, err=%v", stored, err)
	}

	if err := s.Delete(ctx, &session.DeleteRequest{AppName: "app", UserID: "owner", SessionID: "shared"}); err != nil {
		t.Fatal(err)
	}
	if _, err := BeginChannelRun(ctx, s, "app", "owner", selected); !errors.Is(err, session.ErrNotFound) {
		t.Fatalf("turn on deleted selection: %v", err)
	}
	if err := SetEmptyChannelModel(ctx, s, selected, "old"); !errors.Is(err, session.ErrNotFound) {
		t.Fatalf("model switch on deleted selection: %v", err)
	}
	release, ok := s.TryAcquireBackgroundCommit("app", "owner", "shared")
	if !ok {
		t.Fatal("failed reload leaked a reservation")
	}
	release()
}
