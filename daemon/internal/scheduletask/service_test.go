package scheduletask

import (
	"context"
	"database/sql"
	"errors"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"github.com/glebarez/sqlite"
)

type stubRunner struct {
	mu        sync.Mutex
	calls     int
	lastOID   string
	lastTitle string
	done      chan struct{}
}

func (r *stubRunner) RunScheduled(_ context.Context, _, openID, _, title, _ string) (string, error) {
	r.mu.Lock()
	r.calls++
	r.lastOID = openID
	r.lastTitle = title
	r.mu.Unlock()
	if r.done != nil {
		select {
		case r.done <- struct{}{}:
		default:
		}
	}
	return "sess-1", nil
}

func openTestDB(t *testing.T) *sql.DB {
	t.Helper()
	db, err := sql.Open(sqlite.DriverName, "file:"+filepath.ToSlash(filepath.Join(t.TempDir(), "sched.db")))
	if err != nil {
		t.Fatal(err)
	}
	db.SetMaxOpenConns(1)
	t.Cleanup(func() { _ = db.Close() })
	return db
}

func TestSQLiteScheduleLifecycleAndLocalRun(t *testing.T) {
	ctx := context.Background()
	store, err := NewStore(ctx, openTestDB(t))
	if err != nil {
		t.Fatal(err)
	}
	svc := NewService(store, nil, nil)
	baseNow := time.Date(2026, 5, 1, 8, 0, 0, 0, time.UTC)
	svc.now = func() time.Time { return baseNow }

	created, err := svc.Create(ctx, "local", Draft{
		Name:      "早报",
		Prompt:    "总结今日待办",
		Kind:      KindDaily,
		TimeOfDay: "09:00",
		Timezone:  "UTC",
		Enabled:   true,
	})
	if err != nil {
		t.Fatal(err)
	}
	if created.ID == 0 || !created.Enabled || created.NextRunAt == nil {
		t.Fatalf("unexpected task: %+v", created)
	}

	runner := &stubRunner{done: make(chan struct{}, 1)}
	scheduler := NewScheduler(svc, runner, nil)
	svc.BindScheduler(scheduler)

	// Due claim at 09:01 UTC should execute locally even without Feishu binding.
	svc.now = func() time.Time { return baseNow.Add(61 * time.Minute) }
	scheduler.tick(ctx)

	got, err := svc.Get(ctx, "local", created.ID)
	if err != nil {
		t.Fatal(err)
	}
	if got.LastStatus != StatusSuccess || got.LastSession != "sess-1" {
		t.Fatalf("unexpected status after tick: %+v", got)
	}
	if runner.lastTitle != "早报 05-01 09" {
		t.Fatalf("session title = %q", runner.lastTitle)
	}

	// Manual run works and sets StatusRunning while claiming.
	if _, err := svc.RunNow(ctx, "local", created.ID); err != nil {
		t.Fatal(err)
	}
	select {
	case <-runner.done:
	case <-time.After(3 * time.Second):
		t.Fatal("timed out waiting for manual run")
	}

	if err := svc.Delete(ctx, "local", created.ID); err != nil {
		t.Fatal(err)
	}
	if _, err := svc.Get(ctx, "local", created.ID); !errors.Is(err, ErrNotFound) {
		t.Fatalf("expected ErrNotFound after delete, got %v", err)
	}
}
