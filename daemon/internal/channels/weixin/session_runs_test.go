package weixin

import (
	"path/filepath"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessionrun"
	"github.com/arloor/tuka/daemon/internal/weixinstate"
	"google.golang.org/adk/v2/agent"
)

func TestSessionRunWeixinBatch(t *testing.T) {
	ctx := t.Context()
	sv, e := runtime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "test.db"))
	if e != nil {
		t.Fatal(e)
	}
	defer sv.Close()
	c := sessionrun.New(sv.DB(), sv.ReadDB(), "boot")
	srv, sent, mu := startFakeILinkServer(t)
	acct := weixinstate.Account{OwnerUserID: "local", ILinkUserID: "wx", AccountID: "bot", BaseURL: srv.URL, CDNBaseURL: srv.URL, BotToken: "fixture"}
	if e = sv.WeixinState.SaveAccount(ctx, acct); e != nil {
		t.Fatal(e)
	}
	calls := 0
	r := newFakeRunner(t, sv.Sessions, "deepseek", func(agent.InvocationContext) string { calls++; return strings.Repeat("a", maxChunkRunes+1) })
	p, e := New(Config{SessionRuns: c, AppName: "tuka", Sessions: sv.Sessions, State: sv.WeixinState, DefaultModel: "deepseek", Runtimes: map[string]ModelRuntime{"deepseek": {Runner: r}}, WorkspaceDir: t.TempDir()})
	if e != nil {
		t.Fatal(e)
	}
	send := func(id, text, position string) {
		t.Helper()
		m := &WeixinMessage{MessageID: id, FromUserID: "wx", ContextToken: "temporary-reply", ItemList: []MessageItem{{Type: MessageItemTypeText, TextItem: &TextItem{Text: text}}}}
		if !p.handleInboundMessage(ctx, acct, m, "batch1", position) {
			t.Fatal("not accepted")
		}
	}
	for range 2 {
		send("", "/unknown", "0")
		send("", "/unknown", "1")
		send("cmd", "/help", "2")
	}
	keys, e := c.Ready(ctx)
	if e != nil || len(keys) != 1 {
		t.Fatal(e, keys)
	}
	k := keys[0]
	snap, e := c.Snapshot(ctx, k)
	if e != nil || len(snap.Queue) != 2 || strings.Contains(string(snap.Queue[0].Payload), "temporary-reply") {
		t.Fatal(e, len(snap.Queue))
	}
	a, e := c.Claim(ctx, k, "message")
	if e != nil {
		t.Fatal(e)
	}
	if e = c.Start(ctx, a); e != nil {
		t.Fatal(e)
	}
	if ok, e := c.StopChannel(ctx, k, "weixin", sessionrun.ChannelInput{Peer: "other", Account: "bot"}); ok || e != nil {
		t.Fatal("cross-peer stop", e)
	}
	if e = p.ExecuteQueued(sessionrun.WithInput(ctx, a), a); e != nil {
		t.Fatal(e)
	}
	if e = c.Finish(ctx, a, "completed", ""); e != nil {
		t.Fatal(e)
	}
	var count int
	if e = sv.DB().QueryRow(`SELECT count(*) FROM tuka_run_deliveries WHERE run=? AND state='sent'`, a.ID).Scan(&count); e != nil || count != 2 || calls != 1 {
		t.Fatal(count, calls, e)
	}
	b, e := c.Claim(ctx, k, "message")
	if e != nil {
		t.Fatal(e)
	}
	send("stop", "/stop", "3")
	send("stop", "/stop", "3")
	if c.Start(ctx, b) != sessionrun.Stale {
		t.Fatal("stop missed")
	}
	mu.Lock()
	defer mu.Unlock()
	if len(*sent) != 4 {
		t.Fatalf("got %d outbound parts", len(*sent))
	}
}
