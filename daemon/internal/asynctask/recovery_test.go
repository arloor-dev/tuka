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
	_, cancel := context.WithCancelCause(context.Background())
	m.tasks["test"] = &task{
		cancel: cancel,
		record: record{
			Owner: owner, RunID: r.ID, Receipt: "receipt", Background: true,
			View: View{ID: "test", Status: "running", Command: "private command"},
		},
	}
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
	data, err := json.Marshal(n)
	if err != nil || n.Delivery != "" || n.Ack || bytes.Contains(data, []byte("prepared")) {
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
	if len(views) != 4 {
		t.Fatal("missing interrupted task")
	}
	for _, v := range views {
		if v.Status != "interrupted" || !v.Expired || len(m.tasks[v.ID].Notices) != 1 {
			t.Fatalf("bad recovery %+v", v)
		}
	}
}

func TestAsyncRevokedWhileQueued(t *testing.T) {
	ctx, cancel := context.WithTimeout(t.Context(), 3*time.Second)
	defer cancel()
	m := New(nil, nil, nil)
	m.LogRoot = t.TempDir()
	_ = m.Recover(ctx)
	defer m.Close(ctx)
	o := Owner{Session: "test"}
	ch := make(chan struct{})
	rec := record{Owner: o, View: View{ID: "queued", Status: "reserved"}, Background: true, Origin: Origin{Remote: true, Revoked: ch}}
	execute := func(ctx context.Context, _ *Capture) (Result, error) { <-ctx.Done(); return Result{}, ctx.Err() }
	if _, err := m.start(ctx, rec, true, execute); err != nil {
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
	if _, err := m.start(ctx, rec, true, execute); err == nil {
		t.Fatal("revoked lease started a task")
	}
}
