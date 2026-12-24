package runtime

import (
	"crypto/rand"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

func BenchmarkSessionStorage(b *testing.B) {
	ctx := b.Context()
	var key []byte
	if os.Getenv("TUKA_BENCH_DB_CIPHER") == "1" {
		key = make([]byte, 32)
		rand.Read(key)
	}
	svc, err := OpenPersistentServices(ctx, filepath.Join(b.TempDir(), "benchmark.db"), key, true)
	if err != nil {
		b.Fatal(err)
	}
	defer svc.Close()
	for _, n := range []int{64, 2000, 10000} {
		sid := fmt.Sprint(n)
		created, err := svc.Sessions.Create(ctx, &session.CreateRequest{AppName: "a", UserID: "u", SessionID: sid, State: map[string]any{"workspaceRoots": []string{"synthetic"}}})
		if err != nil {
			b.Fatal(err)
		}
		event := session.NewEvent(ctx, "inv")
		event.Author = "agent"
		event.Content = genai.NewContentFromText(strings.Repeat("x", 2048), genai.RoleModel)
		if err := svc.Sessions.AppendEvent(ctx, created.Session, event); err != nil {
			b.Fatal(err)
		}
		_, err = svc.DB().Exec(`WITH RECURSIVE seq(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM seq WHERE i<?)
 INSERT INTO events(app_name,user_id,session_id,id,timestamp,author,invocation_id,actions,content)
 SELECT app_name,user_id,session_id,printf('%08d',i),datetime('2025-01-01','+'||i||' seconds'),author,invocation_id,actions,content FROM seq CROSS JOIN events WHERE session_id=? AND id=?`, n-1, sid, event.ID)
		if err != nil {
			b.Fatal(err)
		}
		if n == 2000 {
			b.Run("workspaceRoots", func(b *testing.B) {
				for b.Loop() {
					if roots, err := svc.Catalog.WorkspaceRoots(ctx, "a", "u", sid); err != nil || len(roots) != 1 {
						b.Fatal(err)
					}
				}
			})
			b.Run("exists", func(b *testing.B) {
				for b.Loop() {
					if err := svc.Catalog.CheckSession(ctx, "a", "u", sid); err != nil {
						b.Fatal(err)
					}
				}
			})
		}
		for _, limit := range []int{0, 64, 1} {
			b.Run(fmt.Sprintf("events%d/tail%d", n, limit), func(b *testing.B) {
				req := &session.GetRequest{AppName: "a", UserID: "u", SessionID: sid, NumRecentEvents: limit}
				var got *session.GetResponse
				for b.Loop() {
					got, err = svc.Sessions.Get(ctx, req)
					if err != nil {
						b.Fatal(err)
					}
				}
				want := limit
				if want == 0 {
					want = n
				}
				if got.Session.Events().Len() != want {
					b.Fatal("wrong history length")
				}
			})
		}
	}
	for _, size := range []int{0, 65536} {
		b.Run(fmt.Sprintf("append%d", size), func(b *testing.B) {
			c, err := svc.Sessions.Create(ctx, &session.CreateRequest{AppName: "b", UserID: "u", State: map[string]any{"snapshot": strings.Repeat("s", size)}})
			if err != nil {
				b.Fatal(err)
			}
			for b.Loop() {
				e := session.NewEvent(ctx, "inv")
				e.Author = "agent"
				e.Content = genai.NewContentFromText("test", genai.RoleModel)
				if err := svc.Sessions.AppendEvent(ctx, c.Session, e); err != nil {
					b.Fatal(err)
				}
			}
		})
	}
}

func BenchmarkSessionCatalog(b *testing.B) {
	ctx := b.Context()
	var key []byte
	if os.Getenv("TUKA_BENCH_DB_CIPHER") == "1" {
		key = make([]byte, 32)
		rand.Read(key)
	}
	svc, err := OpenPersistentServices(ctx, filepath.Join(b.TempDir(), "catalog.db"), key, true)
	if err != nil {
		b.Fatal(err)
	}
	defer svc.Close()
	_, err = svc.DB().Exec(`WITH RECURSIVE seq(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM seq WHERE i<5000)
 INSERT INTO sessions(app_name,user_id,id,state,update_time,create_time) SELECT 'a',CASE WHEN i%5=0 THEN 'v' ELSE 'u' END,printf('%08d',i),json_object('title','task'||i,'projectId',i%10,'_tukeActivityAtUnixMilli',i*1000),datetime('now'),datetime('now') FROM seq;
 INSERT INTO session_navigation(app_name,user_id,id,pinned,archived) SELECT app_name,user_id,id,CAST(id AS INTEGER)%121=0,CAST(id AS INTEGER)%39=0 FROM sessions;
 INSERT INTO events(app_name,user_id,session_id,id,timestamp,author,invocation_id,actions) SELECT app_name,user_id,id,'e',update_time,'user','inv','{}' FROM sessions WHERE CAST(id AS INTEGER)%7<>0;`)
	if err != nil {
		b.Fatal(err)
	}
	for _, pinned := range []bool{false, true} {
		b.Run(fmt.Sprintf("pinned%t", pinned), func(b *testing.B) {
			q := sessioncatalog.Query{AppName: "a", UserID: "u", Limit: 20, Navigation: &sessioncatalog.NavigationFilter{Pinned: &pinned}}
			for b.Loop() {
				p, err := svc.Catalog.List(ctx, q)
				if err != nil || len(p.Items) != 20 {
					b.Fatalf("%d: %v", len(p.Items), err)
				}
			}
		})
	}
	for _, start := range []int64{0, 4950000} {
		b.Run(fmt.Sprintf("idle%d", start), func(b *testing.B) {
			for b.Loop() {
				items, err := svc.Catalog.ListIdleCandidates(ctx, "a", time.UnixMilli(start), time.UnixMilli(5000000), nil, 32)
				if err != nil || len(items) != 32 {
					b.Fatalf("%d: %v", len(items), err)
				}
			}
		})
	}
}
