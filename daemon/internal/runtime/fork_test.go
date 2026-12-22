package runtime

import (
	"context"
	"path/filepath"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

func TestForkSessionSQLiteIsolationAndSafeCut(t *testing.T) {
	ctx := context.Background()
	dbPath := filepath.Join(t.TempDir(), "tuka.db")
	services, err := NewPersistentServices(ctx, dbPath)
	if err != nil {
		t.Fatalf("NewPersistentServices: %v", err)
	}
	defer func() { _ = services.Close() }()

	created, err := services.Sessions.Create(ctx, &session.CreateRequest{
		AppName:   "tuka",
		UserID:    "u1",
		SessionID: "main-1",
		State: map[string]any{
			"title":          "主任务",
			"projectId":      "proj-1",
			"workspaceRoots": []string{"/tmp/repo-a"},
			"modelProvider":  "openai",
		},
	})
	if err != nil {
		t.Fatalf("Create parent: %v", err)
	}
	parent := created.Session

	ev1 := &session.Event{
		ID:           "ev-1",
		InvocationID: "inv-1",
		Author:       "user",
		Timestamp:    time.Now().UTC().Add(-2 * time.Minute),
	}
	ev1.Content = genai.NewContentFromText("hello main", "user")
	if err := services.Sessions.AppendEvent(ctx, parent, ev1); err != nil {
		t.Fatalf("AppendEvent ev1: %v", err)
	}
	ev2 := &session.Event{
		ID:           "ev-2",
		InvocationID: "inv-1",
		Author:       "assistant",
		Timestamp:    time.Now().UTC().Add(-1 * time.Minute),
	}
	ev2.Content = genai.NewContentFromText("hi back", "model")
	if err := services.Sessions.AppendEvent(ctx, parent, ev2); err != nil {
		t.Fatalf("AppendEvent ev2: %v", err)
	}
	// Simulate an unclosed in-flight tool call at the tail of the parent session.
	ev3 := &session.Event{
		ID:           "ev-3",
		InvocationID: "inv-2",
		Author:       "assistant",
		Timestamp:    time.Now().UTC(),
	}
	ev3.Content = &genai.Content{
		Role: "model",
		Parts: []*genai.Part{
			{FunctionCall: &genai.FunctionCall{ID: "call-unclosed", Name: "run_shell"}},
		},
	}
	if err := services.Sessions.AppendEvent(ctx, parent, ev3); err != nil {
		t.Fatalf("AppendEvent ev3: %v", err)
	}

	forked, err := ForkSession(ctx, services.Sessions, "tuka", "u1", "main-1", "side-1", "侧边排查", "openai")
	if err != nil {
		t.Fatalf("ForkSession: %v", err)
	}
	if forked.ForkAfterEventID != "ev-2" {
		t.Fatalf("expected forkAfterEventID=ev-2 (trimmed unclosed tool call), got %q", forked.ForkAfterEventID)
	}
	if forked.ForkTurnCount != 1 {
		t.Fatalf("expected forkTurnCount=1, got %d", forked.ForkTurnCount)
	}

	// Verify child session has cloned events ev-1, ev-2 (and NOT ev-3).
	got, err := services.Sessions.Get(ctx, &session.GetRequest{AppName: "tuka", UserID: "u1", SessionID: "side-1"})
	if err != nil {
		t.Fatalf("Get child: %v", err)
	}
	if got.Session.Events().Len() != 2 {
		t.Fatalf("expected 2 cloned events, got %d", got.Session.Events().Len())
	}

	// Main session catalog must NOT list side-1.
	page, err := services.Catalog.List(ctx, sessioncatalog.Query{
		AppName: "tuka",
		UserID:  "u1",
		Limit:   20,
	})
	if err != nil {
		t.Fatalf("Catalog.List: %v", err)
	}
	if len(page.Items) != 1 || page.Items[0].ID != "main-1" {
		t.Fatalf("expected only main-1 in main catalog, got %+v", page.Items)
	}

	// Idle compaction must NOT include side-1.
	idle, err := services.Catalog.ListIdleCandidates(ctx, "tuka", time.Now().UTC().Add(-time.Hour), time.Now().UTC().Add(time.Hour), nil, 20)
	if err != nil {
		t.Fatalf("ListIdleCandidates: %v", err)
	}
	for _, cand := range idle {
		if cand.SessionID == "side-1" {
			t.Fatalf("side-1 must be excluded from idle compaction candidates")
		}
	}

	// Side chats query must return side-1.
	sides, err := services.Catalog.ListSideChats(ctx, "tuka", "u1", "main-1")
	if err != nil {
		t.Fatalf("ListSideChats: %v", err)
	}
	if len(sides) != 1 || sides[0].ID != "side-1" || sides[0].ForkAfterEventID != "ev-2" {
		t.Fatalf("unexpected side chats: %+v", sides)
	}

	// Forking a side chat must be rejected.
	if _, err := ForkSession(ctx, services.Sessions, "tuka", "u1", "side-1", "side-2", "二级分叉", "openai"); err != ErrCannotForkSideChat {
		t.Fatalf("expected ErrCannotForkSideChat, got %v", err)
	}
}

func TestForkSessionPreservesTurnsAfterHistoricalInterruptedToolCall(t *testing.T) {
	ctx := context.Background()
	dbPath := filepath.Join(t.TempDir(), "tuka.db")
	services, err := NewPersistentServices(ctx, dbPath)
	if err != nil {
		t.Fatalf("NewPersistentServices: %v", err)
	}
	defer func() { _ = services.Close() }()

	created, err := services.Sessions.Create(ctx, &session.CreateRequest{
		AppName:   "tuka",
		UserID:    "u1",
		SessionID: "main-hist",
		State:     map[string]any{"title": "长任务", "modelProvider": "openai"},
	})
	if err != nil {
		t.Fatalf("Create: %v", err)
	}
	parent := created.Session
	// Turn 1 had an interrupted unclosed tool call, followed by normal Turn 2.
	ev1 := &session.Event{ID: "h-1", InvocationID: "inv-1", Author: "user", Timestamp: time.Now().UTC().Add(-3 * time.Minute)}
	ev1.Content = genai.NewContentFromText("turn 1", "user")
	ev2 := &session.Event{ID: "h-2", InvocationID: "inv-1", Author: "assistant", Timestamp: time.Now().UTC().Add(-2 * time.Minute)}
	ev2.Content = &genai.Content{Role: "model", Parts: []*genai.Part{{FunctionCall: &genai.FunctionCall{ID: "old-unclosed", Name: "run_shell"}}}}
	ev3 := &session.Event{ID: "h-3", InvocationID: "inv-2", Author: "user", Timestamp: time.Now().UTC().Add(-time.Minute)}
	ev3.Content = genai.NewContentFromText("turn 2", "user")
	ev4 := &session.Event{ID: "h-4", InvocationID: "inv-2", Author: "assistant", Timestamp: time.Now().UTC()}
	ev4.Content = genai.NewContentFromText("turn 2 answer", "model")
	for _, ev := range []*session.Event{ev1, ev2, ev3, ev4} {
		if err := services.Sessions.AppendEvent(ctx, parent, ev); err != nil {
			t.Fatalf("AppendEvent %s: %v", ev.ID, err)
		}
	}

	forked, err := ForkSession(ctx, services.Sessions, "tuka", "u1", "main-hist", "side-hist", "", "openai")
	if err != nil {
		t.Fatalf("ForkSession: %v", err)
	}
	if forked.ForkAfterEventID != "h-4" || forked.ForkTurnCount != 2 {
		t.Fatalf("expected all 4 events preserved (after=h-4, turns=2), got %+v", forked)
	}
}
