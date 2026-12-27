package subagentrun

import (
	"context"
	"path/filepath"
	"slices"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/asynctask"

	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/session"
)

type parentContext struct{ agent.Context }

func (parentContext) Deadline() (time.Time, bool) { return time.Time{}, false }
func (parentContext) Value(any) any               { return nil }
func (parentContext) Done() <-chan struct{}       { return nil }
func (parentContext) Err() error                  { return nil }
func (parentContext) AppName() string             { return "app" }
func (parentContext) AgentName() string           { return "main" }
func (parentContext) UserID() string              { return "owner" }
func (parentContext) SessionID() string           { return "parent" }
func (parentContext) InvocationID() string        { return "turn" }
func (parentContext) FunctionCallID() string      { return "call" }

type journalReads struct {
	session.Service
	limits   []int
	excluded []bool
}

func (s *journalReads) Get(ctx context.Context, req *session.GetRequest) (*session.GetResponse, error) {
	s.limits = append(s.limits, req.NumRecentEvents)
	s.excluded = append(s.excluded, req.ExcludeEvents)
	return s.Service.Get(ctx, req)
}

func TestJournalUsesTailForBookkeeping(t *testing.T) {
	ctx := t.Context()
	svc, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "journal.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer svc.Close()
	parent, err := svc.Sessions.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "owner", SessionID: "parent"})
	if err != nil {
		t.Fatal(err)
	}
	run, err := New(t.TempDir(), "owner", "parent")
	if err != nil {
		t.Fatal(err)
	}
	defer run.Close()
	reads := &journalReads{Service: svc.Sessions}
	if err := run.Bind(parentContext{}, reads, "child", nil); err != nil {
		t.Fatal(err)
	}
	links, err := svc.Catalog.SubagentSessions(ctx, "app", "owner", "parent")
	if err != nil || len(links) != 1 || links[0].SessionID != run.ID || links[0].AppName != "child" ||
		links[0].ParentInvocationID != "turn" || links[0].ParentCallID != "call" {
		t.Fatalf("missing link before first action: %+v, %v", links, err)
	}
	for _, key := range [][3]string{{"other", "owner", "parent"}, {"app", "other", "parent"}, {"app", "owner", "other"}} {
		if found, err := svc.Catalog.SubagentSessions(ctx, key[0], key[1], key[2]); err != nil || len(found) != 0 {
			t.Fatalf("unexpected links for %v: %+v, %v", key, found, err)
		}
	}
	if err := run.Input(ctx, "images", []string{"ref"}); err != nil {
		t.Fatal(err)
	}
	if err := run.Finish(ctx, map[string]any{"status": "done"}); err != nil {
		t.Fatal(err)
	}
	if !slices.Equal(reads.limits, []int{0, 0, 64, 0}) || !slices.Equal(reads.excluded, []bool{true, true, false, true}) {
		t.Fatalf("unexpected reads %v", reads.limits)
	}
	got, err := svc.Sessions.Get(ctx, &session.GetRequest{AppName: "app", UserID: "owner", SessionID: "parent"})
	if err != nil {
		t.Fatal(err)
	}
	if got.Session.Events().Len() != 0 || got.Session.LastUpdateTime().UnixMicro() != parent.Session.LastUpdateTime().UnixMicro() {
		t.Fatal("parent history anchor changed")
	}
	child, err := svc.Sessions.Get(ctx, &session.GetRequest{AppName: "child", UserID: "owner", SessionID: run.ID})
	if err != nil {
		t.Fatal(err)
	}
	state, err := child.Session.State().Get("subagent_run")
	if err != nil || state.(map[string]any)["status"] != "done" || child.Session.Events().Len() != 2 {
		t.Fatalf("child history: %v", err)
	}
}

func TestAsyncDetachedDelegation(t *testing.T) {
	d := Freeze(parentContext{}, nil)
	called := false
	_, err := d.Run(t.Context(), func(c agent.Context) (asynctask.Result, error) {
		if _, ok := c.Deadline(); ok {
			t.Error("delegation imposed a deadline")
		}
		called = true
		lease, stop := context.WithCancel(c)
		defer stop()
		c = c.WithDelta(&agent.CommonContextDelta{InvocationContextDelta: &agent.InvocationContextDelta{Context: &lease}})
		if c.SessionID() != "parent" || c.FunctionCallID() != "call" || c.InvocationID() != "turn" || c.AppName() != "app" || asynctask.Current(c) != nil {
			t.Error("invalid delegation binding")
		}
		if err := c.State().Set("child", true); err != nil {
			t.Error(err)
		}
		stop()
		if c.Err() == nil {
			t.Error("lease ignored")
		}
		return asynctask.Result{}, nil
	})
	if err != nil || !called {
		t.Fatal(err)
	}
}
