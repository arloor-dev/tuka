package sessionrun

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	_ "github.com/mattn/go-sqlite3"
	"os"
	"os/exec"
	"path/filepath"
	"sync"
	"testing"
	"time"
)

var key = Key{"app", "user", "sid"}

func openController(t *testing.T, path string) *Controller {
	t.Helper()
	db, e := sql.Open("sqlite3", path+"?_journal_mode=WAL&_busy_timeout=5000")
	must(t, e)
	db.SetMaxOpenConns(1)
	t.Cleanup(func() { db.Close() })
	must(t, Migrate(t.Context(), db))
	return New(db, db, "test")
}
func must(t *testing.T, e error) {
	t.Helper()
	if e != nil {
		t.Fatal(e)
	}
}
func input(id string) Submission {
	return Submission{Command: Command{ID: id, Issued: time.Now().UnixMilli(), Namespace: "client", Authority: "local"}, Origin: "client", Payload: json.RawMessage(`{"message":"A","mode":"plan","images":[{"url":"tuka-media://id"}]}`)}
}
func TestSessionRunConcurrent(t *testing.T) {
	c := openController(t, filepath.Join(t.TempDir(), "db"))
	ctx := t.Context()
	in := input("a")
	var wg sync.WaitGroup
	bar := make(chan struct{})
	for range 20 {
		wg.Go(func() {
			<-bar
			if _, e := c.Submit(ctx, key, in); e != nil {
				t.Error(e)
			}
		})
	}
	close(bar)
	wg.Wait()
	in.Payload = json.RawMessage(`{}`)
	if _, e := c.Submit(ctx, key, in); e != Conflict("idempotency_conflict") {
		t.Fatal(e)
	}
	s, e := c.Snapshot(ctx, key)
	must(t, e)
	if len(s.Queue) != 1 || s.Revision != 1 {
		t.Fatal(s)
	}
	n := make(chan bool, 20)
	for range 20 {
		wg.Go(func() { _, e := c.Claim(ctx, key, "message"); n <- e == nil })
	}
	wg.Wait()
	close(n)
	count := 0
	for ok := range n {
		if ok {
			count++
		}
	}
	if count != 1 {
		t.Fatal(count)
	}
}
func TestSessionRunCancel(t *testing.T) {
	c := openController(t, filepath.Join(t.TempDir(), "db"))
	ctx := t.Context()
	cmd := input("stop").Command
	cmd.Action = "cancel_operation"
	cmd.Operation = "a"
	_, e := c.Act(ctx, key, cmd)
	must(t, e)
	r, e := c.Submit(ctx, key, input("a"))
	must(t, e)
	if r.State != "cancelled" {
		t.Fatal(r)
	}
	_, e = c.Submit(ctx, key, input("b"))
	must(t, e)
	a, e := c.Claim(ctx, key, "message")
	must(t, e)
	cmd.ID = "stop2"
	cmd.Operation = "b"
	_, e = c.Act(ctx, key, cmd)
	must(t, e)
	if c.Start(ctx, a) != Stale {
		t.Fatal("runner started")
	}
	must(t, c.Finish(ctx, a, "cancelled", ""))
	_, e = c.Submit(ctx, key, input("c"))
	must(t, e)
	b, e := c.Claim(ctx, key, "message")
	must(t, e)
	cmd.ID = "old"
	cmd.Action = "stop"
	cmd.Target = a.ID
	if _, e = c.Act(ctx, key, cmd); e != Stale {
		t.Fatal(e)
	}
	must(t, c.Start(ctx, b))
	if c.Finish(ctx, a, "error", "") != Stale {
		t.Fatal("late finish")
	}
}
func TestSessionRunQueue(t *testing.T) {
	c := openController(t, filepath.Join(t.TempDir(), "db"))
	ctx := t.Context()
	r, e := c.Submit(ctx, key, input("a"))
	must(t, e)
	a, e := c.Claim(ctx, key, "message")
	must(t, e)
	must(t, c.Start(ctx, a))
	_, e = c.Submit(ctx, key, input("b"))
	must(t, e)
	must(t, c.Finish(ctx, a, "error", "model_switch_context_exceeded"))
	_, e = c.Submit(ctx, key, input("c"))
	must(t, e)
	s, e := c.Snapshot(ctx, key)
	must(t, e)
	if s.Pause == "" || len(s.Queue) != 3 || s.Queue[0].ID != r.Item || s.Queue[0].State != "blocked" || string(s.Queue[0].Payload) != string(input("a").Payload) {
		t.Fatal(s)
	}
	cmd := input("edit").Command
	cmd.Item = r.Item
	cmd.Action = "begin_edit"
	cmd.Version = s.Queue[0].Version
	_, e = c.Act(ctx, key, cmd)
	must(t, e)
	cmd.ID = "edit2"
	if _, e = c.Act(ctx, key, cmd); e != Conflict("stale_revision") {
		t.Fatal(e)
	}
	cmd.EditID = "edit"
	cmd.ID = "save"
	cmd.Version++
	cmd.Action = "save_edit"
	cmd.Message = "fixed"
	_, e = c.Act(ctx, key, cmd)
	must(t, e)
	s, e = c.Snapshot(ctx, key)
	must(t, e)
	cmd.ID = "resume"
	cmd.Action = "resume"
	cmd.Revision = s.Revision
	_, e = c.Act(ctx, key, cmd)
	must(t, e)
	b, e := c.Claim(ctx, key, "message")
	must(t, e)
	if b.Item.ID != r.Item {
		t.Fatal("lost FIFO")
	}
}
func TestSessionRunCrashMatrix(t *testing.T) {
	if path := os.Getenv("TUKA_RUN_CRASH_CHILD"); path != "" {
		c := openController(t, path)
		ctx := context.Background()
		_, e := c.Submit(ctx, key, input("a"))
		must(t, e)
		stage := os.Getenv("TUKA_RUN_STAGE")
		if stage == "accepted" {
			os.Exit(42)
		}
		a, e := c.Claim(ctx, key, "message")
		must(t, e)
		if stage == "claimed" {
			os.Exit(42)
		}
		must(t, c.Start(ctx, a))
		if stage == "running" {
			os.Exit(42)
		}
		must(t, c.Delivery(ctx, a, "fixture", 0, ""))
		if stage == "finished" {
			must(t, c.Finish(ctx, a, "cancelled", ""))
		}
		os.Exit(42)
	}
	for _, stage := range []string{"accepted", "claimed", "running", "delivery", "finished"} {
		t.Run(stage, func(t *testing.T) {
			path := filepath.Join(t.TempDir(), "db")
			cmd := exec.CommandContext(t.Context(), os.Args[0], "-test.run=^TestSessionRunCrashMatrix$")
			cmd.Env = append(os.Environ(), "TUKA_RUN_CRASH_CHILD="+path, "TUKA_RUN_STAGE="+stage)
			out, e := cmd.CombinedOutput()
			var exit *exec.ExitError
			if !errors.As(e, &exit) || exit.ExitCode() != 42 {
				t.Fatalf("%v %s", e, out)
			}
			c := openController(t, path)
			for range 2 {
				must(t, c.Recover(t.Context()))
				s, e := c.Snapshot(t.Context(), key)
				must(t, e)
				if s.Active != nil || stage != "finished" && s.Pause != "restart" || stage == "finished" && len(s.Queue) != 0 || (stage == "running" || stage == "delivery") && s.Gate != "needs_review" {
					t.Fatal(s)
				}
				if stage == "delivery" || stage == "finished" {
					var state string
					must(t, c.DB.QueryRow(`SELECT state FROM tuka_run_deliveries`).Scan(&state))
					if state != "delivery_unknown" || s.LastError == nil || s.LastError.Code != state || s.LastError.Run == "" {
						t.Fatal(state)
					}
				}
				keys, e := c.Ready(t.Context())
				must(t, e)
				if len(keys) != 0 {
					t.Fatal(keys)
				}
			}
		})
	}
}
