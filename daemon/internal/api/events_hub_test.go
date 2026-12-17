package api

import (
	"path/filepath"
	"sync"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/runtime"
	"google.golang.org/adk/v2/session"
)

func TestNotificationTitleScopedToSubscriber(t *testing.T) {
	ctx := t.Context()
	services, err := runtime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "titles.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer services.Close()
	server, _ := testServer(t, func(cfg *Config) { cfg.SessionLookup = services.Catalog })
	_, err = services.Sessions.Create(ctx, &session.CreateRequest{
		AppName: server.cfg.AppName, UserID: "alice", SessionID: "chat",
		State: map[string]any{"title": "通知文案"},
	})
	if err != nil {
		t.Fatal(err)
	}
	for _, typ := range []string{"run_finished", "user_question_requested"} {
		evt := GlobalEvent{Type: typ, Payload: map[string]any{"sessionId": "chat", "status": "completed"}}
		got := server.withNotificationTitle(ctx, "alice", evt)
		if got.Payload["sessionTitle"] != "通知文案" || evt.Payload["sessionTitle"] != nil {
			t.Fatalf("enriched = %v, original = %v", got, evt)
		}
		if other := server.withNotificationTitle(ctx, "bob", evt); other.Payload["sessionTitle"] != nil {
			t.Fatalf("unexpected title for other user: %v", other)
		}
	}
}

func TestEventHubClose(t *testing.T) {
	hub := NewEventHub()
	for range 3 {
		_, events := hub.subscribe()
		t.Cleanup(func() {
			select {
			case _, open := <-events:
				if open {
					t.Error("subscriber received an event instead of closing")
				}
			case <-time.After(500 * time.Millisecond):
				t.Error("subscriber stayed open after Close")
			}
		})
	}
	hub.Close()
	hub.Close()
	hub.Publish("after_close", nil)
	id, events := hub.subscribe()
	select {
	case _, open := <-events:
		if open {
			t.Fatal("subscription after Close received an event")
		}
	default:
		t.Fatal("subscription after Close is still open")
	}
	hub.unsubscribe(id)
}

func TestEventHubConcurrentClose(t *testing.T) {
	hub := NewEventHub()
	start := make(chan struct{})
	var wg sync.WaitGroup
	for range 32 {
		activeID, _ := hub.subscribe()
		wg.Go(func() {
			<-start
			hub.Publish("update", nil)
			hub.unsubscribe(activeID)
			id, _ := hub.subscribe()
			hub.unsubscribe(id)
		})
		wg.Go(func() {
			<-start
			hub.Close()
		})
	}
	close(start)
	wg.Wait()
}

func TestEventHubLocalAdminFiltering(t *testing.T) {
	hub := NewEventHub()
	defer hub.Close()

	localID, localCh := hub.subscribeWithScope(ScopeLocalAdmin, "local")
	defer hub.unsubscribe(localID)
	remoteID, remoteCh := hub.subscribeWithScope(ScopeRemoteClient, "remote")
	defer hub.unsubscribe(remoteID)

	hub.PublishLocalAdmin("openai_oauth_updated", map[string]any{"email": "secret@example.com"})
	hub.Publish("run_finished", map[string]any{"sessionId": "s1"})

	// Local admin receives both events in order.
	first := <-localCh
	if first.Type != "openai_oauth_updated" {
		t.Fatalf("local admin first event = %q, want openai_oauth_updated", first.Type)
	}
	second := <-localCh
	if second.Type != "run_finished" {
		t.Fatalf("local admin second event = %q, want run_finished", second.Type)
	}

	// Remote client skips the local-admin-only event and receives only run_finished.
	remoteEvt := <-remoteCh
	if remoteEvt.Type != "run_finished" {
		t.Fatalf("remote client received %q, want run_finished (must not receive openai_oauth_updated)", remoteEvt.Type)
	}
	select {
	case extra := <-remoteCh:
		t.Fatalf("unexpected extra event on remote channel: %+v", extra)
	default:
	}
}

func TestEventHubPublishForUser(t *testing.T) {
	hub := NewEventHub()
	defer hub.Close()

	_, aliceLocal := hub.subscribeWithScope(ScopeLocalAdmin, "alice")
	_, aliceRemote := hub.subscribeWithScope(ScopeRemoteClient, "alice")
	_, bobLocal := hub.subscribeWithScope(ScopeLocalAdmin, "bob")
	_, bobRemote := hub.subscribeWithScope(ScopeRemoteClient, "bob")
	_, unscoped := hub.subscribe()

	hub.PublishForUser("", "session_updated", nil)
	hub.PublishForUser(" \t ", "session_updated", nil)
	hub.PublishForUser(" alice ", "session_updated", nil)
	hub.PublishForUser("alice", "session_updated", map[string]any{"sessionId": "s1"})

	for _, ch := range []<-chan GlobalEvent{aliceLocal, aliceRemote} {
		select {
		case evt := <-ch:
			if evt.Type != "session_updated" || evt.Payload["sessionId"] != "s1" {
				t.Fatalf("unexpected event for alice: %+v", evt)
			}
		default:
			t.Fatal("alice did not receive the event")
		}
	}
	for _, ch := range []<-chan GlobalEvent{aliceLocal, aliceRemote, bobLocal, bobRemote, unscoped} {
		select {
		case evt := <-ch:
			t.Fatalf("unexpected extra event: %+v", evt)
		default:
		}
	}
}
