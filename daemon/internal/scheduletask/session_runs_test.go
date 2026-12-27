package scheduletask

import (
	"encoding/json"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/sessionrun"
)

func TestSessionRunOccurrences(t *testing.T) {
	ctx := t.Context()
	db := openTestDB(t)
	s, e := NewStore(ctx, db)
	if e != nil {
		t.Fatal(e)
	}
	if e = sessionrun.Migrate(ctx, db); e != nil {
		t.Fatal(e)
	}
	if e = Migrate(ctx, db); e != nil {
		t.Fatal(e)
	}
	c := sessionrun.New(db, nil, "boot")
	s.App, s.Runs = "app", c
	svc := NewService(s, nil, nil)
	task, e := svc.Create(ctx, "owner", Draft{Name: "fixture", Prompt: "test", Kind: KindDaily, TimeOfDay: "09:00", Timezone: "Asia/Shanghai", Enabled: true})
	if e != nil {
		t.Fatal(e)
	}
	now := *task.NextRunAt
	c.Frozen.Store(true)
	if _, e = s.ClaimDue(ctx, now, 2); e == nil {
		t.Fatal("partial claim")
	}
	c.Frozen.Store(false)
	due, e := s.ClaimDue(ctx, now, 2)
	if e != nil || len(due) != 1 {
		t.Fatal(e, len(due))
	}
	if again, e := s.ClaimDue(ctx, now, 2); e != nil || len(again) != 0 {
		t.Fatal("duplicate claim")
	}
	if e = c.Recover(ctx); e != nil {
		t.Fatal(e)
	}
	manual, e := s.ClaimManual(ctx, "owner", task.ID, now.Add(time.Hour))
	if e != nil {
		t.Fatal(e)
	}
	got, e := s.Get(ctx, "owner", task.ID)
	if e != nil || len(got.Pending) != 2 || got.Pending[0].Pause != "restart" || got.Pending[0].Session == got.Pending[1].Session || manual.OccurrenceID == due[0].OccurrenceID {
		t.Fatal(e, got.Pending)
	}
	if e = s.Finish(ctx, "owner", task.ID, due[0].OccurrenceID, StatusSuccess, "", got.Pending[0].Session, now); e != ErrNotFound {
		t.Fatal(e)
	}
	if e = s.Finish(ctx, "owner", task.ID, due[0].OccurrenceID, StatusError, "", got.Pending[0].Session, now); e != ErrNotFound {
		t.Fatal(e)
	}
	got, e = s.Get(ctx, "owner", task.ID)
	if e != nil || got.LastStatus != StatusRunning || len(got.Pending) != 1 {
		t.Fatal(e, got.Pending)
	}
	k := sessionrun.Key{App: "app", User: "owner", Session: got.Pending[0].Session}
	snap, err := c.Snapshot(ctx, k)
	if err != nil || len(snap.Queue) != 1 {
		t.Fatal(err)
	}
	if _, err = c.Act(ctx, k, sessionrun.Command{ID: "remove", Namespace: "client", Issued: time.Now().UnixMilli(), Action: "remove", Item: snap.Queue[0].ID, Version: snap.Queue[0].Version}); err != nil {
		t.Fatal(err)
	}
	got, e = s.Get(ctx, "owner", task.ID)
	if e != nil || got.LastStatus != StatusSkipped || len(got.Pending) != 0 {
		t.Fatal(e, got.LastStatus)
	}
	manual, e = s.ClaimManual(ctx, "owner", task.ID, now.Add(2*time.Hour))
	if e != nil {
		t.Fatal(e)
	}
	if e = s.Delete(ctx, "owner", task.ID); e != nil {
		t.Fatal(e)
	}
	r, e := c.Lookup(ctx, sessionrun.Key{App: "app", User: "owner"}, "schedule", manual.OccurrenceID)
	if e != nil || r.State != "cancelled" {
		t.Fatal(e, r)
	}
}

func TestSessionRunLateAndFailedSchedule(t *testing.T) {
	ctx := t.Context()
	db := openTestDB(t)
	store, err := NewStore(ctx, db)
	if err != nil {
		t.Fatal(err)
	}
	svc := NewService(store, nil, nil)
	task, err := svc.Create(ctx, "owner", Draft{Name: "fixture", Prompt: "test", Kind: KindDaily, TimeOfDay: "09:00", Timezone: "UTC", Enabled: true})
	if err != nil {
		t.Fatal(err)
	}
	now := *task.NextRunAt
	due, err := store.ClaimDue(ctx, now, 1)
	if err != nil || len(due) != 1 {
		t.Fatal(err)
	}
	if err = sessionrun.Migrate(ctx, db); err != nil {
		t.Fatal(err)
	}
	if err = Migrate(ctx, db); err != nil {
		t.Fatal(err)
	}
	c := sessionrun.New(db, nil, "boot")
	store.Runs, store.App = c, "app"
	next, err := store.ClaimManual(ctx, "owner", task.ID, now.Add(2*time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	sched := NewScheduler(svc, &stubRunner{}, nil)
	sched.Runs = c
	var statuses []string
	sched.SetOnFinished(func(task Task, status, sid, message string) { statuses = append(statuses, status) })
	payload, err := json.Marshal(due[0])
	if err != nil {
		t.Fatal(err)
	}
	a := sessionrun.Attempt{Key: sessionrun.Key{App: "app", User: "owner", Session: "sess-1"}, Item: sessionrun.Item{Origin: "schedule", Payload: payload}}
	if err = sched.ExecuteQueued(ctx, a); err != nil {
		t.Fatal(err)
	}
	if err = sched.settle(ctx, due[0], StatusSuccess, "", a.Session); err != nil {
		t.Fatal(err)
	}
	got, err := store.Get(ctx, "owner", task.ID)
	if err != nil || got.LastStatus != StatusRunning || len(statuses) != 1 || statuses[0] != StatusSuccess {
		t.Fatal(err, got, statuses)
	}
	sched.runner = nil
	k := sessionrun.Key{App: "app", User: "owner", Session: next.Pending[0].Session}
	a, err = c.Claim(ctx, k, "message")
	if err != nil {
		t.Fatal(err)
	}
	if err = c.Start(ctx, a); err != nil {
		t.Fatal(err)
	}
	err = sched.ExecuteQueued(ctx, a)
	if err != sessionrun.Conflict("schedule_failed") {
		t.Fatal(err)
	}
	if err = c.Finish(ctx, a, "error", err.Error()); err != nil {
		t.Fatal(err)
	}
	got, err = store.Get(ctx, "owner", task.ID)
	if err != nil || got.LastStatus != StatusError || len(got.Pending) != 0 || len(statuses) != 2 || statuses[1] != StatusError {
		t.Fatal(err, got, statuses)
	}
	snap, err := c.Snapshot(ctx, k)
	if err != nil || len(snap.Queue) != 0 || snap.Gate != "ready" || snap.Pause != "" {
		t.Fatal(err, snap)
	}
}
