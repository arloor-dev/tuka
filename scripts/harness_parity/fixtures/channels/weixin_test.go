package weixin

import (
	"path/filepath"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/channeltest"
	"github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessionrun"
	"github.com/arloor/tuka/daemon/internal/weixinstate"
)

func TestHarnessWeixinTurn(t *testing.T) {
	ctx := t.Context()
	sv, err := runtime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "test.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer sv.Close()
	c := sessionrun.New(sv.DB(), sv.ReadDB(), "boot")
	srv, sent, mu := startFakeILinkServer(t)
	acct := weixinstate.Account{OwnerUserID: "local", ILinkUserID: "wx", AccountID: "bot", BaseURL: srv.URL, CDNBaseURL: srv.URL, BotToken: "fixture"}
	if err = sv.WeixinState.SaveAccount(ctx, acct); err != nil {
		t.Fatal(err)
	}
	answer := strings.Repeat("a", maxChunkRunes) + "B"
	turn := channeltest.New(t, sv.Sessions, "weixin-input", answer)
	p, err := New(Config{SessionRuns: c, AppName: "tuka", Sessions: sv.Sessions, State: sv.WeixinState, DefaultModel: "deepseek", Runtimes: map[string]ModelRuntime{"deepseek": {Runner: turn.Runner}}, WorkspaceDir: t.TempDir()})
	if err != nil {
		t.Fatal(err)
	}
	msg := &WeixinMessage{MessageID: "channel-msg", FromUserID: "wx", ContextToken: "reply-token", MessageType: MessageTypeUser, ItemList: []MessageItem{{Type: MessageItemTypeText, TextItem: &TextItem{Text: "weixin-input"}}}}
	for range 2 {
		if !p.handleInboundMessage(ctx, acct, msg, "first-batch", "0") {
			t.Fatal("input rejected")
		}
	}
	keys, err := c.Ready(ctx)
	if err != nil || len(keys) != 1 {
		t.Fatal("wrong ready set", err)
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
	var delivered int
	err = sv.DB().QueryRow("SELECT count(*) FROM tuka_run_deliveries WHERE run=? AND state='sent'", a.ID).Scan(&delivered)
	if err != nil || delivered != 2 {
		t.Fatal("chunk receipts", delivered, err)
	}
	p.cfg.SessionRuns = sessionrun.New(sv.DB(), sv.ReadDB(), "reopened")
	if !p.handleInboundMessage(ctx, acct, msg, "later-batch", "1") {
		t.Fatal("retransmit rejected")
	}
	if keys, err = p.cfg.SessionRuns.Ready(ctx); err != nil || len(keys) != 0 {
		t.Fatal("retransmit was queued again", err)
	}
	mu.Lock()
	out := append([]recordedSentMsg(nil), (*sent)...)
	mu.Unlock()
	if len(out) != 2 || out[0].Text+out[1].Text != answer {
		t.Fatal("wrong outgoing chunks", len(out))
	}
	for _, chunk := range out {
		if chunk.ToUserID != "wx" || chunk.ContextToken != "reply-token" {
			t.Fatal("wrong delivery target")
		}
	}
	turn.Check(t, k.User, k.Session, delivered)
}
