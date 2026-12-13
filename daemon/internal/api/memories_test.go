package api

import (
	"bytes"
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/usermemory"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

func TestMemoryAPIManagementAndIdentity(t *testing.T) {
	var memories *usermemory.Service
	server, _ := testServer(t, func(cfg *Config) {
		var err error
		memories, err = usermemory.New(usermemory.Config{Directory: t.TempDir(), AppName: cfg.AppName, AgentName: "test_agent", Sessions: cfg.Sessions, Model: &titleFixtureModel{}})
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { _ = memories.Close() })
		cfg.Memories = memories
	})
	content := "---\nname: 语言偏好\nsummary: 使用中文\ncategory: preference\nscope: global\n---\n请使用中文回答。\n"
	body, _ := json.Marshal(map[string]string{"content": content, "expectedRevision": ""})
	req := httptest.NewRequest(http.MethodPut, "/api/chat/memories/files/notes/language.md", bytes.NewReader(body))
	setTestIdentity(req, "alice")
	out := httptest.NewRecorder()
	server.ServeHTTP(out, req)
	if out.Code != 200 {
		t.Fatalf("create %d %s", out.Code, out.Body)
	}
	var note usermemory.Note
	if err := json.Unmarshal(out.Body.Bytes(), &note); err != nil || note.Revision == "" {
		t.Fatalf("revision %s %v", out.Body, err)
	}
	for _, tc := range []struct {
		method, path, user string
		body               []byte
		status             int
	}{
		{"GET", "/api/chat/memories", "alice", nil, 200},
		{"GET", "/api/chat/memories/search?q=中文", "alice", nil, 200},
		{"GET", "/api/chat/memories/files/notes/language.md", "alice", nil, 200},
		{"GET", "/api/chat/memories/files/MEMORY.md", "alice", nil, 200},
		{"GET", "/api/chat/memories/files/notes/language.md", "bob", nil, 404},
		{"GET", "/api/chat/memories/files/.state/state.json", "alice", nil, 404},
		{"GET", "/api/chat/memories/files/notes/language.md?offset=-1", "alice", nil, 400},
		{"GET", "/api/chat/memories/files/notes/language.md?offset=bad", "alice", nil, 400},
		{"PUT", "/api/chat/memories/files/notes/language.md", "alice", body, 409},
		{"PUT", "/api/chat/memories/files/MEMORY.md", "alice", body, 404},
		{"DELETE", "/api/chat/memories/files/notes/language.md", "bob", []byte(`{"expectedRevision":"` + note.Revision + `"}`), 409},
		{"DELETE", "/api/chat/memories/files/notes/language.md", "alice", []byte(`{"expectedRevision":"stale"}`), 409},
		{"DELETE", "/api/chat/memories/files/notes/language.md", "alice", []byte(`{"expectedRevision":"` + note.Revision + `"}`), 204},
		{"GET", "/api/chat/memories/files/notes/language.md", "alice", nil, 404},
	} {
		req := httptest.NewRequest(tc.method, tc.path, bytes.NewReader(tc.body))
		setTestIdentity(req, tc.user)
		out := httptest.NewRecorder()
		server.ServeHTTP(out, req)
		if out.Code != tc.status {
			t.Errorf("%s %s: %d %s", tc.method, tc.path, out.Code, out.Body)
		}
	}
	disabled, _ := testServer(t)
	for _, method := range []string{"GET", "PUT", "DELETE"} {
		req := httptest.NewRequest(method, "/api/chat/memories/files/notes/a.md", nil)
		setTestIdentity(req, "alice")
		out := httptest.NewRecorder()
		disabled.ServeHTTP(out, req)
		if out.Code != 503 {
			t.Fatalf("disabled: %d", out.Code)
		}
	}
}

func TestMemorySnapshotHiddenInDetails(t *testing.T) {
	ctx := context.Background()
	server, sessions := testServer(t)
	req := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(`{"message":"正常问题","model":"deepseek"}`))
	setTestIdentity(req, "alice")
	rec := httptest.NewRecorder()
	server.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("run_sse status=%d body=%s", rec.Code, rec.Body.String())
	}
	var created struct {
		SessionID string `json:"sessionId"`
	}
	events := parseSSE(t, rec.Body.Bytes())
	if err := json.Unmarshal(events[0].Data, &created); err != nil {
		t.Fatal(err)
	}
	id := created.SessionID
	stored, err := sessions.Get(ctx, &session.GetRequest{AppName: "tuke", UserID: "alice", SessionID: id})
	if err != nil {
		t.Fatal(err)
	}
	count := sessionSummary(stored.Session).EventCount
	snapshot := session.NewEvent(ctx, "metadata-memory-hidden")
	snapshot.Author = "test_agent"
	snapshot.Content = genai.NewContentFromText("PRIVATE_MEMORY_CANARY", genai.RoleUser)
	snapshot.CustomMetadata = map[string]any{"tuke_memory_invocation": "turn"}
	if err := sessions.AppendEvent(ctx, stored.Session, snapshot); err != nil {
		t.Fatal(err)
	}
	if got := sessionSummary(stored.Session); got.EventCount != count || strings.Contains(got.Preview, "PRIVATE_MEMORY") {
		t.Fatalf("summary leaks memory: %+v", got)
	}
	for _, path := range []string{"/api/chat/sessions/" + id, "/api/chat/sessions"} {
		req := httptest.NewRequest("GET", path, nil)
		setTestIdentity(req, "alice")
		out := httptest.NewRecorder()
		server.ServeHTTP(out, req)
		if out.Code != 200 || strings.Contains(out.Body.String(), "PRIVATE_MEMORY") {
			t.Fatalf("%s: %d %s", path, out.Code, out.Body)
		}
	}
	p := newProjector()
	if view := p.project(snapshot); len(view.Parts) != 0 {
		t.Fatalf("SSE projector leaks snapshot: %+v", view)
	}
}

func TestMemoryCatalogPaginationAPI(t *testing.T) {
	var memories *usermemory.Service
	server, _ := testServer(t, func(cfg *Config) {
		var err error
		memories, err = usermemory.New(usermemory.Config{Directory: t.TempDir(), AppName: cfg.AppName, AgentName: "test_agent", Sessions: cfg.Sessions, Model: &titleFixtureModel{}})
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { _ = memories.Close() })
		cfg.Memories = memories
	})
	ctx := context.Background()
	content := "---\nname: 语言偏好\nsummary: 使用中文\ncategory: preference\nscope: global\n---\n请使用中文回答。\n"
	for _, name := range []string{"notes/a.md", "notes/b.md"} {
		if _, err := memories.Write(ctx, "alice", name, content, "", []usermemory.Source{{SessionID: "source-session", EventID: "source-event"}}); err != nil {
			t.Fatal(err)
		}
	}
	// No pagination parameters preserves the existing full management response.
	req := httptest.NewRequest("GET", "/api/chat/memories", nil)
	setTestIdentity(req, "alice")
	out := httptest.NewRecorder()
	server.ServeHTTP(out, req)
	var full struct {
		Index string            `json:"index"`
		Notes []usermemory.Note `json:"notes"`
	}
	if err := json.Unmarshal(out.Body.Bytes(), &full); err != nil || out.Code != 200 || full.Index != "MEMORY.md" || len(full.Notes) != 2 || len(full.Notes[0].Sources) != 1 {
		t.Fatalf("legacy management response changed: %d %s %v", out.Code, out.Body, err)
	}
	cursor, firstCursor := "", ""
	for _, name := range []string{"notes/a.md", "notes/b.md"} {
		req = httptest.NewRequest("GET", "/api/chat/memories?limit=1&cursor="+cursor, nil)
		setTestIdentity(req, "alice")
		out = httptest.NewRecorder()
		server.ServeHTTP(out, req)
		var page usermemory.CatalogPage
		if err := json.Unmarshal(out.Body.Bytes(), &page); err != nil || out.Code != 200 || page.Total != 2 || len(page.Notes) != 1 || page.Notes[0].Path != name || strings.Contains(out.Body.String(), "source-session") {
			t.Fatalf("catalog page: %d %s %v", out.Code, out.Body, err)
		}
		if name == "notes/a.md" {
			firstCursor = page.NextCursor
			if firstCursor == "" {
				t.Fatal("missing continuation cursor")
			}
		}
		cursor = page.NextCursor
	}
	if cursor != "" {
		t.Fatal("last page still has a cursor")
	}
	if _, err := memories.Write(ctx, "alice", full.Notes[0].Path, content, full.Notes[0].Revision, nil); err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		query  string
		status int
	}{
		{"?cursor=" + firstCursor, 409},
		{"?cursor=bad!", 400},
		{"?limit=-1", 400},
		{"?limit=51", 400},
		{"?limit=invalid", 400},
		{"?cursor=", 200},
	} {
		req = httptest.NewRequest("GET", "/api/chat/memories"+tc.query, nil)
		setTestIdentity(req, "alice")
		out = httptest.NewRecorder()
		server.ServeHTTP(out, req)
		if out.Code != tc.status {
			t.Errorf("query %s: %d %s", tc.query, out.Code, out.Body)
		}
	}
}
