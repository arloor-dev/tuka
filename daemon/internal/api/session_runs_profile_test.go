//go:build darwin || linux

package api

import (
	"encoding/json"
	"fmt"
	"iter"
	"net/http/httptest"
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"syscall"
	"testing"
	"time"

	rt "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessionrun"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

// Separate opt-in measurements, not correctness timeouts or performance gates.
// Use the same binary, DB options, input size and agent on both paths. Running
// the claim inline excludes scheduler sleeps from the path overhead comparison.
func TestSessionRunProfile(t *testing.T) {
	if os.Getenv("TUKA_RUN_PROFILE") != "1" {
		t.Skip("explicit same-host comparison only")
	}
	for _, mode := range []string{"immediate", "shared"} {
		t.Run(mode, func(t *testing.T) {
			ctx := t.Context()
			db, err := rt.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "bench.db"))
			if err != nil {
				t.Fatal(err)
			}
			defer db.Close()
			c := sessionrun.New(db.DB(), db.ReadDB(), "")
			const samples = 60
			var submitted, entry time.Time
			var starts, finish, accept []time.Duration
			fake, err := agent.New(agent.Config{Name: "fixture", Run: func(ctx agent.InvocationContext) iter.Seq2[*session.Event, error] {
				return func(yield func(*session.Event, error) bool) {
					entry = time.Now()
					starts = append(starts, entry.Sub(submitted))
					ev := session.NewEvent(ctx, ctx.InvocationID())
					ev.Author = "fixture"
					ev.Content = genai.NewContentFromText("done", "model")
					ev.TurnComplete = true
					yield(ev, nil)
				}
			}})
			if err != nil {
				t.Fatal(err)
			}
			hub := NewEventHub()
			defer hub.Close()
			s := serverWithAgent(t, fake, db.Sessions, func(cfg *Config) {
				cfg.Events = hub
				cfg.RunStartsPerMinute = 600
				if mode == "shared" {
					cfg.EnableSessionRuns = true
					cfg.SessionRuns = c
				}
			})
			call := func(m, path, body string, status int) []byte {
				r := httptest.NewRequest(m, "/api/chat/"+path, strings.NewReader(body))
				setTestIdentity(r, "owner")
				w := httptest.NewRecorder()
				s.ServeHTTP(w, r)
				if w.Code != status {
					t.Fatal(path, w.Code)
				}
				return w.Body.Bytes()
			}
			runtime.GC()
			var before, after runtime.MemStats
			runtime.ReadMemStats(&before)
			stats := db.DB().Stats()
			var bytes int
			for n := range samples {
				sid := fmt.Sprintf("bench-%d", n)
				if _, err = db.Sessions.Create(ctx, &session.CreateRequest{AppName: "tuka", UserID: "owner", SessionID: sid}); err != nil {
					t.Fatal(err)
				}
				payload := fmt.Sprintf(`{"message":%q,"sessionId":%q,"historyEpoch":0,"issuedAt":%d,"operationId":%q}`, strings.Repeat("a", 512), sid, time.Now().UnixMilli(), sid)
				if mode == "immediate" {
					payload = fmt.Sprintf(`{"message":%q,"sessionId":%q}`, strings.Repeat("a", 512), sid)
				}
				submitted = time.Now()
				if mode == "shared" {
					raw := call("POST", "submissions", payload, 202)
					accept = append(accept, time.Since(submitted))
					var rec sessionrun.Receipt
					if json.Unmarshal(raw, &rec) != nil || rec.Session != sid {
						t.Fatal("receipt")
					}
					fixtureExecute(t, s, s.runKey("owner", sid))
				} else {
					call("POST", "run_sse", payload, 200)
				}
				finish = append(finish, time.Since(submitted))
				path := "sessions/" + sid
				bytes += len(call("GET", path, "", 200))
				if mode == "shared" {
					bytes += len(call("GET", path+"/run-state", "", 200))
				} else {
					bytes += len(call("GET", path+"/run_events", "", 200))
				}
			}
			if len(starts) != samples {
				t.Fatal("missing runner", len(starts))
			}
			runtime.ReadMemStats(&after)
			for name, values := range map[string][]time.Duration{"to_runner": starts, "to_finish": finish, "to_receipt": accept} {
				if len(values) > 0 {
					slices.Sort(values)
					t.Logf("%s p50=%s p95=%s", name, values[samples/2], values[samples*95/100-1])
				}
			}
			t.Logf("reconnect_body_bytes_per_turn=%d allocated_bytes_per_turn=%d writer_wait_total=%s", bytes/samples, (after.TotalAlloc-before.TotalAlloc)/samples, db.DB().Stats().WaitDuration-stats.WaitDuration)
			stop, err := s.StartSessionRuns(ctx)
			if err != nil {
				t.Fatal(err)
			}
			defer stop()
			cpu := func() time.Duration {
				var r syscall.Rusage
				if e := syscall.Getrusage(syscall.RUSAGE_SELF, &r); e != nil {
					t.Fatal(e)
				}
				return time.Duration(r.Utime.Nano() + r.Stime.Nano())
			}
			runtime.GC()
			start := cpu()
			wall := time.Now()
			<-time.After(5500 * time.Millisecond)
			t.Logf("idle_cpu_one_core=%.3f%%", float64(cpu()-start)*100/float64(time.Since(wall)))
		})
	}
}
