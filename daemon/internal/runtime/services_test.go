package runtime

import (
	"context"
	"errors"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"google.golang.org/adk/v2/platform"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

func TestSessionCatalogPaginatesSearchesAndHidesEmptyFeishuSessions(t *testing.T) {
	services, err := NewPersistentServices(context.Background(), filepath.Join(t.TempDir(), "sessions.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = services.Close() }()

	for id, title := range map[string]string{
		"session-1": "芯片研究",
		"session-2": "消费复盘",
		"session-3": "芯片周报",
		"session-4": "宏观观察",
	} {
		if _, err := services.Sessions.Create(context.Background(), &session.CreateRequest{
			AppName: "tuke", UserID: "user-1", SessionID: id, State: map[string]any{"title": title},
		}); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := services.Sessions.Create(context.Background(), &session.CreateRequest{
		AppName: "tuke", UserID: "user-1", SessionID: "session-schedule",
		State: map[string]any{"title": "早报", "source": "schedule"},
	}); err != nil {
		t.Fatal(err)
	}
	if _, err := services.Sessions.Create(context.Background(), &session.CreateRequest{
		AppName: "tuke", UserID: "user-1", SessionID: "feishu-empty",
		State: map[string]any{"title": "飞书私聊", "source": "feishu"},
	}); err != nil {
		t.Fatal(err)
	}
	created, err := services.Sessions.Create(context.Background(), &session.CreateRequest{
		AppName: "tuke", UserID: "user-1", SessionID: "feishu-with-message",
		State: map[string]any{"title": "飞书里的真实对话", "source": "feishu"},
	})
	if err != nil {
		t.Fatal(err)
	}
	event := session.NewEvent(context.Background(), "feishu-user-event")
	event.Author = "user"
	if err := services.Sessions.AppendEvent(context.Background(), created.Session, event); err != nil {
		t.Fatal(err)
	}

	first, err := services.Catalog.List(context.Background(), sessioncatalog.Query{
		AppName: "tuke", UserID: "user-1", Limit: 2,
	})
	if err != nil {
		t.Fatal(err)
	}
	if len(first.Items) != 2 || !first.HasMore {
		t.Fatalf("first page = %#v", first)
	}
	last := first.Items[len(first.Items)-1]
	second, err := services.Catalog.List(context.Background(), sessioncatalog.Query{
		AppName: "tuke", UserID: "user-1", Limit: 2,
		After: &sessioncatalog.Cursor{UpdatedAt: last.UpdatedAt, ID: last.ID},
	})
	if err != nil {
		t.Fatal(err)
	}
	if len(second.Items) != 2 || !second.HasMore {
		t.Fatalf("second page = %#v", second)
	}
	third, err := services.Catalog.List(context.Background(), sessioncatalog.Query{
		AppName: "tuke", UserID: "user-1", Limit: 2,
		After: &sessioncatalog.Cursor{UpdatedAt: second.Items[len(second.Items)-1].UpdatedAt, ID: second.Items[len(second.Items)-1].ID},
	})
	if err != nil {
		t.Fatal(err)
	}
	if len(third.Items) != 2 || third.HasMore {
		t.Fatalf("third page = %#v", third)
	}
	seen := map[string]bool{}
	foundSchedule := false
	foundFeishu := false
	for _, item := range append(append(first.Items, second.Items...), third.Items...) {
		if seen[item.ID] {
			t.Fatalf("duplicate session %q", item.ID)
		}
		seen[item.ID] = true
		if item.ID == "session-schedule" {
			foundSchedule = true
			if item.Source != "schedule" || item.Title != "早报" {
				t.Fatalf("schedule item = %#v", item)
			}
		}
		if item.ID == "feishu-with-message" {
			foundFeishu = true
			if item.Source != "feishu" || item.Title != "飞书里的真实对话" {
				t.Fatalf("Feishu item = %#v", item)
			}
		}
	}
	if len(seen) != 6 || !foundSchedule || !foundFeishu || seen["feishu-empty"] {
		t.Fatalf("seen = %#v", seen)
	}

	search, err := services.Catalog.List(context.Background(), sessioncatalog.Query{
		AppName: "tuke", UserID: "user-1", Title: "芯片", Limit: 20,
	})
	if err != nil {
		t.Fatal(err)
	}
	if len(search.Items) != 2 {
		t.Fatalf("search page = %#v", search)
	}
	for _, item := range search.Items {
		if item.Title != "芯片研究" && item.Title != "芯片周报" {
			t.Fatalf("unexpected search item = %#v", item)
		}
	}
}

func TestMetadataEventPreservesConversationActivityTime(t *testing.T) {
	services, err := NewPersistentServices(context.Background(), filepath.Join(t.TempDir(), "activity.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = services.Close() }()

	createdAt := time.Date(2026, 8, 29, 12, 0, 0, 123_000_000, time.UTC)
	created, err := services.Sessions.Create(
		platform.WithTimeProvider(context.Background(), func() time.Time { return createdAt }),
		&session.CreateRequest{AppName: "tuke", UserID: "owner", SessionID: "session-activity"},
	)
	if err != nil {
		t.Fatal(err)
	}

	conversationAt := createdAt.Add(time.Minute)
	conversationContext := platform.WithTimeProvider(context.Background(), func() time.Time { return conversationAt })
	conversation := session.NewEvent(conversationContext, "conversation-turn")
	conversation.Author = "user"
	if err := services.Sessions.AppendEvent(conversationContext, created.Session, conversation); err != nil {
		t.Fatal(err)
	}

	metadataAt := conversationAt.Add(time.Minute)
	stored, err := services.Sessions.Get(context.Background(), &session.GetRequest{
		AppName: "tuke", UserID: "owner", SessionID: "session-activity",
	})
	if err != nil {
		t.Fatal(err)
	}
	metadataContext := platform.WithTimeProvider(context.Background(), func() time.Time { return metadataAt })
	metadata := session.NewEvent(metadataContext, "metadata-star")
	metadata.Author = "system"
	metadata.Actions.StateDelta["starred"] = true
	if err := services.Sessions.AppendEvent(metadataContext, stored.Session, metadata); err != nil {
		t.Fatal(err)
	}

	updated, err := services.Sessions.Get(context.Background(), &session.GetRequest{
		AppName: "tuke", UserID: "owner", SessionID: "session-activity",
	})
	if err != nil {
		t.Fatal(err)
	}
	if !updated.Session.LastUpdateTime().Equal(metadataAt) {
		t.Fatalf("ADK update time = %s, want metadata time %s", updated.Session.LastUpdateTime(), metadataAt)
	}
	activity, err := updated.Session.State().Get(sessioncatalog.ActivityTimeStateKey)
	if err != nil {
		t.Fatal(err)
	}
	if got, ok := activity.(float64); !ok || int64(got) != conversationAt.UnixMilli() {
		t.Fatalf("conversation activity state = %#v, want %d", activity, conversationAt.UnixMilli())
	}
	page, err := services.Catalog.List(context.Background(), sessioncatalog.Query{
		AppName: "tuke", UserID: "owner", Limit: 10,
	})
	if err != nil {
		t.Fatal(err)
	}
	if len(page.Items) != 1 || !page.Items[0].UpdatedAt.Equal(conversationAt.Truncate(time.Millisecond)) {
		t.Fatalf("catalog activity = %#v, want %s", page.Items, conversationAt.Truncate(time.Millisecond))
	}
}

func TestCompactionEventPreservesConversationActivityTime(t *testing.T) {
	services, err := NewPersistentServices(context.Background(), filepath.Join(t.TempDir(), "compaction-activity.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = services.Close() }()

	createdAt := time.Date(2026, 8, 29, 12, 0, 0, 123_000_000, time.UTC)
	created, err := services.Sessions.Create(
		platform.WithTimeProvider(context.Background(), func() time.Time { return createdAt }),
		&session.CreateRequest{AppName: "tuke", UserID: "owner", SessionID: "session-compaction"},
	)
	if err != nil {
		t.Fatal(err)
	}

	conversationAt := createdAt.Add(time.Minute)
	conversationContext := platform.WithTimeProvider(context.Background(), func() time.Time { return conversationAt })
	conversation := session.NewEvent(conversationContext, "conversation-turn")
	conversation.Author = "user"
	if err := services.Sessions.AppendEvent(conversationContext, created.Session, conversation); err != nil {
		t.Fatal(err)
	}

	compactionAt := conversationAt.Add(time.Minute)
	stored, err := services.Sessions.Get(context.Background(), &session.GetRequest{
		AppName: "tuke", UserID: "owner", SessionID: "session-compaction",
	})
	if err != nil {
		t.Fatal(err)
	}
	compactionContext := platform.WithTimeProvider(context.Background(), func() time.Time { return compactionAt })
	compactionEvent := session.NewEvent(compactionContext, "compaction-summary")
	compactionEvent.Author = "user"
	compactionEvent.Actions.Compaction = &session.EventCompaction{
		StartTimestamp: conversationAt,
		EndTimestamp:   conversationAt,
	}
	if err := services.Sessions.AppendEvent(compactionContext, stored.Session, compactionEvent); err != nil {
		t.Fatal(err)
	}

	updated, err := services.Sessions.Get(context.Background(), &session.GetRequest{
		AppName: "tuke", UserID: "owner", SessionID: "session-compaction",
	})
	if err != nil {
		t.Fatal(err)
	}
	activity, err := updated.Session.State().Get(sessioncatalog.ActivityTimeStateKey)
	if err != nil {
		t.Fatal(err)
	}
	if got, ok := activity.(float64); !ok || int64(got) != conversationAt.UnixMilli() {
		t.Fatalf("conversation activity state = %#v, want %d", activity, conversationAt.UnixMilli())
	}
	page, err := services.Catalog.List(context.Background(), sessioncatalog.Query{
		AppName: "tuke", UserID: "owner", Limit: 10,
	})
	if err != nil {
		t.Fatal(err)
	}
	if len(page.Items) != 1 || !page.Items[0].UpdatedAt.Equal(conversationAt.Truncate(time.Millisecond)) {
		t.Fatalf("catalog activity = %#v, want %s", page.Items, conversationAt.Truncate(time.Millisecond))
	}
}

func TestPersistentSessionServicePersistsTranscriptions(t *testing.T) {
	services, err := NewPersistentServices(context.Background(), filepath.Join(t.TempDir(), "transcriptions.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = services.Close() }()

	created, err := services.Sessions.Create(context.Background(), &session.CreateRequest{
		AppName: "tuke", UserID: "owner", SessionID: "session-transcriptions",
	})
	if err != nil {
		t.Fatal(err)
	}
	event := session.NewEvent(context.Background(), "transcription-turn")
	event.Author = "agent"
	event.InputTranscription = &genai.Transcription{Text: "input transcript", Finished: true}
	event.OutputTranscription = &genai.Transcription{Text: "output transcript", Finished: true}
	if err := services.Sessions.AppendEvent(context.Background(), created.Session, event); err != nil {
		t.Fatal(err)
	}

	stored, err := services.Sessions.Get(context.Background(), &session.GetRequest{
		AppName: "tuke", UserID: "owner", SessionID: "session-transcriptions",
	})
	if err != nil {
		t.Fatal(err)
	}
	events := stored.Session.Events()
	if events.Len() != 1 {
		t.Fatalf("events = %d, want 1", events.Len())
	}
	got := events.At(0)
	if got.InputTranscription == nil || got.InputTranscription.Text != "input transcript" || !got.InputTranscription.Finished {
		t.Fatalf("input transcription = %#v", got.InputTranscription)
	}
	if got.OutputTranscription == nil || got.OutputTranscription.Text != "output transcript" || !got.OutputTranscription.Finished {
		t.Fatalf("output transcription = %#v", got.OutputTranscription)
	}
}

func TestPersistentSessionServiceReportsErrNotFound(t *testing.T) {
	services, err := NewPersistentServices(context.Background(), filepath.Join(t.TempDir(), "missing.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = services.Close() }()

	_, err = services.Sessions.Get(context.Background(), &session.GetRequest{
		AppName: "tuke", UserID: "owner", SessionID: "does-not-exist",
	})
	if !errors.Is(err, session.ErrNotFound) {
		t.Fatalf("Get missing session err = %v, want session.ErrNotFound", err)
	}

	created, err := services.Sessions.Create(context.Background(), &session.CreateRequest{
		AppName: "tuke", UserID: "owner", SessionID: "existing-session",
	})
	if err != nil {
		t.Fatal(err)
	}
	event := session.NewEvent(context.Background(), "late-append")
	event.Author = "user"
	if err := services.Sessions.Delete(context.Background(), &session.DeleteRequest{
		AppName: "tuke", UserID: "owner", SessionID: "existing-session",
	}); err != nil {
		t.Fatal(err)
	}
	if err := services.Sessions.AppendEvent(context.Background(), created.Session, event); !errors.Is(err, session.ErrNotFound) {
		t.Fatalf("AppendEvent after delete err = %v, want session.ErrNotFound", err)
	}
}

func TestPersistentServicesRestoreActivityIndexAfterMigration(t *testing.T) {
	databasePath := filepath.Join(t.TempDir(), "index-restore.db")
	services, err := NewPersistentServices(context.Background(), databasePath)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := services.db.Exec(`DROP INDEX ` + sessioncatalog.ActivityIndexName); err != nil {
		_ = services.Close()
		t.Fatal(err)
	}
	if err := services.Close(); err != nil {
		t.Fatal(err)
	}

	restarted, err := NewPersistentServices(context.Background(), databasePath)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = restarted.Close() }()
	var count int
	if err := restarted.db.QueryRow(
		`SELECT count(*) FROM sqlite_master WHERE type = 'index' AND name = ?`,
		sessioncatalog.ActivityIndexName,
	).Scan(&count); err != nil {
		t.Fatal(err)
	}
	if count != 1 {
		t.Fatalf("activity index count after restart = %d, want 1", count)
	}
	var eventsIdxCount int
	if err := restarted.db.QueryRow(
		`SELECT count(*) FROM sqlite_master WHERE type = 'index' AND name = ?`,
		EventsSessionIndexName,
	).Scan(&eventsIdxCount); err != nil {
		t.Fatal(err)
	}
	if eventsIdxCount != 1 {
		t.Fatalf("events session lookup index count after restart = %d, want 1", eventsIdxCount)
	}
}

func TestPersistentServicesRestoreFeishuSessionSelection(t *testing.T) {
	databasePath := filepath.Join(t.TempDir(), "selection-restore.db")
	services, err := NewPersistentServices(context.Background(), databasePath)
	if err != nil {
		t.Fatal(err)
	}
	if err := services.FeishuSelections.Set(
		context.Background(), "topic:chat-1:thread-1", "owner-1", "session-1",
	); err != nil {
		_ = services.Close()
		t.Fatal(err)
	}
	if err := services.Close(); err != nil {
		t.Fatal(err)
	}

	restarted, err := NewPersistentServices(context.Background(), databasePath)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = restarted.Close() }()
	sessionID, ok, err := restarted.FeishuSelections.Get(
		context.Background(), "topic:chat-1:thread-1", "owner-1",
	)
	if err != nil {
		t.Fatal(err)
	}
	if !ok || sessionID != "session-1" {
		t.Fatalf("restored selection = (%q, %v), want (session-1, true)", sessionID, ok)
	}
}

func TestEventLookupIndexUpgrade(t *testing.T) {
	for _, tc := range []struct {
		suffix string
		keep   int
	}{
		{"DESC)", 0},
		{"ASC)", 1},
		{"DESC) WHERE id IS NOT NULL", 1},
		{"COLLATE NOCASE DESC)", 1},
	} {
		path := filepath.Join(t.TempDir(), "legacy.db")
		svc, err := NewPersistentServices(t.Context(), path)
		if err != nil {
			t.Fatal(err)
		}
		_, err = svc.DB().Exec(`DROP INDEX ` + EventsSessionIndexName + `;
			CREATE INDEX idx_events_session_lookup_v1
			ON events(app_name,user_id,session_id,timestamp DESC,id ` + tc.suffix)
		if err != nil {
			t.Fatal(err)
		}
		svc.Close()
		for range 2 {
			svc, err = NewPersistentServices(t.Context(), path)
			if err != nil {
				t.Fatal(err)
			}
			var n int
			if err = svc.DB().QueryRow(`SELECT count(*) FROM pragma_index_list('events') WHERE name='idx_events_session_lookup_v1'`).Scan(&n); err != nil || n != tc.keep {
				t.Fatalf("legacy index %s count=%d: %v", tc.suffix, n, err)
			}
			if n == 0 {
				var detail string
				var a, b, c int
				err = svc.DB().QueryRow(`EXPLAIN QUERY PLAN SELECT * FROM events WHERE app_name=? AND user_id=? AND session_id=? ORDER BY timestamp DESC,id DESC LIMIT 1`, "a", "u", "s").Scan(&a, &b, &c, &detail)
				if err != nil || !strings.Contains(detail, EventsSessionIndexName) {
					t.Fatalf("plan=%s: %v", detail, err)
				}
			}
			svc.Close()
		}
	}
}

func TestStateOnlyGetDoesNotClaimInputPreview(t *testing.T) {
	svc, err := NewPersistentServices(t.Context(), filepath.Join(t.TempDir(), "preview.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer svc.Close()
	ctx, p := StageInput(t.Context(), "s")
	if _, err := svc.Sessions.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "user", SessionID: "s"}); err != nil {
		t.Fatal(err)
	}
	req := &session.GetRequest{AppName: "app", UserID: "user", SessionID: "s", ExcludeEvents: true}
	if _, err := svc.Sessions.Get(ctx, req); err != nil || p.current != nil {
		t.Fatalf("state read claimed preview: %v", err)
	}
	req.ExcludeEvents = false
	if r, err := svc.Sessions.Get(ctx, req); err != nil || r.Session != p.current {
		t.Fatalf("full read did not claim preview: %v", err)
	}
}
