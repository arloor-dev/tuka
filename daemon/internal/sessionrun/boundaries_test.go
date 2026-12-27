package sessionrun

import (
	"context"
	"encoding/json"
	"errors"
	"math/rand"
	"path/filepath"
	"strconv"
	"testing"
	"time"
)

func TestSessionRunStaleEditAndPriority(t *testing.T) {
	ctx := t.Context()
	c := openController(t, filepath.Join(t.TempDir(), "wal"))
	first, e := c.Submit(ctx, key, input("first"))
	must(t, e)
	second, e := c.Submit(ctx, key, input("second"))
	must(t, e)
	cmd := input("begin").Command
	cmd.Action = "begin_edit"
	cmd.Version = 1
	cmd.Item = first.Item
	cmd.Authority = "remote:other"
	if _, e = c.Act(ctx, key, cmd); e != Conflict("forbidden") {
		t.Fatal(e)
	}
	cmd.Authority = "local"
	_, e = c.Act(ctx, key, cmd)
	must(t, e)
	if _, e = c.Claim(ctx, key, "message"); e == nil {
		t.Fatal("overtook edit")
	}
	cmd.Action = "save_edit"
	cmd.Version++
	cmd.ID = "save"
	cmd.Message = "late"
	cmd.EditID = "other-device"
	if _, e = c.Act(ctx, key, cmd); e != Conflict("stale_revision") {
		t.Fatal("stole edit", e)
	}
	cmd.EditID = "begin"
	_, e = c.DB.Exec(`UPDATE tuka_run_items SET expiry=1`)
	must(t, e)
	if _, e = c.Act(ctx, key, cmd); e != Conflict("stale_revision") {
		t.Fatal(e)
	}
	keys, e := c.Expire(ctx)
	must(t, e)
	if len(keys) != 1 || keys[0] != key {
		t.Fatal(keys)
	}
	s, e := c.Snapshot(ctx, key)
	must(t, e)
	if s.Pause != "edit_expired" || len(s.Queue) != 2 {
		t.Fatal(s)
	}
	cmd = input("now").Command
	cmd.Action = "send_now"
	cmd.Version = 1
	cmd.Item = second.Item
	cmd.Revision = s.Revision
	_, e = c.Act(ctx, key, cmd)
	must(t, e)
	a, e := c.Claim(ctx, key, "message")
	must(t, e)
	if a.Item.ID != second.Item {
		t.Fatal("wrong priority")
	}
	must(t, c.Finish(ctx, a, "cancelled", ""))
	if _, e = c.Claim(ctx, key, "message"); e == nil {
		t.Fatal("priority released full queue")
	}
}
func TestSessionRunQuestionAndResume(t *testing.T) {
	ctx := t.Context()
	c := openController(t, filepath.Join(t.TempDir(), "wal"))
	r, e := c.Submit(ctx, key, input("root"))
	must(t, e)
	a, e := c.Claim(ctx, key, "message")
	must(t, e)
	must(t, c.Start(ctx, a))
	_, e = c.DB.Exec(`UPDATE tuka_run_items SET event='ev',state='executing';UPDATE tuka_run_attempts SET event='ev'`)
	must(t, e)
	_, e = c.Submit(ctx, key, input("two"))
	must(t, e)
	must(t, c.Finish(ctx, a, "waiting_for_user", ""))
	must(t, c.Recover(ctx))
	if _, e = c.Claim(ctx, key, "message"); e == nil {
		t.Fatal("overtook question")
	}
	for _, result := range []string{"waiting_for_user", "completed"} {
		b, e := c.Claim(ctx, key, "resume")
		must(t, e)
		if b.ID == a.ID || b.Item.ID != r.Item {
			t.Fatal("wrong root")
		}
		must(t, c.Start(ctx, b))
		must(t, c.Finish(ctx, b, result, ""))
	}
	s, e := c.Snapshot(ctx, key)
	must(t, e)
	if s.Gate != "ready" || s.Pause != "restart" || len(s.Queue) != 1 {
		t.Fatal(s)
	}
}
func TestSessionRunRollbackCAS(t *testing.T) {
	ctx := t.Context()
	c := openController(t, filepath.Join(t.TempDir(), "wal"))
	_, e := c.DB.Exec(`CREATE TABLE events(app_name TEXT,user_id TEXT,session_id TEXT,id TEXT)`)
	must(t, e)
	in := input("a")
	_, e = c.Submit(ctx, key, in)
	must(t, e)
	a, e := c.Claim(ctx, key, "message")
	must(t, e)
	_, e = c.Submit(ctx, key, input("b"))
	must(t, e)
	s, e := c.Snapshot(ctx, key)
	must(t, e)
	if c.DeleteBarrier(ctx, key, s.Revision, s.Epoch) == nil || c.Barrier(ctx, key, -1, 0) == nil || c.Barrier(ctx, key, s.Revision-1, 0) == nil {
		t.Fatal("unsafe mutation")
	}
	must(t, c.Barrier(ctx, key, s.Revision, 0))
	if _, e = c.Submit(ctx, key, input("late")); e == nil {
		t.Fatal("admitted")
	}
	must(t, c.ReleaseBarrier(ctx, key, false))
	s, e = c.Snapshot(ctx, key)
	must(t, e)
	if len(s.Queue) != 1 || s.Pause != "mutation_failed" {
		t.Fatal(s)
	}
	cmd := input("rb").Command
	cmd.Action = "rollback"
	cmd.Revision = s.Revision
	_, _, _, e = c.Reserve(ctx, key, cmd)
	must(t, e)
	must(t, c.Barrier(ctx, key, s.Revision, 0))
	tx, e := c.DB.Begin()
	must(t, e)
	must(t, ApplyRollbackTx(WithRollback(ctx, "rb"), tx, key))
	must(t, tx.Commit())
	if c.Finish(ctx, a, "error", "late") != Stale {
		t.Fatal("late finish")
	}
	if _, e = c.Submit(ctx, key, input("old")); e != Conflict("history_changed") {
		t.Fatal(e)
	}
	r, e := c.Submit(ctx, key, in)
	must(t, e)
	if r.State != "rolled_back" {
		t.Fatal(r)
	}
	r, e = c.Lookup(ctx, key, "client", "rb")
	must(t, e)
	if r.State != "rolled_back" {
		t.Fatal(r)
	}
}
func TestSessionRunQueueConversionAndFairness(t *testing.T) {
	ctx := t.Context()
	c := openController(t, filepath.Join(t.TempDir(), "wal"))
	_, e := c.Submit(ctx, key, input("one"))
	must(t, e)
	a, e := c.Claim(ctx, key, "message")
	must(t, e)
	must(t, c.Start(ctx, a))
	in := input("two")
	in.Payload = json.RawMessage(`{"message":"steer"}`)
	r, e := c.Submit(ctx, key, in)
	must(t, e)
	for i, result := range []string{"stale_run", "steered"} {
		cmd := input(result).Command
		cmd.Action = "convert_to_steer"
		cmd.Target = a.ID
		cmd.Item = r.Item
		cmd.Version = int64(1 + i*2)
		rec, text, first, e := c.Reserve(ctx, key, cmd)
		must(t, e)
		if text != "steer" || !first {
			t.Fatal(first)
		}
		_, _, again, e := c.Reserve(ctx, key, cmd)
		must(t, e)
		if again {
			t.Fatal("duplicate")
		}
		must(t, c.Resolve(ctx, key, cmd, rec, result))
	}
	_, e = c.Submit(ctx, key, input("three"))
	must(t, e)
	must(t, c.Finish(ctx, a, "deferred", ""))
	other := Key{key.App, key.User, "idle"}
	_, e = c.Submit(ctx, other, input("four"))
	must(t, e)
	ready, e := c.Ready(ctx)
	must(t, e)
	if len(ready) != 1 || ready[0] != other {
		t.Fatal(ready)
	}
	_, e = c.DB.Exec(`UPDATE tuka_run_sessions SET eligible=0`)
	must(t, e)
	ready, e = c.Ready(ctx)
	must(t, e)
	if len(ready) != 2 || ready[0] != other {
		t.Fatal(ready)
	}
}
func TestSessionRunStaleWriterAndLimit(t *testing.T) {
	ctx := t.Context()
	c := openController(t, filepath.Join(t.TempDir(), "wal"))
	tx, e := c.DB.Begin()
	must(t, e)
	wait, cancel := context.WithTimeout(ctx, time.Millisecond*10)
	defer cancel()
	_, e = c.Submit(wait, key, input("busy"))
	if !errors.Is(e, context.DeadlineExceeded) {
		t.Fatal(e)
	}
	must(t, tx.Rollback())
	in := input("large")
	in.MediaBytes = 1<<30 + 1
	if _, e = c.Submit(ctx, key, in); e != Conflict("queue_full") {
		t.Fatal(e)
	}
	c.Frozen.Store(true)
	if _, e = c.Submit(ctx, key, input("busy")); e != Conflict("recovering") {
		t.Fatal(e)
	}
}

func TestSessionRunStateSequence(t *testing.T) {
	const seed = 27122026
	t.Logf("seed=%d", seed)
	rng := rand.New(rand.NewSource(seed))
	c := openController(t, filepath.Join(t.TempDir(), "wal"))
	ctx := t.Context()
	var a Attempt
	var revision int64
	for step := range 400 {
		s, e := c.Snapshot(ctx, key)
		must(t, e)
		if s.Revision < revision || len(s.Queue) == 0 && s.Pause != "" || (s.Active != nil) != (a.ID != "") {
			t.Fatalf("step=%d revision=%d pause=%s", step, s.Revision, s.Pause)
		}
		revision = s.Revision
		for i, item := range s.Queue {
			if i > 0 && item.Position <= s.Queue[i-1].Position || item.ID == a.Item.ID {
				t.Fatalf("step=%d position=%d", step, item.Position)
			}
		}
		in := input(strconv.Itoa(step))
		cmd := in.Command
		cmd.Revision = s.Revision
		switch rng.Intn(8) {
		case 0, 1:
			if len(s.Queue) >= 64 {
				continue
			}
			r, e := c.Submit(ctx, key, in)
			must(t, e)
			dup, e := c.Submit(ctx, key, in)
			must(t, e)
			if dup.Item != r.Item {
				t.Fatal(step)
			}
		case 2:
			next, e := c.Claim(ctx, key, "message")
			can := a.ID == "" && s.Gate == "ready" && s.Pause == "" && len(s.Queue) > 0 && s.Queue[0].State == "queued"
			if (e == nil) != can {
				t.Fatal(step, e)
			}
			if can {
				if next.Item.ID != s.Queue[0].ID {
					t.Fatal(step)
				}
				a = next
			}
		case 3:
			if a.ID == "" {
				continue
			}
			cmd.Action = "stop"
			cmd.Target = a.ID
			_, e = c.Act(ctx, key, cmd)
			must(t, e)
			if c.Start(ctx, a) != Stale {
				t.Fatal(step)
			}
			must(t, c.Finish(ctx, a, "cancelled", ""))
			a = Attempt{}
		case 4:
			cmd.Action = "pause"
			if s.Gate == "ready" && s.Pause != "" && s.Queue[0].State == "queued" {
				cmd.Action = "resume"
			}
			_, e = c.Act(ctx, key, cmd)
			must(t, e)
		case 5:
			if a.ID == "" {
				continue
			}
			must(t, c.Start(ctx, a))
			must(t, c.Finish(ctx, a, "error", "unknown"))
			a = Attempt{}
		case 6:
			if len(s.Queue) == 0 {
				continue
			}
			item := s.Queue[0]
			cmd.Action = "remove"
			if item.State == "needs_review" {
				cmd.Action = "resolve_review"
			}
			cmd.Item = item.ID
			cmd.Version = item.Version
			_, e = c.Act(ctx, key, cmd)
			must(t, e)
		case 7:
			must(t, c.Recover(ctx))
			if a.ID != "" && c.Finish(ctx, a, "completed", "") != Stale {
				t.Fatal(step)
			}
			a = Attempt{}
		}
	}
}
