package runtime

import (
	"context"
	"errors"
	"path/filepath"
	"testing"
	"time"

	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

func TestRunningSessionIDsScopedSnapshot(t *testing.T) {
	s := &serializedSessionService{}
	release, _ := s.AcquireRun("app", "alice", "chat", func() {})
	other, _ := s.AcquireRun("app", "alice2", "private", func() {})
	defer other()
	otherApp, _ := s.AcquireRun("other", "alice", "private", func() {})
	defer otherApp()
	if ids := s.RunningSessionIDs("app", "alice"); len(ids) != 1 || ids[0] != "chat" {
		t.Fatalf("wrong running sessions: %v", ids)
	}
	release()
	if ids := s.RunningSessionIDs("app", "alice"); ids == nil || len(ids) != 0 {
		t.Fatalf("expected a non-nil empty snapshot: %v", ids)
	}
}

func TestBackgroundCommitWaitsForNoRunAndDoesNotReportRunning(t *testing.T) {
	svc := &serializedSessionService{}
	releaseBackground, ok := svc.TryAcquireBackgroundCommit("app", "alice", "chat")
	if !ok {
		t.Fatal("cannot reserve background commit")
	}
	backgroundReleased := false
	defer func() {
		if !backgroundReleased {
			releaseBackground()
		}
	}()
	if svc.RunActive("app", "alice", "chat") {
		t.Fatal("background commit was reported as a run")
	}
	if _, ok := svc.TryAcquireBackgroundCommit("app", "alice", "chat"); ok {
		t.Fatal("second background commit acquired the same session")
	}

	started := make(chan struct{})
	acquired := make(chan func(), 1)
	go func() {
		close(started)
		release, _ := svc.AcquireRun("app", "alice", "chat", func() {})
		acquired <- release
	}()
	<-started
	select {
	case release := <-acquired:
		if release != nil {
			release()
		}
		t.Fatal("AcquireRun returned before the background commit finished")
	case <-time.After(20 * time.Millisecond):
	}

	releaseBackground()
	backgroundReleased = true
	select {
	case release := <-acquired:
		if release == nil {
			t.Fatal("waiting run failed to acquire the session")
		}
		defer release()
	case <-time.After(time.Second):
		t.Fatal("waiting run did not acquire the session")
	}
	attempted := make(chan bool, 1)
	go func() {
		release, ok := svc.TryAcquireBackgroundCommit("app", "alice", "chat")
		if ok {
			release()
		}
		attempted <- ok
	}()
	select {
	case ok := <-attempted:
		if ok {
			t.Fatal("background commit acquired an active session")
		}
	case <-time.After(time.Second):
		t.Fatal("background commit waited for the active run")
	}
}

func TestBeginRollbackWaitsForBackgroundCommitAndHonorsCancellation(t *testing.T) {
	svc := &serializedSessionService{}
	releaseBackground, ok := svc.TryAcquireBackgroundCommit("app", "alice", "chat")
	if !ok {
		t.Fatal("cannot reserve background commit")
	}
	timed, cancel := context.WithTimeout(t.Context(), 20*time.Millisecond)
	defer cancel()
	_, err := svc.BeginRollback(timed, "app", "alice", "chat")
	releaseBackground()
	if !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("rollback waiting for background commit returned %v, want deadline exceeded", err)
	}
	release, err := svc.BeginRollback(t.Context(), "app", "alice", "chat")
	if err != nil {
		t.Fatal(err)
	}
	defer release()
	if _, ok := svc.TryAcquireBackgroundCommit("app", "alice", "chat"); ok {
		t.Fatal("background commit acquired a session reserved for rollback")
	}
}

func TestBeginRollbackReservesSessionAndTimesOutWithoutTruncation(t *testing.T) {
	services, err := NewPersistentServices(context.Background(), filepath.Join(t.TempDir(), "chat.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = services.Close() }()
	svc := services.Sessions.(*serializedSessionService)
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	finish, ok := svc.AcquireRun("app", "alice", "chat", cancel)
	if !ok {
		t.Fatal("cannot start run")
	}
	timed, stop := context.WithTimeout(context.Background(), 20*time.Millisecond)
	defer stop()
	if _, err := svc.BeginRollback(timed, "app", "alice", "chat"); !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("slow cleanup did not time out: %v", err)
	}
	if ctx.Err() == nil {
		t.Fatal("run was not cancelled")
	}
	finish()
	// A timeout must release its reservation, while a successful reservation
	// blocks both HTTP and Feishu starts until the caller finishes truncation.
	release, err := svc.BeginRollback(context.Background(), "app", "alice", "chat")
	if err != nil {
		t.Fatal(err)
	}
	if finish, ok := svc.AcquireRun("app", "alice", "chat", cancel); ok {
		finish()
		t.Fatal("new run started during rollback")
	}
	if _, err := svc.BeginRollback(context.Background(), "app", "alice", "chat"); !errors.Is(err, ErrSessionBusy) {
		t.Fatalf("overlapping rollback: %v", err)
	}
	release()
	finish, ok = svc.AcquireRun("app", "alice", "chat", cancel)
	if !ok {
		t.Fatal("reservation leaked")
	}
	finish()
}

func TestRollbackHistoryStateAndAtomicity(t *testing.T) {
	ctx := context.Background()
	services, err := NewPersistentServices(ctx, filepath.Join(t.TempDir(), "chat.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = services.Close() }()
	svc := services.Sessions.(*serializedSessionService)
	created, err := svc.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "alice", SessionID: "chat", State: map[string]any{"modelProvider": "openai", "title": "title", "starred": true}})
	if err != nil {
		t.Fatal(err)
	}
	var ids []string
	for i, author := range []string{"user", "agent", "user", "agent", "user", "agent"} {
		e := session.NewEvent(ctx, "turn")
		e.Timestamp = time.Now().Add(time.Duration(i) * time.Millisecond)
		e.Author = author
		e.Content = &genai.Content{Role: author, Parts: []*genai.Part{{Text: "message", ThoughtSignature: []byte("opaque")}}}
		if i == 1 {
			e.Actions.StateDelta["skill"] = "old"
		}
		if i == 3 {
			e.Actions.StateDelta["skill"] = "new"
			e.Actions.StateDelta["removed"] = true
			e.Actions.StateDelta["chatModelId"] = "gpt-test"
			e.Actions.StateDelta["chatThinkingLevel"] = "low"
		}
		if err := svc.AppendEvent(ctx, created.Session, e); err != nil {
			t.Fatal(err)
		}
		ids = append(ids, e.ID)
	}
	compacted := session.NewEvent(ctx, "compaction")
	compacted.Timestamp = time.Now().Add(7 * time.Millisecond)
	compacted.Author = "user"
	compacted.Actions.Compaction = &session.EventCompaction{CompactedContent: genai.NewContentFromText("removed summary", genai.RoleModel)}
	if err := svc.AppendEvent(ctx, created.Session, compacted); err != nil {
		t.Fatal(err)
	}
	release, acquired := svc.AcquireRun("app", "alice", "chat", func() {})
	if !acquired {
		t.Fatal("cannot acquire run")
	}
	if err := svc.Rollback(ctx, "app", "alice", "chat", ids[2], "default"); !errors.Is(err, ErrSessionBusy) {
		t.Fatalf("active run rollback: %v", err)
	}
	release()
	if err := svc.Rollback(ctx, "app", "bob", "chat", ids[2], "default"); err == nil {
		t.Fatal("cross-user rollback succeeded")
	}
	if err := svc.Rollback(ctx, "app", "alice", "chat", ids[3], "default"); !errors.Is(err, ErrRollbackTarget) {
		t.Fatalf("assistant target: %v", err)
	}
	// Fail halfway through deletion: no partial truncation may be committed.
	_, err = services.db.Exec("CREATE TRIGGER fail_rollback BEFORE DELETE ON events WHEN OLD.id = '" + ids[4] + "' BEGIN SELECT RAISE(ABORT, 'test'); END")
	if err != nil {
		t.Fatal(err)
	}
	if err := svc.Rollback(ctx, "app", "alice", "chat", ids[2], "default"); err == nil {
		t.Fatal("expected transaction failure")
	}
	got, err := svc.Get(ctx, &session.GetRequest{AppName: "app", UserID: "alice", SessionID: "chat"})
	if err != nil || got.Session.Events().Len() != 7 {
		t.Fatalf("non-atomic rollback: %v", err)
	}
	if _, err := services.db.Exec("DROP TRIGGER fail_rollback"); err != nil {
		t.Fatal(err)
	}
	if err := svc.Rollback(ctx, "app", "alice", "chat", ids[2], "default"); err != nil {
		t.Fatal(err)
	}
	got, err = svc.Get(ctx, &session.GetRequest{AppName: "app", UserID: "alice", SessionID: "chat"})
	if err != nil {
		t.Fatal(err)
	}
	if got.Session.Events().Len() != 2 {
		t.Fatalf("events: %d", got.Session.Events().Len())
	}
	if v, _ := got.Session.State().Get("skill"); v != "old" {
		t.Fatalf("state: %v", v)
	}
	if _, err := got.Session.State().Get("removed"); err == nil {
		t.Fatal("removed state survived")
	}
	for e := range got.Session.Events().All() {
		if string(e.Content.Parts[0].ThoughtSignature) != "opaque" {
			t.Fatal("continuation changed")
		}
	}
	if err := svc.Rollback(ctx, "app", "alice", "chat", ids[0], "default"); err != nil {
		t.Fatal(err)
	}
	got, err = svc.Get(ctx, &session.GetRequest{AppName: "app", UserID: "alice", SessionID: "chat"})
	if err != nil || got.Session.Events().Len() != 0 {
		t.Fatalf("first turn rollback: %v", err)
	}
	if v, _ := got.Session.State().Get("modelProvider"); v != "openai" {
		t.Fatal("model lock lost")
	}
	if id, _ := got.Session.State().Get("chatModelId"); id != "gpt-test" {
		t.Fatal("chat model lost")
	}
	if level, _ := got.Session.State().Get("chatThinkingLevel"); level != "low" {
		t.Fatal("chat thinking level lost")
	}
	e := session.NewEvent(ctx, "replacement")
	e.Author = "user"
	e.Content = &genai.Content{Role: "user", Parts: []*genai.Part{{Text: "edited question"}}}
	if err := svc.AppendEvent(ctx, got.Session, e); err != nil {
		t.Fatalf("continue after rollback: %v", err)
	}
}

func TestRollbackSameTimestampAcrossBatches(t *testing.T) {
	ctx := t.Context()
	path := filepath.Join(t.TempDir(), "batch.db")
	svc, err := NewPersistentServices(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	defer svc.Close()
	s := svc.Sessions.(*serializedSessionService)
	c, err := s.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "alice", SessionID: "chat"})
	if err != nil {
		t.Fatal(err)
	}
	ev := session.NewEvent(ctx, "turn")
	ev.Author = "user"
	ev.ID = "0000"
	ev.Content = genai.NewContentFromText("first", genai.RoleUser)
	if err := s.AppendEvent(ctx, c.Session, ev); err != nil {
		t.Fatal(err)
	}
	_, err = svc.DB().Exec(`WITH RECURSIVE seq(i) AS (VALUES(520) UNION ALL SELECT i-1 FROM seq WHERE i>1)
 INSERT INTO events(app_name,user_id,session_id,id,timestamp,author,invocation_id,actions,content)
 SELECT app_name,user_id,session_id,printf('%04d',i),timestamp,author,invocation_id,actions,content FROM seq CROSS JOIN events WHERE id='0000';
 CREATE TRIGGER ignore_last BEFORE DELETE ON events WHEN OLD.id='0520' BEGIN SELECT RAISE(IGNORE); END;`)
	if err != nil {
		t.Fatal(err)
	}
	model := session.NewEvent(ctx, "turn")
	model.ID = "9999"
	model.Timestamp = ev.Timestamp
	model.Author = "agent"
	model.Content = genai.NewContentFromText("model", genai.RoleModel)
	model.Content.Parts[0].ThoughtSignature = []byte(`tuke-provider-continuation-v1:{"version":1,"provider":"openai","items":[{"type":"reasoning","encrypted_content":"opaque"}]}`)
	if err := s.AppendEvent(ctx, c.Session, model); err != nil {
		t.Fatal(err)
	}
	if err := s.Rollback(ctx, "app", "alice", "chat", "0001", "default"); err == nil {
		t.Fatal("ignored partial deletion")
	}
	req := &session.GetRequest{AppName: "app", UserID: "alice", SessionID: "chat"}
	got, err := s.Get(ctx, req)
	if err != nil || got.Session.Events().Len() != 522 {
		t.Fatal("lost events", err)
	}
	if _, err := got.Session.State().Get("modelProvider"); err == nil {
		t.Fatal("metadata escaped failed transaction")
	}
	if _, err := svc.DB().Exec("DROP TRIGGER ignore_last"); err != nil {
		t.Fatal(err)
	}
	if err := s.Rollback(ctx, "app", "alice", "chat", "0001", "default"); err != nil {
		t.Fatal(err)
	}
	if err := svc.Close(); err != nil {
		t.Fatal(err)
	}
	reopened, err := NewPersistentServices(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	defer reopened.Close()
	got, err = reopened.Sessions.Get(ctx, req)
	if err != nil {
		t.Fatal(err)
	}
	events := got.Session.Events()
	if events.Len() != 1 || events.At(0).ID != "0000" {
		t.Fatal("wrong cut")
	}
	if v, _ := got.Session.State().Get("modelProvider"); v != "openai" {
		t.Fatal("lost provider", v)
	}
	for q, want := range map[string]string{"PRAGMA integrity_check": "ok", "SELECT count(*) FROM pragma_foreign_key_check": "0"} {
		var got string
		if err := reopened.ReadDB().QueryRow(q).Scan(&got); err != nil || got != want {
			t.Fatal(q, got, err)
		}
	}
}

func TestRestartAdmission(t *testing.T) {
	svc := &serializedSessionService{}
	release, ok := svc.AcquireRun("a", "u", "s", func() {})
	if !ok || svc.FreezeForRestart() {
		t.Fatal("active run did not block restart")
	}
	release()
	release, ok = svc.TryAcquireBackgroundCommit("a", "u", "s")
	if !ok || svc.FreezeForRestart() {
		t.Fatal("active write did not block restart")
	}
	release()
	if !svc.FreezeForRestart() {
		t.Fatal("idle freeze")
	}
	if _, ok := svc.AcquireRun("a", "u", "s", func() {}); ok {
		t.Fatal("run admitted")
	}
	if _, ok := svc.TryAcquireBackgroundCommit("a", "u", "s"); ok {
		t.Fatal("write admitted")
	}
	if _, err := svc.BeginRollback(t.Context(), "a", "u", "s"); err == nil {
		t.Fatal("rollback admitted")
	}
	if _, ok := svc.TryAcquireFork("a", "u", "s"); ok {
		t.Fatal("fork admitted during restart freeze")
	}
	svc.ThawAfterBusy()
	release, ok = svc.AcquireRun("a", "u", "s", func() {})
	if !ok {
		t.Fatal("not thawed")
	}
	release()
}

func TestForkReservationAllowsRunsAndCoordinatesDestructiveMutations(t *testing.T) {
	svc := &serializedSessionService{}

	// Active run must allow concurrent forks (even multiple at once).
	releaseRun, ok := svc.AcquireRun("a", "u", "s", func() {})
	if !ok {
		t.Fatal("AcquireRun failed")
	}
	releaseFork1, ok := svc.TryAcquireFork("a", "u", "s")
	if !ok {
		t.Fatal("TryAcquireFork should succeed while a run is active")
	}
	releaseFork2, ok := svc.TryAcquireFork("a", "u", "s")
	if !ok {
		t.Fatal("second concurrent TryAcquireFork should succeed")
	}
	// Active fork must block restart freeze and destructive background commits (e.g. delete).
	if svc.FreezeForRestart() {
		t.Fatal("active fork did not block restart")
	}
	releaseRun()
	if _, ok := svc.TryAcquireBackgroundCommit("a", "u", "s"); ok {
		t.Fatal("background commit admitted during active fork")
	}

	// BeginRollback waits for active forks to drain and honors context cancellation.
	timed, cancelTimed := context.WithTimeout(t.Context(), 20*time.Millisecond)
	defer cancelTimed()
	if _, err := svc.BeginRollback(timed, "a", "u", "s"); !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("BeginRollback during fork = %v, want DeadlineExceeded", err)
	}
	releaseFork1()
	// Calling releaseFork1 twice must be idempotent and not close the group early.
	releaseFork1()
	if _, ok := svc.TryAcquireBackgroundCommit("a", "u", "s"); ok {
		t.Fatal("background commit admitted while second fork still active")
	}

	rbDone := make(chan func(), 1)
	go func() {
		rel, err := svc.BeginRollback(t.Context(), "a", "u", "s")
		if err != nil {
			rbDone <- nil
			return
		}
		rbDone <- rel
	}()
	time.Sleep(15 * time.Millisecond)
	releaseFork2()
	var releaseRollback func()
	select {
	case releaseRollback = <-rbDone:
		if releaseRollback == nil {
			t.Fatal("BeginRollback failed after forks drained")
		}
	case <-time.After(time.Second):
		t.Fatal("BeginRollback did not unblock after forks drained")
	}
	// Active rollback must block new forks.
	if _, ok := svc.TryAcquireFork("a", "u", "s"); ok {
		t.Fatal("fork admitted during active rollback")
	}
	releaseRollback()

	// Active background commit (e.g. parent deletion) must block new forks.
	releaseBg, ok := svc.TryAcquireBackgroundCommit("a", "u", "s")
	if !ok {
		t.Fatal("TryAcquireBackgroundCommit failed when idle")
	}
	if _, ok := svc.TryAcquireFork("a", "u", "s"); ok {
		t.Fatal("fork admitted during active background commit")
	}
	releaseBg()
}
