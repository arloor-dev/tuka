package feishu

import (
	"context"
	"path/filepath"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/channeltest"
	"github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessionrun"
	channeltypes "github.com/larksuite/oapi-sdk-go/v3/channel/types"
)

func TestHarnessFeishuTurn(t *testing.T) {
	ctx := t.Context()
	sv, err := runtime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "test.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer sv.Close()
	c := sessionrun.New(sv.DB(), sv.ReadDB(), "boot")
	p, _ := newBoundTestPlugin(t, &fakeBinder{userID: "owner"})
	p.cfg.Sessions, p.cfg.SessionSelections, p.cfg.SessionRuns = sv.Sessions, sv.FeishuSelections, c
	p.cfg.AppID, p.cfg.DefaultModel = "fixture", "deepseek"
	p.outboundChannel = &recordingOutbound{}
	turn := channeltest.New(t, sv.Sessions, "feishu-input", "feishu-answer")
	p.cfg.Runtimes = map[string]ModelRuntime{"deepseek": {Runner: turn.Runner}}
	var targets []string
	stream := &recordingStream{}
	p.startCard = func(_ context.Context, target cardMessageTarget) (responseStream, error) {
		targets = append(targets, target.replyMessageID)
		return stream, nil
	}
	msg := &channeltypes.NormalizedMessage{ChatID: "oc_private", ChatType: "p2p", MessageID: "om_first", UserID: "ou_bound"}
	for range 2 {
		if err = p.startAgentRun(ctx, msg, "feishu-input", nil); err != nil {
			t.Fatal(err)
		}
	}
	keys, err := c.Ready(ctx)
	if err != nil || len(keys) != 1 || len(targets) != 0 {
		t.Fatal("expected one queued channel", err)
	}
	k := keys[0]
	a, err := c.Claim(ctx, k, "message")
	if err != nil {
		t.Fatal(err)
	}
	if err = c.Start(ctx, a); err != nil {
		t.Fatal(err)
	}
	if err = p.ExecuteQueued(sessionrun.WithInput(ctx, a), a); err != nil {
		t.Fatal(err)
	}
	if err = c.Finish(ctx, a, "completed", ""); err != nil {
		t.Fatal(err)
	}
	var sent int
	err = sv.DB().QueryRow("SELECT count(*) FROM tuka_run_deliveries WHERE run=? AND state='sent'", a.ID).Scan(&sent)
	if err != nil || sent != 1 || len(targets) != 1 || targets[0] != msg.MessageID || !stream.closed || strings.Count(strings.Join(stream.appended, ""), "feishu-answer") != 1 {
		t.Fatal("wrong card, body or receipt", err)
	}
	p.cfg.SessionRuns = sessionrun.New(sv.DB(), sv.ReadDB(), "reopened")
	if err = p.startAgentRun(ctx, msg, "feishu-input", nil); err != nil {
		t.Fatal(err)
	}
	if keys, err = p.cfg.SessionRuns.Ready(ctx); err != nil || len(keys) != 0 {
		t.Fatal("duplicate delivery after reopen", err)
	}
	turn.Check(t, k.User, k.Session, sent)
}

func TestHarnessFeishuSchedule(t *testing.T) {
	sv, err := runtime.NewPersistentServices(t.Context(), filepath.Join(t.TempDir(), "test.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer sv.Close()
	p, _ := newBoundTestPlugin(t, &fakeBinder{userID: "owner"})
	p.cfg.Sessions, p.cfg.DefaultModel = sv.Sessions, "deepseek"
	turn := channeltest.New(t, sv.Sessions, "scheduled-input", "scheduled-answer")
	p.cfg.Runtimes = map[string]ModelRuntime{"deepseek": {Runner: turn.Runner, ModelSystem: "deepseek"}}
	stream := &recordingStream{}
	var destinations []string
	p.startCard = func(_ context.Context, target cardMessageTarget) (responseStream, error) {
		destinations = append(destinations, target.openID)
		return stream, nil
	}
	id, err := p.RunScheduled(t.Context(), "owner", "ou_receiver", "scheduled", "scheduled", "scheduled-input")
	if err != nil {
		t.Fatal(err)
	}
	body := strings.Join(stream.appended, "")
	if len(destinations) != 1 || destinations[0] != "ou_receiver" || !stream.closed || strings.Count(body, "scheduled-answer") != 1 || strings.Count(body, "/sessions") != 1 {
		t.Fatal("wrong scheduled card or footer")
	}
	turn.Check(t, "owner", id, len(destinations))
}
