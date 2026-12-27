package feishu

import (
	"context"
	"github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessionrun"
	channeltypes "github.com/larksuite/oapi-sdk-go/v3/channel/types"
	"path/filepath"
	"testing"
)

func TestSessionRunFeishuQueue(t *testing.T) {
	ctx := t.Context()
	sv, e := runtime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "test.db"))
	if e != nil {
		t.Fatal(e)
	}
	defer sv.Close()
	c := sessionrun.New(sv.DB(), sv.ReadDB(), "boot")
	p, _ := newBoundTestPlugin(t, &fakeBinder{userID: "owner"})
	p.cfg.Sessions, p.cfg.SessionSelections = sv.Sessions, sv.FeishuSelections
	p.cfg.SessionRuns = c
	p.cfg.AppID = "fixture"
	p.cfg.DefaultModel = "deepseek"
	p.outboundChannel = &recordingOutbound{}
	calls := 0
	p.cfg.Runtimes = map[string]ModelRuntime{"deepseek": {Runner: newAnswerRunner(t, sv.Sessions, "deepseek", "done", &calls)}}
	var targets []string
	p.startCard = func(_ context.Context, target cardMessageTarget) (responseStream, error) {
		targets = append(targets, target.replyMessageID)
		return &recordingStream{}, nil
	}
	msg := &channeltypes.NormalizedMessage{ChatID: "oc_private", ChatType: "p2p", MessageID: "om_first", UserID: "ou_bound"}
	for _, id := range []string{"one", "one", "two"} {
		msg.MessageID = id
		if e = p.startAgentRun(ctx, msg, "hello", nil); e != nil {
			t.Fatal(e)
		}
	}
	keys, e := c.Ready(ctx)
	if e != nil || len(keys) != 1 || len(targets) != 0 {
		t.Fatal(keys, e)
	}
	k := keys[0]
	snap, e := c.Snapshot(ctx, k)
	if e != nil || len(snap.Queue) != 2 {
		t.Fatal(len(snap.Queue), e)
	}
	a, e := c.Claim(ctx, k, "message")
	if e != nil {
		t.Fatal(e)
	}
	if e = c.Start(ctx, a); e != nil {
		t.Fatal(e)
	}
	if ok, e := c.StopChannel(ctx, k, "feishu", sessionrun.ChannelInput{Peer: msg.UserID, Chat: msg.ChatID, Thread: "other", Account: "fixture"}); ok || e != nil {
		t.Fatal("cross-thread stop", e)
	}
	if e = p.ExecuteQueued(sessionrun.WithInput(ctx, a), a); e != nil {
		t.Fatal(e)
	}
	if e = c.Finish(ctx, a, "completed", ""); e != nil {
		t.Fatal(e)
	}
	var n int
	if e = sv.DB().QueryRow(`SELECT count(*) FROM tuka_run_deliveries WHERE state='sent'`).Scan(&n); e != nil || n != 1 || calls != 1 || len(targets) != 1 || targets[0] != "one" {
		t.Fatal(e, n, calls, targets)
	}
	b, e := c.Claim(ctx, k, "message")
	if e != nil {
		t.Fatal(e)
	}
	if e = p.stopCurrentRun(ctx, msg); e != nil {
		t.Fatal(e)
	}
	if c.Start(ctx, b) != sessionrun.Stale {
		t.Fatal("stop missed")
	}
}
