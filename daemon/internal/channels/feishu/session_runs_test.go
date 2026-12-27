package feishu

import (
	"context"
	"path/filepath"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessionrun"
	channeltypes "github.com/larksuite/oapi-sdk-go/v3/channel/types"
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
	if ok, e := c.StopChannel(ctx, k, "feishu", sessionrun.ChannelInput{Peer: msg.UserID, Chat: msg.ChatID, Thread: "other", Account: "fixture"}); ok != sessionrun.StopResultOtherOrigin || e != nil {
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

func TestSessionRunFeishuControlsAndCards(t *testing.T) {
	ctx := t.Context()
	db, e := runtime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "channel.db"))
	if e != nil {
		t.Fatal(e)
	}
	defer db.Close()
	c := sessionrun.New(db.DB(), db.ReadDB(), "boot")
	p, _ := newBoundTestPlugin(t, &fakeBinder{userID: "owner"})
	p.cfg.Sessions, p.cfg.SessionSelections, p.cfg.SessionRuns = db.Sessions, db.FeishuSelections, c
	p.cfg.AppID = "fixture"
	out := &recordingOutbound{}
	p.outboundChannel = out
	p.patchCard = func(context.Context, string, string) error { return nil }
	calls := 0
	p.cfg.Runtimes["deepseek"] = ModelRuntime{Runner: newAnswerRunner(t, db.Sessions, "deepseek", "done", &calls)}
	msg := &channeltypes.NormalizedMessage{ChatID: "oc_private", ChatType: "p2p", UserID: "ou_bound"}
	send := func(id, text, want string) {
		t.Helper()
		msg.MessageID, msg.Content = id, text
		n := len(out.sent)
		if err := p.handleMessage(ctx, msg); err != nil {
			t.Fatal(err)
		}
		if want != "" && (len(out.sent) != n+1 || !strings.Contains(out.sent[n].Text, want)) {
			t.Fatalf("%s: expected %q in %+v", text, want, out.sent)
		}
	}
	send("one", "hello", "")
	scope := p.resolveScope(ctx, msg)
	cur, e := p.currentSession(ctx, scope)
	if e != nil || cur == nil {
		t.Fatal(e)
	}
	k := sessionrun.Key{App: "tuka", User: "owner", Session: cur.ID()}
	// Simulate a different session running while cards change the selection.
	busy := &activeRun{sessionID: "owner", owner: k.User}
	if !p.tryStartRun(busy.sessionID, busy) {
		t.Fatal("busy")
	}
	defer p.finishRun(busy.sessionID, busy)
	event := &channeltypes.CardActionEvent{MessageID: "card", ChatID: msg.ChatID, Operator: channeltypes.CardActionOperator{OpenID: msg.UserID}, Action: channeltypes.CardActionPayload{Value: map[string]any{"action": modelActionUse, "scope_kind": string(conversationPrivate), "provider": "deepseek"}}}
	if e = p.handleCardAction(ctx, event); e != nil {
		t.Fatal(e)
	}
	changed, e := p.currentSession(ctx, scope)
	if e != nil || changed == nil || changed.ID() == k.Session || sessionModel(changed) != "deepseek" {
		t.Fatal("queued placeholder reused", e)
	}
	event.Action.Value["action"] = sessionActionUse
	event.Action.Value["session_id"] = k.Session
	if e = p.handleCardAction(ctx, event); e != nil {
		t.Fatal(e)
	}
	cur, e = p.currentSession(ctx, scope)
	if e != nil || cur == nil || cur.ID() != k.Session || sessionModel(cur) != "grok" {
		t.Fatal("switch back", e)
	}
	a, e := c.Claim(ctx, k, "message")
	if e != nil {
		t.Fatal(e)
	}
	send("two", "later", "第 1 位")
	send("stop", "/stop", "已停止")
	if e = c.Finish(ctx, a, "cancelled", ""); e != nil {
		t.Fatal(e)
	}
	send("three", "and more", "/resume")
	send("list", "/queue", "later")
	send("resume", "/resume", "已恢复")
	send("clear", "/queue clear", "2 条")
	a, e = c.Claim(ctx, k, "legacy")
	if e != nil {
		t.Fatal(e)
	}
	send("cross", "/stop", "其他客户端")
	if e = c.Start(ctx, a); e != nil {
		t.Fatal("foreign run cancelled", e)
	}
	if e = c.Finish(ctx, a, "completed", ""); e != nil {
		t.Fatal(e)
	}
	send("help", "/help", "/queue clear")
}
