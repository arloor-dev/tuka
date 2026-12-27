package weixin

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"
	"time"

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
	if ok, e := c.StopChannel(ctx, k, "weixin", sessionrun.ChannelInput{Peer: "other", Account: "bot"}); ok != sessionrun.StopResultOtherOrigin || e != nil {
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

func TestSessionRunWeixinCommandsAndRefusals(t *testing.T) {
	ctx := t.Context()
	db, e := runtime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "channel.db"))
	if e != nil {
		t.Fatal(e)
	}
	defer db.Close()
	c := sessionrun.New(db.DB(), db.ReadDB(), "boot")
	srv, sent, mu := startFakeILinkServer(t)
	acct := weixinstate.Account{OwnerUserID: "local", ILinkUserID: "wx", AccountID: "bot", BaseURL: srv.URL, BotToken: "fixture"}
	if e = db.WeixinState.SaveAccount(ctx, acct); e != nil {
		t.Fatal(e)
	}
	p, e := New(Config{SessionRuns: c, AppName: "tuka", Sessions: db.Sessions, State: db.WeixinState, WorkspaceDir: t.TempDir()})
	if e != nil {
		t.Fatal(e)
	}
	send := func(id, text, want string) {
		t.Helper()
		m := &WeixinMessage{MessageID: id, FromUserID: "wx", ContextToken: "token", ItemList: []MessageItem{{Type: MessageItemTypeText, TextItem: &TextItem{Text: text}}}}
		for range 2 {
			if !p.handleInboundMessage(ctx, acct, m) {
				t.Fatal("not consumed", id)
			}
		}
		mu.Lock()
		defer mu.Unlock()
		if want != "" && (len(*sent) != 1 || !strings.Contains((*sent)[0].Text, want)) {
			t.Fatalf("%s: expected %q, got %v", text, want, *sent)
		}
		*sent = nil
	}
	send("bad", strings.Repeat("\x01", 24000), "消息格式")
	send("first", "hello", "")
	cur, e := p.currentSession(ctx, acct)
	if e != nil || cur == nil {
		t.Fatal(e)
	}
	k := sessionrun.Key{App: "tuka", User: "local", Session: cur.ID()}
	a, e := c.Claim(ctx, k, "message")
	if e != nil {
		t.Fatal(e)
	}
	if e = c.Start(ctx, a); e != nil {
		t.Fatal(e)
	}
	send("later", "second", "第 1 位")
	busy := &activeRun{account: acct, sessionID: "local"}
	if ok, _ := p.tryStartRun(busy.sessionID, acct.AccountID, busy); !ok {
		t.Fatal("cannot reserve second session")
	}
	defer p.finishRun(busy.sessionID, busy)
	e = p.ExecuteQueued(sessionrun.WithInput(ctx, a), a)
	if e != sessionrun.Conflict("invalid_argument") {
		t.Fatalf("unclassified preflight: %v", e)
	}
	if e = c.Finish(ctx, a, "error", e.Error()); e != nil {
		t.Fatal(e)
	}
	mu.Lock()
	*sent = nil
	mu.Unlock()
	send("more", "third", "队列已暂停")
	send("show", "/queue", "second")
	send("resume", "/resume", "拒绝")
	send("clear", "/queue clear", "3 条")
	a, e = c.Claim(ctx, k, "legacy")
	if e != nil {
		t.Fatal(e)
	}
	send("stop", "/stop", "其他客户端")
	if e = c.Finish(ctx, a, "completed", ""); e != nil {
		t.Fatal(e)
	}
	for i := range 64 {
		_, e = c.EnqueueChannel(ctx, k, "weixin", sessionrun.ChannelInput{Account: "bot", Peer: "wx", SourceID: fmt.Sprint(i), Message: "pending"})
		if e != nil {
			t.Fatal(e)
		}
	}
	send("overflow", "one too many", "队列已满")
	send("help", "/help", "/queue clear")
	r := newFakeRunner(t, db.Sessions, "grok", func(agent.InvocationContext) string { return "ok" })
	p.cfg.Runtimes = map[string]ModelRuntime{"grok": {Runner: r}}
	send("switch", "/model grok", "新会话")
	next, e := p.currentSession(ctx, acct)
	if e != nil || next == nil || next.ID() == k.Session {
		t.Fatal("model altered queued session", e)
	}
	if _, e = c.DB.Exec("UPDATE tuka_run_sessions SET gate='mutating' WHERE sid=?", k.Session); e != nil {
		t.Fatal(e)
	}
	if e = p.selectSession(ctx, acct, k.Session); e != nil {
		t.Fatal(e)
	}
	send("unavailable", "cannot enqueue", "会话已变更")
	if _, e = p.enqueue(ctx, acct, "wx", "img", "", []inboundImage{{}}, sessionrun.ChannelInput{}); e != errImageNotPersisted {
		t.Fatal(e)
	}
}

func TestWeixinMonitorBacksOffAndKeepsCursor(t *testing.T) {
	ctx, cancel := context.WithTimeout(t.Context(), 9*time.Second)
	defer cancel()
	db, e := runtime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "channel.db"))
	if e != nil {
		t.Fatal(e)
	}
	defer db.Close()
	c := sessionrun.New(db.DB(), db.ReadDB(), "boot")
	c.Frozen.Store(true)
	polls := make(chan time.Time, 4)
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/ilink/bot/getupdates" {
			_, _ = w.Write([]byte(`{"ret":0}`))
			return
		}
		var req GetUpdatesReq
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
			t.Error(err)
			return
		}
		polls <- time.Now()
		if len(polls) == 4 {
			if req.GetUpdatesBuf != "next" {
				t.Errorf("cursor not advanced: %q", req.GetUpdatesBuf)
			}
			cancel()
			return
		}
		if req.GetUpdatesBuf != "previous" {
			t.Errorf("cursor advanced on failure: %q", req.GetUpdatesBuf)
		}
		if len(polls) == 3 {
			c.Frozen.Store(false)
		}
		_ = json.NewEncoder(w).Encode(GetUpdatesResp{GetUpdatesBuf: "next", Msgs: []WeixinMessage{{MessageID: "msg", FromUserID: "wx", ContextToken: "token", ItemList: []MessageItem{{Type: MessageItemTypeText, TextItem: &TextItem{Text: "hello"}}}}}})
	}))
	defer srv.Close()
	acct := weixinstate.Account{OwnerUserID: "local", ILinkUserID: "wx", AccountID: "bot", BaseURL: srv.URL, BotToken: "fixture", SyncBuf: "previous"}
	if e = db.WeixinState.SaveAccount(ctx, acct); e != nil {
		t.Fatal(e)
	}
	p, e := New(Config{SessionRuns: c, AppName: "tuka", Sessions: db.Sessions, State: db.WeixinState, WorkspaceDir: t.TempDir()})
	if e != nil {
		t.Fatal(e)
	}
	p.monitorAccount(ctx, acct)
	if len(polls) != 4 {
		t.Fatalf("polls=%d", len(polls))
	}
	first, second, third := <-polls, <-polls, <-polls
	if second.Sub(first) < time.Second || third.Sub(second) < 2*time.Second {
		t.Fatal("no exponential backoff", second.Sub(first), third.Sub(second))
	}
}
