package asynctask

import (
	"bytes"
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"log/slog"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	_ "github.com/mattn/go-sqlite3"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

func TestAsyncSlowWriterDiagnostics(t *testing.T) {
	db, err := sql.Open("sqlite3", filepath.Join(t.TempDir(), "tasks.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	db.SetMaxOpenConns(1)
	if err := Migrate(t.Context(), db); err != nil {
		t.Fatal(err)
	}
	m := New(db, nil, nil)
	var logs bytes.Buffer
	m.Logger = slog.New(slog.NewTextHandler(&logs, nil))
	conn, err := db.Conn(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	owner := Owner{Session: "first"}
	_, r := m.Bind(t.Context(), owner, Origin{}, true, false)
	m.tasks["test"] = &task{record: record{Owner: owner, RunID: r.ID, Receipt: "receipt",
		View: View{ID: "test", Finished: time.Now().UnixMilli(), Status: "succeeded", Command: "private command"}}}
	done := make(chan struct{})
	go func() { r.Finish(true); close(done) }()
	deadline := time.Now().Add(time.Second)
	for db.Stats().WaitCount == 0 {
		if time.Now().After(deadline) {
			t.Fatal("task writer did not wait for the connection")
		}
		time.Sleep(time.Millisecond)
	}
	time.AfterFunc(slowTaskOperation+50*time.Millisecond, func() { _ = conn.Close() })
	m.Snapshot(Owner{Session: "other"})
	<-done
	output := logs.String()
	if !strings.Contains(output, "slow_async_save") || !strings.Contains(output, "slow_async_lock_wait") ||
		!strings.Contains(output, "operation=Snapshot") || strings.Contains(output, "private command") {
		t.Fatalf("unexpected diagnostics: %s", output)
	}
}

func TestAsyncLegacyPreparationIsNotDelivery(t *testing.T) {
	var n Notice
	if err := json.Unmarshal([]byte(`{"id":"n","kind":"terminal","prepared":"old-intent"}`), &n); err != nil {
		t.Fatal(err)
	}
	task := &task{record: record{Notices: []Notice{n}, Background: true, Receipt: "receipt"}}
	data, err := json.Marshal(n)
	if err != nil || !task.pending() || bytes.Contains(data, []byte("prepared")) {
		t.Fatalf("legacy intent consumed or persisted: %s %v", data, err)
	}
}

// A real subprocess exits without closing the DB or running worker cleanup.
// No PID or frozen input is needed to recover; even a committed receipt cannot
// authorize re-executing an unknown external effect.
func TestAsyncCrashRecovery(t *testing.T) {
	path := os.Getenv("TUKA_TEST_ASYNC_CHILD_DB")
	child := path != ""
	if !child {
		path = filepath.Join(t.TempDir(), "crash.db")
		cmd := exec.CommandContext(t.Context(), os.Args[0], "-test.run=^TestAsyncCrashRecovery$")
		cmd.Env = append(os.Environ(), "TUKA_TEST_ASYNC_CHILD_DB="+path)
		out, err := cmd.CombinedOutput()
		var exit *exec.ExitError
		if !errors.As(err, &exit) || exit.ExitCode() != 79 {
			t.Fatalf("fixture did not reach crash barrier: %v %s", err, out)
		}
	}
	db, err := sql.Open("sqlite3", path+"?_journal_mode=WAL")
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	db.SetMaxOpenConns(1)
	if err = Migrate(t.Context(), db); err != nil {
		t.Fatal(err)
	}
	o := Owner{App: "a", Session: "s", User: "u", Agent: "main"}
	m := New(db, nil, nil)
	if err = m.Recover(t.Context()); err != nil {
		t.Fatal(err)
	}
	if child {
		for _, status := range []string{"reserved", "queued", "running", "cancelling"} {
			task := &task{record: record{Owner: o, View: View{ID: status, Status: status, Tool: "shell"}, Anchor: status, Background: true, Receipt: "receipt"}}
			if err = m.save(task); err != nil {
				t.Fatal(err)
			}
		}
		os.Exit(79)
	}
	defer m.Close(t.Context())
	views := m.Snapshot(o)
	if len(views) != 4 || len(m.Due()) != 0 {
		t.Fatal("missing or rescheduled interrupted task")
	}
	for _, v := range views {
		if v.Status != "interrupted" || !v.Expired || len(m.tasks[v.ID].Notices) != 1 {
			t.Fatalf("bad recovery %+v", v)
		}
	}
}

func TestAsyncClaimBoundAndNewIntent(t *testing.T) {
	ctx := t.Context()
	m := New(nil, nil, nil)
	_ = m.Recover(ctx)
	o := Owner{App: "a", Session: "s", User: "u", Agent: "main"}
	v := &task{record: record{Owner: o, View: View{ID: "t", Status: "succeeded", Finished: time.Now().UnixMilli()}, UserEvent: "first", Background: true, Receipt: "fr"}}
	m.tasks[v.ID] = v
	for i := range 5 {
		v.notice("output_match", nil)
		v.wakeAt = time.Time{}
		_ = m.commit(v)
		batch := m.Due()
		if i == 4 {
			if len(batch) != 0 {
				t.Fatal("fifth automatic turn")
			}
			break
		}
		if len(batch) != 1 || !m.Claim(batch[0]) || m.Claim(batch[0]) || !m.eligible(o, "first", []string{v.Notices[i].ID}) {
			t.Fatalf("bad wake %d", i+1)
		}
		v.Notices[i].Ack = true
	}
	v.Wakes = 0
	v.wakeAt = time.Time{}
	_ = m.commit(v)
	e := session.NewEvent(ctx, "next")
	e.Author = "user"
	e.Content = genai.NewContentFromText("new intent", genai.RoleUser)
	m.stored(o, e, true)
	if len(m.Due()) != 0 || len(m.Snapshot(o)) != 1 {
		t.Fatal("passive tasks should remain visible")
	}
}

func TestAsyncRevokedWhileQueued(t *testing.T) {
	ctx, cancel := context.WithTimeout(t.Context(), 3*time.Second)
	defer cancel()
	m := New(nil, nil, nil)
	_ = m.Recover(ctx)
	defer m.Close(ctx)
	o := Owner{Session: "test"}
	ch := make(chan struct{})
	rec := record{Owner: o, View: View{ID: "queued", Status: "reserved"}, Background: true, Origin: Origin{Remote: true, Revoked: ch}}
	execute := func(ctx context.Context, _ *Capture) (Result, error) { <-ctx.Done(); return Result{}, ctx.Err() }
	if _, err := m.start(ctx, rec, 0, nil, execute); err != nil {
		t.Fatal(err)
	}
	close(ch)
	_, r := m.Bind(ctx, o, Origin{}, true, false)
	if _, err := r.Wait(ctx, []string{rec.ID}, true, time.Second); err != nil {
		t.Fatal(err)
	}
	if v := m.Snapshot(o)[0]; v.Status != "cancelled" || v.StopReason != "permission_revoked" {
		t.Fatal(v)
	}
	if _, err := m.start(ctx, rec, 0, nil, execute); err == nil {
		t.Fatal("revoked lease started a task")
	}
}
