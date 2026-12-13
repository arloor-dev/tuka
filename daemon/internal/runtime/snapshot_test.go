package runtime

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"sync"
	"testing"
	"time"

	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/sessiontestsuite"
	"gorm.io/gorm"
)

// ADK's contract compares event values before and after JSON decoding. Use
// its unmodified writer here: Tuka additionally injects int64 activity time,
// which ADK returns as float64. Product writes are covered below.
type contractSessions struct{ *serializedSessionService }

func (s contractSessions) AppendEvent(ctx context.Context, current session.Session, ev *session.Event) error {
	return s.next.AppendEvent(ctx, current, ev)
}

func TestSessionServiceContract(t *testing.T) {
	for _, mode := range []string{"adk", "shared", "reader"} {
		t.Run(mode, func(t *testing.T) {
			sessiontestsuite.RunServiceTests(t, sessiontestsuite.SuiteOptions{SupportsUserProvidedSessionID: true, ChecksRequestedAuthConfigs: true}, func(t *testing.T) session.Service {
				svc, err := newPersistentServices(t.Context(), filepath.Join(t.TempDir(), "contract.db"), mode == "reader")
				if err != nil {
					t.Fatal(err)
				}
				t.Cleanup(func() { svc.Close() })
				if mode == "adk" {
					return svc.Sessions.(*serializedSessionService).next
				}
				return contractSessions{svc.Sessions.(*serializedSessionService)}
			})
		})
	}
}

func TestReadPoolReopen(t *testing.T) {
	ctx := t.Context()
	name := "会话 # %23.db"
	if runtime.GOOS != "windows" {
		name += "?"
	}
	path := filepath.Join(t.TempDir(), name)
	for i := 0; i < 2; i++ {
		svc, err := NewPersistentServices(ctx, path)
		if err != nil {
			t.Fatal(err)
		}
		defer svc.Close()
		if _, err := os.Stat(path); err != nil {
			t.Fatal(err)
		}
		if svc.DB().Stats().MaxOpenConnections != 1 || svc.ReadDB().Stats().MaxOpenConnections != 4 {
			t.Fatal("wrong pool limits")
		}
		var conns []*sql.Conn
		for range 4 {
			c, err := svc.ReadDB().Conn(ctx)
			if err != nil {
				t.Fatal(err)
			}
			conns = append(conns, c)
			defer c.Close()
			for q, want := range map[string]string{"PRAGMA query_only": "1", "PRAGMA busy_timeout": "5000", "PRAGMA journal_mode": "wal", "PRAGMA integrity_check": "ok"} {
				var got string
				if err := c.QueryRowContext(ctx, q).Scan(&got); err != nil || got != want {
					t.Fatalf("%s: %s %v", q, got, err)
				}
			}
			if _, err := c.ExecContext(ctx, "CREATE TABLE forbidden(x)"); err == nil {
				t.Fatal("reader allowed DDL")
			}
		}
		for _, c := range conns {
			c.Close()
		}
		var fk int
		if err := svc.DB().QueryRow("PRAGMA foreign_keys").Scan(&fk); err != nil || fk != 1 {
			t.Fatalf("foreign keys: %d %v", fk, err)
		}
		if err := svc.DB().QueryRow("PRAGMA foreign_key_check").Scan(&fk); !errors.Is(err, sql.ErrNoRows) {
			t.Fatalf("foreign_key_check: %v", err)
		}
		if err := svc.Close(); err != nil {
			t.Fatal(err)
		}
	}
}

func TestReadSnapshotDoesNotBlockWriter(t *testing.T) {
	ctx, cancel := context.WithTimeout(t.Context(), 10*time.Second)
	defer cancel()
	path := filepath.Join(t.TempDir(), "snapshot.db")
	svc, err := NewPersistentServices(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	defer svc.Close()
	s := svc.Sessions.(*serializedSessionService)
	req := &session.GetRequest{AppName: "a", UserID: "u", SessionID: "s"}
	for _, id := range []string{"s", "other"} {
		if _, err := s.Create(ctx, &session.CreateRequest{AppName: "a", UserID: "u", SessionID: id}); err != nil {
			t.Fatal(err)
		}
	}
	writable, err := s.Get(ctx, req)
	if err != nil {
		t.Fatal(err)
	}
	other, err := s.Get(ctx, &session.GetRequest{AppName: "a", UserID: "u", SessionID: "other"})
	if err != nil {
		t.Fatal(err)
	}
	reached, resume := make(chan struct{}), make(chan struct{})
	var once sync.Once
	if err := s.reader.Callback().Query().After("gorm:query").Register("test:hold", func(tx *gorm.DB) {
		if tx.Statement.Table == "sessions" {
			once.Do(func() {
				close(reached)
				select {
				case <-resume:
				case <-ctx.Done():
				}
			})
		}
	}); err != nil {
		t.Fatal(err)
	}
	done := make(chan error, 1)
	go func() {
		old, err := s.Get(ctx, req)
		if err == nil {
			if old.Session.Events().Len() != 0 {
				err = errors.New("snapshot saw new event")
			}
			for _, key := range []string{"seq", "user:seq", "app:seq"} {
				if _, e := old.Session.State().Get(key); e == nil {
					err = fmt.Errorf("snapshot saw new %s", key)
				}
			}
		}
		done <- err
	}()
	select {
	case <-reached:
	case <-ctx.Done():
		t.Fatal(ctx.Err())
	}
	finish, ok := s.AcquireRun("a", "u", "other", func() {})
	if !ok || !s.RunActive("a", "u", "other") || !s.CancelRun("a", "u", "other") {
		t.Fatal("run registration")
	}
	finish()
	if err := s.AppendEvent(ctx, other.Session, session.NewEvent(ctx, "other")); err != nil {
		t.Fatal(err)
	}
	for i := 1; i <= 10; i++ {
		ev := session.NewEvent(ctx, "inv")
		ev.ID = fmt.Sprintf("%02d", i)
		ev.Author = "agent"
		ev.Actions.StateDelta = map[string]any{"seq": ev.ID, "app:seq": ev.ID, "user:seq": ev.ID}
		if err := s.AppendEvent(ctx, writable.Session, ev); err != nil {
			t.Fatal(err)
		}
	}
	if fi, err := os.Stat(path + "-wal"); err != nil || fi.Size() == 0 {
		t.Fatal("expected active WAL", err)
	}
	close(resume)
	if err := <-done; err != nil {
		t.Fatal(err)
	}
	after, err := s.Get(ctx, req)
	if err != nil {
		t.Fatal(err)
	}
	events := after.Session.Events()
	if events.Len() != 10 {
		t.Fatal(events.Len())
	}
	for _, key := range []string{"seq", "app:seq", "user:seq"} {
		v, _ := after.Session.State().Get(key)
		if v != events.At(9).ID {
			t.Fatal(key, v)
		}
	}
	var busy, log, checkpointed int
	if err := svc.DB().QueryRow("PRAGMA wal_checkpoint(TRUNCATE)").Scan(&busy, &log, &checkpointed); err != nil || busy != 0 || log != 0 {
		t.Fatalf("checkpoint: %d %d %v", busy, log, err)
	}
}

func TestConcurrentSessionSequence(t *testing.T) {
	ctx, cancel := context.WithTimeout(t.Context(), 15*time.Second)
	defer cancel()
	svc, err := NewPersistentServices(ctx, filepath.Join(t.TempDir(), "seq.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer svc.Close()
	s := svc.Sessions
	c, err := s.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "alice", SessionID: "chat"})
	if err != nil {
		t.Fatal(err)
	}
	req := &session.GetRequest{AppName: "app", UserID: "alice", SessionID: "chat"}
	stale, err := s.Get(ctx, req)
	if err != nil {
		t.Fatal(err)
	}
	var wg sync.WaitGroup
	for range 4 {
		wg.Go(func() {
			for range 32 {
				got, err := s.Get(ctx, req)
				if err != nil {
					t.Error(err)
					return
				}
				ev := got.Session.Events()
				if ev.Len() == 0 {
					continue
				}
				last := ev.At(ev.Len() - 1)
				seq, _ := got.Session.State().Get("seq")
				if seq != last.ID || last.ID != fmt.Sprint(ev.Len()) {
					t.Errorf("mixed snapshot: state=%v event=%s length=%d", seq, last.ID, ev.Len())
					return
				}
			}
		})
	}
	for i := 1; i <= 32; i++ {
		ev := session.NewEvent(ctx, "inv")
		ev.ID = fmt.Sprint(i)
		ev.Timestamp = c.Session.LastUpdateTime().Add(time.Millisecond)
		ev.Actions.StateDelta["seq"] = ev.ID
		if err := s.AppendEvent(ctx, c.Session, ev); err != nil {
			t.Error(err)
			break
		}
	}
	wg.Wait()
	if err := s.AppendEvent(ctx, stale.Session, session.NewEvent(ctx, "stale")); err == nil {
		t.Fatal("stale write accepted")
	}
	if err := s.Delete(ctx, &session.DeleteRequest{AppName: "app", UserID: "alice", SessionID: "chat"}); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "alice", SessionID: "chat"}); err != nil {
		t.Fatal(err)
	}
	got, err := s.Get(ctx, req)
	if err != nil || got.Session.Events().Len() != 0 {
		t.Fatal("recreated session inherited events", err)
	}
}
