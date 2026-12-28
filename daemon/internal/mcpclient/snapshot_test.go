package mcpclient

import (
	"context"
	"encoding/json"
	"fmt"
	"iter"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/plugin"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

func TestSnapshotEligibilityAndCompaction(t *testing.T) {
	m := New(filepath.Join(t.TempDir(), "data"))
	defer m.Close(context.Background())
	svc := session.InMemoryService()
	p, err := m.Plugin(svc)
	if err != nil {
		t.Fatal(err)
	}
	ag, err := agent.New(agent.Config{Name: "main", Run: func(agent.InvocationContext) iter.Seq2[*session.Event, error] {
		return func(func(*session.Event, error) bool) {}
	}})
	if err != nil {
		t.Fatal(err)
	}
	r, err := runner.New(runner.Config{AppName: "app", Agent: ag, SessionService: svc, AutoCreateSession: true, PluginConfig: runner.PluginConfig{Plugins: []*plugin.Plugin{p}}})
	if err != nil {
		t.Fatal(err)
	}
	ctx := WithChat(t.Context(), "user", "session")
	for i, want := range []int{0, 0, 1, 1, 2} {
		call := ctx
		if i == 1 {
			call = t.Context() // a run without server-side authorization
			m.entries["a"] = newEntry(Record{Enabled: true})
		}
		if i == 3 {
			m.entries["b"] = newEntry(Record{Enabled: true})
		}
		for _, err := range r.Run(call, "user", "session", genai.NewContentFromText("hello", genai.RoleUser), agent.RunConfig{}) {
			if err != nil {
				t.Fatal(err)
			}
		}
		got, err := svc.Get(ctx, &session.GetRequest{AppName: "app", UserID: "user", SessionID: "session"})
		if err != nil {
			t.Fatal(err)
		}
		var snapshots []string
		var start, end time.Time
		for ev := range got.Session.Events().All() {
			if start.IsZero() {
				start = ev.Timestamp
			}
			end = ev.Timestamp
			if IsSnapshot(ev) {
				snapshots = append(snapshots, ev.Content.Parts[0].Text)
			}
		}
		if len(snapshots) != want || want > 0 && strings.Contains(snapshots[0], `"id":"b"`) || want == 2 && !strings.Contains(snapshots[1], `"id":"b"`) {
			t.Fatalf("turn %d: %v", i, snapshots)
		}
		if i == 3 {
			ev := session.NewEvent(ctx, "compaction")
			ev.Author = "user"
			ev.Actions.Compaction = &session.EventCompaction{StartTimestamp: start, EndTimestamp: end, CompactedContent: genai.NewContentFromText("summary", genai.RoleModel)}
			if err := svc.AppendEvent(ctx, got.Session, ev); err != nil {
				t.Fatal(err)
			}
		}
	}
	for i := range 100 {
		m.entries[fmt.Sprint(i)] = newEntry(Record{Enabled: true})
	}
	if got := m.snapshot(); len(got) <= 4096 || strings.Count(got, `"id":`) != 102 {
		t.Fatal(len(got))
	}
}

func TestServerSearchPagesWholeDescriptions(t *testing.T) {
	m := New(filepath.Join(t.TempDir(), "data"))
	defer m.Close(context.Background())
	ctx := WithChat(t.Context(), "user", "session")
	instructions := strings.Repeat("中文。", 3000)
	for _, id := range []string{"one", "two"} {
		s := newEntry(Record{Enabled: true})
		s.cat = &Catalog{Title: id, Instructions: instructions}
		m.entries[id] = s
	}
	req := SearchInput{}
	for _, id := range []string{"one", "two"} {
		out := m.Search(ctx, req)
		raw, err := json.Marshal(out)
		servers, ok := out["servers"].([]ServerInfo)
		if err != nil || len(raw) > budget || !ok || len(servers) != 1 || servers[0].ID != id || servers[0].Instructions != instructions {
			t.Fatal("server page lost guidance or exceeded budget", id, len(raw), err)
		}
		req.Cursor, _ = out["nextCursor"].(string)
	}
	if req.Cursor != "" {
		t.Fatal("unexpected third page")
	}
}
