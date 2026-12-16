package api

import (
	"encoding/json"
	"fmt"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"

	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

func BenchmarkSessionSummary(b *testing.B) {
	ctx := b.Context()
	svc, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(b.TempDir(), "test.db"))
	if err != nil {
		b.Fatal(err)
	}
	defer svc.Close()
	_, err = svc.Sessions.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "user", SessionID: "sid"})
	if err != nil {
		b.Fatal(err)
	}
	_, err = svc.DB().Exec(`WITH RECURSIVE seq(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM seq WHERE i<2000)
 INSERT INTO events(app_name,user_id,session_id,id,timestamp,author,invocation_id,actions) SELECT 'app','user','sid',printf('%08d',i),datetime('now'),'agent','inv','{}' FROM seq`)
	if err != nil {
		b.Fatal(err)
	}
	s, err := svc.Sessions.Get(ctx, &session.GetRequest{AppName: "app", UserID: "user", SessionID: "sid"})
	if err != nil {
		b.Fatal(err)
	}
	for b.Loop() {
		if sessionSummary(s.Session).EventCount != 2000 {
			b.Fatal("wrong event count")
		}
	}
}

// Measure the whole handler separately from summary construction. Even a
// windowed detail still loads and projects the original history before slicing.
func BenchmarkSessionMixedDetail(b *testing.B) {
	ctx := b.Context()
	svc, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(b.TempDir(), "mixed.db"))
	if err != nil {
		b.Fatal(err)
	}
	defer svc.Close()
	c, err := svc.Sessions.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "user", SessionID: "sid"})
	if err != nil {
		b.Fatal(err)
	}
	server, err := NewServer(Config{AppName: "app", Sessions: svc.Sessions, SessionLookup: svc.Catalog, InternalAPIKey: testInternalAPIKey})
	if err != nil {
		b.Fatal(err)
	}
	for _, n := range []int{64, 2000, 10000} {
		if _, err := svc.DB().Exec(`DELETE FROM events WHERE session_id='sid'`); err != nil {
			b.Fatal(err)
		}
		_, err = svc.DB().Exec(`WITH RECURSIVE seq(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM seq WHERE i<?)
 INSERT INTO events(app_name,user_id,session_id,id,timestamp,author,invocation_id,actions,content)
 SELECT 'app','user','sid',printf('%08d',i),datetime('2025-01-01','+'||(i/2)||' seconds'),CASE WHEN i%8=0 THEN 'user' ELSE 'agent' END,
 CASE WHEN i%8=5 THEN 'metadata-note' ELSE 'turn-'||(i/8) END,
 CASE WHEN i%8=6 THEN ? ELSE '{}' END,
 CASE i%8 WHEN 1 THEN ? WHEN 2 THEN ? WHEN 3 THEN ? WHEN 4 THEN ? WHEN 5 THEN NULL WHEN 6 THEN NULL ELSE ? END FROM seq`, n-1,
			`{"Compaction":{"CompactedContent":{"role":"model","parts":[{"text":"summary"}]}}}`,
			`{"role":"model","parts":[{"functionCall":{"id":"call","name":"update_todos","args":{"todos":[{"id":"1","status":"pending","content":"check"}]}}}]}`,
			`{"role":"user","parts":[{"functionResponse":{"id":"call","name":"update_todos","response":{"data":{"items":[1,2,3]}}}}]}`,
			`{"role":"user","parts":[{"fileData":{"mimeType":"image/png","fileUri":"tuka-media://`+strings.Repeat("a", 64)+`"}}]}`,
			`{"role":"model","parts":[{"functionResponse":{"name":"write_artifact","response":{"artifact_id":"doc","revision":1}}}]}`,
			`{"role":"model","parts":[{"text":"`+strings.Repeat("x", 2048)+`"}]}`)
		if err != nil {
			b.Fatal(err)
		}
		ev := session.NewEvent(ctx, "legacy")
		ev.Author = "agent"
		ev.Content = genai.NewContentFromText("legacy", genai.RoleModel)
		ev.Content.Parts[0].ThoughtSignature = []byte(`tuke-provider-continuation-v1:{"version":1,"provider":"openai","items":[{"type":"reasoning","encrypted_content":"opaque"}]}`)
		if err := svc.Sessions.AppendEvent(ctx, c.Session, ev); err != nil {
			b.Fatal(err)
		}
		for _, query := range []string{"", "?tail=80"} {
			b.Run(fmt.Sprintf("events%d%s", n, query), func(b *testing.B) {
				var w *httptest.ResponseRecorder
				for b.Loop() {
					req := httptest.NewRequestWithContext(ctx, "GET", "/api/chat/sessions/sid"+query, nil)
					setTestIdentity(req, "user")
					w = httptest.NewRecorder()
					server.ServeHTTP(w, req)
				}
				var payload struct {
					Session SessionSummary
					Events  []json.RawMessage
				}
				if err := json.Unmarshal(w.Body.Bytes(), &payload); err != nil || w.Code != 200 || len(payload.Events) == 0 || payload.Session.Model != "openai" {
					b.Fatalf("status=%d events=%d provider=%s err=%v", w.Code, len(payload.Events), payload.Session.Model, err)
				}
				b.ReportMetric(float64(w.Body.Len()), "response-B/op")
			})
		}
	}
}
