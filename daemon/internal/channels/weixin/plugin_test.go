package weixin

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"iter"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"
	"unicode/utf8"

	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/localsettings"
	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"github.com/arloor/tuka/daemon/internal/weixinstate"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

func newFakeRunner(t *testing.T, svc session.Service, provider string, fn func(agent.InvocationContext) string) *runner.Runner {
	t.Helper()
	ag, err := agent.New(agent.Config{
		Name: provider + "_agent",
		Run: func(ctx agent.InvocationContext) iter.Seq2[*session.Event, error] {
			return func(yield func(*session.Event, error) bool) {
				answer := fn(ctx)
				ev := session.NewEvent(ctx, ctx.InvocationID())
				ev.Author = provider + "_agent"
				ev.LLMResponse = model.LLMResponse{
					Content:      genai.NewContentFromText(answer, genai.RoleModel),
					TurnComplete: true,
				}
				yield(ev, nil)
			}
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	r, err := runner.New(runner.Config{
		AppName:           "tuka",
		Agent:             ag,
		SessionService:    svc,
		AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	return r
}

type fakeImageFetcher struct {
	data []byte
	mime string
}

func (f fakeImageFetcher) FetchImage(_ context.Context, _ string) ([]byte, string, error) {
	return f.data, f.mime, nil
}

type recordedSentMsg struct {
	ToUserID     string
	ContextToken string
	Text         string
	HasImage     bool
}

func startFakeILinkServer(t *testing.T) (*httptest.Server, *[]recordedSentMsg, *sync.Mutex) {
	t.Helper()
	var mu sync.Mutex
	var sent []recordedSentMsg
	var srv *httptest.Server
	srv = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/ilink/bot/getconfig":
			_ = json.NewEncoder(w).Encode(GetConfigResp{TypingTicket: "tick-1"})
		case "/ilink/bot/sendtyping":
			_, _ = w.Write([]byte(`{"ret":0}`))
		case "/ilink/bot/msg/notifystart", "/ilink/bot/msg/notifystop":
			_, _ = w.Write([]byte(`{"ret":0}`))
		case "/ilink/bot/getuploadurl":
			_ = json.NewEncoder(w).Encode(GetUploadUrlResp{UploadFullURL: srv.URL + "/cdn-upload"})
		case "/cdn-upload":
			w.Header().Set("x-encrypted-param", "enc-img-param")
			w.WriteHeader(http.StatusOK)
		case "/ilink/bot/sendmessage":
			var req SendMessageReq
			if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
				http.Error(w, err.Error(), http.StatusBadRequest)
				return
			}
			var rec recordedSentMsg
			if req.Msg != nil {
				rec.ToUserID = req.Msg.ToUserID
				rec.ContextToken = req.Msg.ContextToken
				for _, it := range req.Msg.ItemList {
					if it.Type == MessageItemTypeText && it.TextItem != nil {
						rec.Text = it.TextItem.Text
					}
					if it.Type == MessageItemTypeImage && it.ImageItem != nil {
						rec.HasImage = true
					}
				}
			}
			mu.Lock()
			sent = append(sent, rec)
			mu.Unlock()
			_ = json.NewEncoder(w).Encode(SendMessageResp{MessageID: "srv-msg-1"})
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(srv.Close)
	return srv, &sent, &mu
}

func TestModelCommandPersistsDefaultForNewAndReusedSessions(t *testing.T) {
	ctx, dir := t.Context(), t.TempDir()
	services, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(dir, "sessions.db"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = services.Close() })
	store, err := localsettings.New(ctx, dir, "", services.DB())
	if err != nil {
		t.Fatal(err)
	}
	srv, sent, mu := startFakeILinkServer(t)
	acct := weixinstate.Account{OwnerUserID: "local", ILinkUserID: "wx", AccountID: "bot", BaseURL: srv.URL, BotToken: "fake"}
	p, err := New(Config{
		AppName: "tuka", Sessions: services.Sessions, State: services.WeixinState,
		DefaultModel: "deepseek", ModelResolver: store, SetDefaultModel: store.SetDefaultModel,
		Runtimes: map[string]ModelRuntime{
			"deepseek": {Runner: &runner.Runner{}}, "grok": {Runner: &runner.Runner{}},
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	var sessionID string
	for _, step := range []struct{ cmd, want string }{
		{"/model Grok", "grok"}, {"/new", "grok"}, {"/model deepseek", "deepseek"},
		{"/model", "deepseek"}, {"/model missing", "deepseek"}, {"/new", "deepseek"},
	} {
		if ok, err := p.handleSlashCommand(ctx, acct, "wx", "ctx", step.cmd); err != nil || !ok {
			t.Fatalf("%s: handled=%v err=%v", step.cmd, ok, err)
		}
		current, err := p.currentSession(ctx, acct)
		if err != nil || sessionModel(current) != step.want || (sessionID != "" && current.ID() != sessionID) {
			t.Fatalf("%s: unexpected session model=%q err=%v", step.cmd, sessionModel(current), err)
		}
		sessionID = current.ID()
		cfg, err := localsettings.LoadFile(store.ConfigPath())
		if err != nil || cfg.DefaultModel != step.want {
			t.Fatalf("%s: config default=%q err=%v", step.cmd, cfg.DefaultModel, err)
		}
	}
	p.cfg.SetDefaultModel = func(context.Context, string) error { return io.ErrClosedPipe }
	if err := p.modelCommand(ctx, acct, "wx", "ctx", []string{"grok"}); err != nil {
		t.Fatal(err)
	}
	mu.Lock()
	defer mu.Unlock()
	if !strings.Contains((*sent)[len(*sent)-1].Text, "保存实例默认模型失败") {
		t.Fatalf("expected partial failure notice, got %q", (*sent)[len(*sent)-1].Text)
	}
}

func TestChannelSelectionAndFeishuPlaceholder(t *testing.T) {
	ctx := t.Context()
	services, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "switch.db"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = services.Close() })
	srv, sent, mu := startFakeILinkServer(t)
	acct := weixinstate.Account{OwnerUserID: "local", ILinkUserID: "wx", AccountID: "bot", BaseURL: srv.URL, BotToken: "fake"}
	r := newFakeRunner(t, services.Sessions, "deepseek", func(agent.InvocationContext) string { return "ok" })
	p, err := New(Config{AppName: "tuka", Sessions: services.Sessions, SessionCatalog: services.Catalog,
		State: services.WeixinState, DefaultModel: "deepseek", Runtimes: map[string]ModelRuntime{"deepseek": {Runner: r}}})
	if err != nil {
		t.Fatal(err)
	}
	for _, row := range []struct {
		id, source string
		activity   int64
	}{
		{"normal", "", 5000}, {"task", "schedule", 4000}, {"unknown", "other", 3000}, {"fs", "feishu", 2000}, {"wx", "weixin", 1000},
	} {
		state := map[string]any{"source": row.source, "title": row.id, sessioncatalog.ActivityTimeStateKey: row.activity}
		if row.id == "fs" {
			state["feishuEmpty"], state["modelProvider"] = true, "grok"
		}
		if _, err := services.Sessions.Create(ctx, &session.CreateRequest{
			AppName: "tuka", UserID: "local", SessionID: row.id, State: state,
		}); err != nil {
			t.Fatal(err)
		}
	}
	if err := p.selectSession(ctx, acct, "normal"); err != nil {
		t.Fatal(err)
	}
	for _, step := range []struct{ cmd, want string }{
		{"/sessions", "wx"}, {"/use 1", "task"}, {"/use normal", "task"}, {"/use 2", "fs"}, {"/use task", "task"}, {"/use unknown", "task"},
		{"/use 3", "wx"}, {"/use fs", "fs"}, {"/model deepseek", "fs"}, {"/plan design", "fs"},
	} {
		if ok, err := p.handleSlashCommand(ctx, acct, "wx", "ctx", step.cmd); err != nil || !ok {
			t.Fatalf("%s: handled=%v err=%v", step.cmd, ok, err)
		}
		current, err := p.currentSession(ctx, acct)
		if err != nil || current == nil || current.ID() != step.want {
			t.Fatalf("%s: expected %s, got %v, err=%v", step.cmd, step.want, current, err)
		}
	}
	mu.Lock()
	list := (*sent)[0].Text
	last := (*sent)[len(*sent)-1].Text
	mu.Unlock()
	if !strings.Contains(last, "不支持 Plan") {
		t.Fatalf("unexpected /plan reply: %s", last)
	}
	if !strings.Contains(list, "1. 【定时任务】task") || !strings.Contains(list, "2. fs") || !strings.Contains(list, "3. wx") || strings.Contains(list, "4. ") {
		t.Fatalf("unexpected list: %s", list)
	}
	if _, err := p.runAgent(ctx, acct, "first", nil, &activeRun{}); err != nil {
		t.Fatal(err)
	}
	current, err := p.currentSession(ctx, acct)
	if err != nil || sessioncatalog.ReducedToolSource(current) != "feishu" || sessioncatalog.IsEmptyChannel(current) || sessionTitle(current) != "first" {
		t.Fatalf("first message failed to initialize original Feishu session: %v, %v", current, err)
	}
}

func TestPluginAuthCommandsAgentAndScheduledPush(t *testing.T) {
	ctx := context.Background()
	services, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "tuka.db"))
	if err != nil {
		t.Fatalf("NewPersistentServices: %v", err)
	}
	t.Cleanup(func() { _ = services.Close() })

	srv, sent, mu := startFakeILinkServer(t)
	acct := weixinstate.Account{
		AccountID:   "bot-1@im.bot",
		OwnerUserID: "local",
		ILinkUserID: "wx-owner",
		BotToken:    "tok-1",
		BaseURL:     srv.URL,
		CDNBaseURL:  srv.URL,
	}
	if err := services.WeixinState.SaveAccount(ctx, acct); err != nil {
		t.Fatalf("SaveAccount: %v", err)
	}

	var agentCalls atomic.Int32
	deepseekRunner := newFakeRunner(t, services.Sessions, "deepseek", func(inv agent.InvocationContext) string {
		agentCalls.Add(1)
		return "##### 结果\n\n你好 *世界*！\n\n![图表](https://example.com/chart.png)"
	})
	grokRunner := newFakeRunner(t, services.Sessions, "grok", func(inv agent.InvocationContext) string {
		agentCalls.Add(1)
		return "来自 Grok 的回复"
	})

	plugin, err := New(Config{
		AppName:      "tuka",
		AgentName:    "tuka_general_agent",
		DefaultModel: "deepseek",
		Runtimes: map[string]ModelRuntime{
			"deepseek": {Runner: deepseekRunner, ModelSystem: "deepseek"},
			"grok":     {Runner: grokRunner, ModelSystem: "grok"},
		},
		Sessions:       services.Sessions,
		SessionCatalog: services.Catalog,
		State:          services.WeixinState,
		Images:         fakeImageFetcher{data: []byte("pngbytes"), mime: "image/png"},
		WorkspaceDir:   t.TempDir(),
		Logger:         slog.New(slog.NewTextHandler(io.Discard, nil)),
	})
	if err != nil {
		t.Fatalf("New plugin: %v", err)
	}

	// 1. Unauthorized sender must be ignored completely.
	plugin.handleInboundMessage(ctx, acct, &WeixinMessage{
		MessageID:    "m-unauth",
		FromUserID:   "wx-stranger",
		MessageType:  MessageTypeUser,
		ContextToken: "ctx-bad",
		ItemList:     []MessageItem{{Type: MessageItemTypeText, TextItem: &TextItem{Text: "hello"}}},
	})
	if agentCalls.Load() != 0 {
		t.Fatalf("unauthorized sender triggered agent")
	}

	// 2. Authorized user message triggers agent, saves context_token, filters markdown, uploads image.
	plugin.handleInboundMessage(ctx, acct, &WeixinMessage{
		MessageID:    "m-1",
		FromUserID:   "wx-owner",
		MessageType:  MessageTypeUser,
		ContextToken: "ctx-1",
		ItemList:     []MessageItem{{Type: MessageItemTypeText, TextItem: &TextItem{Text: "帮我分析一下"}}},
	})

	deadline := time.Now().Add(5 * time.Second)
	for time.Now().Before(deadline) {
		mu.Lock()
		n := len(*sent)
		mu.Unlock()
		if n >= 2 {
			break
		}
		time.Sleep(25 * time.Millisecond)
	}
	mu.Lock()
	gotSent := append([]recordedSentMsg(nil), (*sent)...)
	*sent = nil
	mu.Unlock()
	if len(gotSent) != 2 {
		t.Fatalf("expected text + image messages, got %+v", gotSent)
	}
	if gotSent[0].ContextToken != "ctx-1" || strings.Contains(gotSent[0].Text, "#####") || strings.Contains(gotSent[0].Text, "*世界*") || strings.Contains(gotSent[0].Text, "![图表]") {
		t.Fatalf("unexpected filtered text message: %+v", gotSent[0])
	}
	if !gotSent[1].HasImage || gotSent[1].ContextToken != "ctx-1" {
		t.Fatalf("expected outbound image with ctx-1, got %+v", gotSent[1])
	}

	// 3. Slash commands: /sessions, /new, /model grok, then chat uses grok.
	plugin.handleInboundMessage(ctx, acct, &WeixinMessage{
		MessageID:    "m-cmd-sessions",
		FromUserID:   "wx-owner",
		MessageType:  MessageTypeUser,
		ContextToken: "ctx-2",
		ItemList:     []MessageItem{{Type: MessageItemTypeText, TextItem: &TextItem{Text: "/sessions"}}},
	})
	plugin.handleInboundMessage(ctx, acct, &WeixinMessage{
		MessageID:    "m-cmd-model",
		FromUserID:   "wx-owner",
		MessageType:  MessageTypeUser,
		ContextToken: "ctx-2",
		ItemList:     []MessageItem{{Type: MessageItemTypeText, TextItem: &TextItem{Text: "/model grok"}}},
	})
	plugin.handleInboundMessage(ctx, acct, &WeixinMessage{
		MessageID:    "m-2",
		FromUserID:   "wx-owner",
		MessageType:  MessageTypeUser,
		ContextToken: "ctx-3",
		ItemList:     []MessageItem{{Type: MessageItemTypeText, TextItem: &TextItem{Text: "用新模型回答"}}},
	})

	deadline = time.Now().Add(5 * time.Second)
	for time.Now().Before(deadline) {
		mu.Lock()
		n := len(*sent)
		mu.Unlock()
		if n >= 3 {
			break
		}
		time.Sleep(25 * time.Millisecond)
	}
	mu.Lock()
	gotSent = append([]recordedSentMsg(nil), (*sent)...)
	*sent = nil
	mu.Unlock()
	if len(gotSent) < 3 || !strings.Contains(gotSent[0].Text, "最近历史会话") || !strings.Contains(gotSent[2].Text, "来自 Grok") {
		t.Fatalf("unexpected slash/model replies: %+v", gotSent)
	}

	// 4. Scheduled task push uses persisted latest context_token (ctx-3).
	before, err := plugin.currentSession(ctx, acct)
	if err != nil || before == nil {
		t.Fatal("missing active session")
	}
	if err := plugin.PushScheduled(ctx, "local", "每日早报", "今日摘要"); err != nil {
		t.Fatalf("PushScheduled: %v", err)
	}
	mu.Lock()
	gotSent = append([]recordedSentMsg(nil), (*sent)...)
	mu.Unlock()
	if len(gotSent) != 1 || gotSent[0].ContextToken != "ctx-3" || !strings.Contains(gotSent[0].Text, "每日早报") ||
		!strings.Contains(gotSent[0].Text, "今日摘要\n\n本条定时任务推送不支持直接续聊") || strings.Count(gotSent[0].Text, "/sessions") != 1 {
		t.Fatalf("unexpected scheduled push: %+v", gotSent)
	}
	if after, err := plugin.currentSession(ctx, acct); err != nil || after == nil || after.ID() != before.ID() {
		t.Fatal("push switched the active session")
	}
	if err := plugin.PushScheduled(ctx, "local", "长报告", strings.Repeat("长", maxChunkRunes*(maxOutboundTextChunks+1))); err != nil {
		t.Fatal(err)
	}
	mu.Lock()
	long := append([]recordedSentMsg(nil), (*sent)[1:]...)
	mu.Unlock()
	if len(long) != maxOutboundTextChunks {
		t.Fatalf("chunks: %d", len(long))
	}
	for i, m := range long {
		if utf8.RuneCountInString(m.Text) > maxChunkRunes || strings.Contains(m.Text, "/sessions") != (i == len(long)-1) {
			t.Fatalf("unexpected footer or chunk size at %d", i)
		}
	}

	// 5. /unbind clears the account.
	plugin.handleInboundMessage(ctx, acct, &WeixinMessage{
		MessageID:    "m-unbind",
		FromUserID:   "wx-owner",
		MessageType:  MessageTypeUser,
		ContextToken: "ctx-3",
		ItemList:     []MessageItem{{Type: MessageItemTypeText, TextItem: &TextItem{Text: "/unbind"}}},
	})
	if _, err := services.WeixinState.ActiveAccount(ctx); err == nil {
		t.Fatalf("expected account deleted after /unbind")
	}
}

func TestPluginStaleTokenCooldownAndHITL(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	services, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "tuka.db"))
	if err != nil {
		t.Fatalf("NewPersistentServices: %v", err)
	}
	t.Cleanup(func() { _ = services.Close() })

	var srv *httptest.Server
	srv = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/ilink/bot/msg/notifystart", "/ilink/bot/msg/notifystop", "/ilink/bot/sendmessage":
			_, _ = w.Write([]byte(`{"ret":0}`))
		case "/ilink/bot/getupdates":
			_, _ = w.Write([]byte(`{"ret":0,"errcode":-14,"errmsg":"stale"}`))
		default:
			http.NotFound(w, r)
		}
	}))
	defer srv.Close()

	acct := weixinstate.Account{
		AccountID:   "bot-stale@im.bot",
		OwnerUserID: "local",
		ILinkUserID: "wx-owner",
		BotToken:    "tok-stale",
		BaseURL:     srv.URL,
		CDNBaseURL:  srv.URL,
	}
	if err := services.WeixinState.SaveAccount(ctx, acct); err != nil {
		t.Fatalf("SaveAccount: %v", err)
	}

	questions := hitl.NewBroker()
	r := newFakeRunner(t, services.Sessions, "deepseek", func(inv agent.InvocationContext) string { return "ok" })
	cooldownSeen := make(chan StatusSnapshot, 1)
	plugin, err := New(Config{
		AppName:      "tuka",
		AgentName:    "tuka_general_agent",
		DefaultModel: "deepseek",
		Runtimes:     map[string]ModelRuntime{"deepseek": {Runner: r, ModelSystem: "deepseek"}},
		Sessions:     services.Sessions,
		State:        services.WeixinState,
		Questions:    questions,
		Logger:       slog.New(slog.NewTextHandler(io.Discard, nil)),
		OnStatus: func(st StatusSnapshot) {
			if st.State == "paused_cooldown" {
				select {
				case cooldownSeen <- st:
				default:
				}
			}
		},
	})
	if err != nil {
		t.Fatalf("New: %v", err)
	}

	go func() { _ = plugin.Start(ctx) }()
	select {
	case st := <-cooldownSeen:
		if st.PausedUntil == "" {
			t.Fatalf("expected non-empty PausedUntil in cooldown snapshot")
		}
	case <-time.After(5 * time.Second):
		t.Fatalf("timed out waiting for paused_cooldown status")
	}
	cancel()
	_ = plugin.Stop(context.Background())

	notice := formatWeixinQuestionNotice(hitl.PendingQuestion{
		Questions: []hitl.QuestionItem{{
			Header:   "确认",
			Question: "请选择方案",
			Options:  []hitl.QuestionOption{{Label: "方案 A", Description: "推荐"}},
		}},
	})
	if !strings.Contains(notice, "1) 方案 A") {
		t.Fatalf("unexpected HITL notice: %q", notice)
	}
}

func TestPluginGroupRejectionLogoutCancelStatusRecoveryAndBounds(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	services, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "tuka.db"))
	if err != nil {
		t.Fatalf("NewPersistentServices: %v", err)
	}
	t.Cleanup(func() { _ = services.Close() })

	var pollStep atomic.Int32
	var sentMu sync.Mutex
	var sent []recordedSentMsg
	var srv *httptest.Server
	srv = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/ilink/bot/msg/notifystart", "/ilink/bot/msg/notifystop", "/ilink/bot/sendtyping":
			_, _ = w.Write([]byte(`{"ret":0}`))
		case "/ilink/bot/getconfig":
			_ = json.NewEncoder(w).Encode(GetConfigResp{TypingTicket: "t1"})
		case "/ilink/bot/getupdates":
			step := pollStep.Add(1)
			switch step {
			case 1:
				_ = json.NewEncoder(w).Encode(GetUpdatesResp{GetUpdatesBuf: "buf-1"})
			case 2:
				_ = json.NewEncoder(w).Encode(GetUpdatesResp{Ret: intPtr(500), Errmsg: "transient"})
			case 3:
				_ = json.NewEncoder(w).Encode(GetUpdatesResp{GetUpdatesBuf: "buf-2"})
			default:
				select {
				case <-r.Context().Done():
				case <-time.After(200 * time.Millisecond):
					_ = json.NewEncoder(w).Encode(GetUpdatesResp{GetUpdatesBuf: "buf-2"})
				}
			}
		case "/ilink/bot/sendmessage":
			var req SendMessageReq
			if err := json.NewDecoder(r.Body).Decode(&req); err == nil && req.Msg != nil {
				var txt string
				for _, it := range req.Msg.ItemList {
					if it.Type == MessageItemTypeText && it.TextItem != nil {
						txt = it.TextItem.Text
					}
				}
				sentMu.Lock()
				sent = append(sent, recordedSentMsg{
					ToUserID:     req.Msg.ToUserID,
					ContextToken: req.Msg.ContextToken,
					Text:         txt,
				})
				sentMu.Unlock()
			}
			_ = json.NewEncoder(w).Encode(SendMessageResp{MessageID: "srv-1"})
		default:
			http.NotFound(w, r)
		}
	}))
	defer srv.Close()

	acct := weixinstate.Account{
		AccountID:   "bot-rec@im.bot",
		OwnerUserID: "local",
		ILinkUserID: "wx-owner",
		BotToken:    "tok-rec",
		BaseURL:     srv.URL,
		CDNBaseURL:  srv.URL,
	}
	if err := services.WeixinState.SaveAccount(ctx, acct); err != nil {
		t.Fatalf("SaveAccount: %v", err)
	}

	var statusHistory []string
	var statusMu sync.Mutex
	runStarted := make(chan struct{}, 1)
	runCanceled := make(chan struct{}, 1)

	slowAgent, err := agent.New(agent.Config{
		Name: "slow_agent",
		Run: func(inv agent.InvocationContext) iter.Seq2[*session.Event, error] {
			return func(yield func(*session.Event, error) bool) {
				select {
				case runStarted <- struct{}{}:
				default:
				}
				<-inv.Done()
				select {
				case runCanceled <- struct{}{}:
				default:
				}
			}
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	slowRunner, err := runner.New(runner.Config{
		AppName: "tuka", Agent: slowAgent, SessionService: services.Sessions, AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}

	plugin, err := New(Config{
		AppName:      "tuka",
		AgentName:    "tuka_general_agent",
		DefaultModel: "deepseek",
		Runtimes:     map[string]ModelRuntime{"deepseek": {Runner: slowRunner, ModelSystem: "deepseek"}},
		Sessions:     services.Sessions,
		State:        services.WeixinState,
		Logger:       slog.New(slog.NewTextHandler(io.Discard, nil)),
		OnStatus: func(st StatusSnapshot) {
			statusMu.Lock()
			statusHistory = append(statusHistory, st.State)
			statusMu.Unlock()
		},
	})
	if err != nil {
		t.Fatal(err)
	}

	// 1. Group message from bound user must be ignored before saving context token or running commands.
	plugin.handleInboundMessage(ctx, acct, &WeixinMessage{
		MessageID:    "m-group",
		FromUserID:   "wx-owner",
		GroupID:      "wx-group-1",
		MessageType:  MessageTypeUser,
		ContextToken: "ctx-group",
		ItemList:     []MessageItem{{Type: MessageItemTypeText, TextItem: &TextItem{Text: "/whoami"}}},
	})
	if _, ok, _ := services.WeixinState.GetContextToken(ctx, acct.AccountID, "wx-owner"); ok {
		t.Fatalf("group message should not persist context_token")
	}

	// 2. Stored FileData image exceeding DeepSeek 8192px limit must be rejected.
	oversized := inboundImage{
		part:   &genai.Part{FileData: &genai.FileData{FileURI: "tuka-media://sha256/abc", MIMEType: "image/png"}},
		width:  9000,
		height: 100,
	}
	if err := validateInboundImages([]inboundImage{oversized}, "deepseek"); err == nil {
		t.Fatalf("expected error for >8192px stored image under deepseek")
	}

	// 3. Outbound text > 5 chunks must keep <= 5 chunks and each <= maxChunkRunes.
	huge := strings.Repeat("长消息段落内容示例。\n\n", 1500)
	if err := plugin.deliverMarkdownAndImages(ctx, acct, "wx-owner", "ctx-huge", huge, ""); err != nil {
		t.Fatalf("deliverMarkdownAndImages: %v", err)
	}
	sentMu.Lock()
	if len(sent) != maxOutboundTextChunks {
		t.Fatalf("sent chunks = %d, want %d", len(sent), maxOutboundTextChunks)
	}
	for i, m := range sent {
		if n := utf8.RuneCountInString(m.Text); n > maxChunkRunes {
			t.Fatalf("chunk %d length = %d > %d", i, n, maxChunkRunes)
		}
	}
	sent = nil
	sentMu.Unlock()

	// 4. Start monitor, verify connected -> reconnecting -> connected recovery.
	go func() { _ = plugin.Start(ctx) }()
	deadline := time.Now().Add(6 * time.Second)
	recovered := false
	for time.Now().Before(deadline) {
		statusMu.Lock()
		joined := strings.Join(statusHistory, ",")
		statusMu.Unlock()
		if strings.Contains(joined, "connected,reconnecting,connected") {
			recovered = true
			break
		}
		time.Sleep(30 * time.Millisecond)
	}
	if !recovered {
		statusMu.Lock()
		t.Fatalf("expected connected -> reconnecting -> connected transition, got %v", statusHistory)
		statusMu.Unlock()
	}

	// 5. Active run is canceled and produces no post-logout reply when Logout is called.
	plugin.handleInboundMessage(ctx, acct, &WeixinMessage{
		MessageID:    "m-slow",
		FromUserID:   "wx-owner",
		MessageType:  MessageTypeUser,
		ContextToken: "ctx-slow",
		ItemList:     []MessageItem{{Type: MessageItemTypeText, TextItem: &TextItem{Text: "慢任务"}}},
	})
	select {
	case <-runStarted:
	case <-time.After(3 * time.Second):
		t.Fatalf("timed out waiting for slow agent start")
	}
	if _, err := plugin.Logout(ctx); err != nil {
		t.Fatalf("Logout: %v", err)
	}
	select {
	case <-runCanceled:
	case <-time.After(3 * time.Second):
		t.Fatalf("expected Logout to cancel active run")
	}
	time.Sleep(80 * time.Millisecond)
	sentMu.Lock()
	defer sentMu.Unlock()
	if len(sent) != 0 {
		t.Fatalf("expected zero messages sent after Logout, got %+v", sent)
	}
}

func TestDeliverMarkdownAndImagesPreservesImageOrder(t *testing.T) {
	ctx := context.Background()
	services, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "tuka.db"))
	if err != nil {
		t.Fatalf("NewPersistentServices: %v", err)
	}
	t.Cleanup(func() { _ = services.Close() })

	srv, sent, mu := startFakeILinkServer(t)
	acct := weixinstate.Account{
		AccountID:   "bot-order@im.bot",
		OwnerUserID: "local",
		ILinkUserID: "wx-owner",
		BotToken:    "tok-1",
		BaseURL:     srv.URL,
		CDNBaseURL:  srv.URL,
	}
	plugin, err := New(Config{
		AppName:  "tuka",
		Sessions: services.Sessions,
		State:    services.WeixinState,
		Images:   fakeImageFetcher{data: []byte("pngbytes"), mime: "image/png"},
		Logger:   slog.New(slog.NewTextHandler(io.Discard, nil)),
	})
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	md := "开头段落\n\n![图一](https://example.com/a.png)\n\n中间段落\n\n![图二](https://example.com/b.png)\n\n结尾段落"
	if err := plugin.deliverMarkdownAndImages(ctx, acct, "wx-owner", "ctx-1", md, ""); err != nil {
		t.Fatalf("deliverMarkdownAndImages: %v", err)
	}
	mu.Lock()
	got := append([]recordedSentMsg(nil), (*sent)...)
	mu.Unlock()
	if len(got) != 5 {
		t.Fatalf("expected 5 ordered messages, got %d: %+v", len(got), got)
	}
	if !strings.Contains(got[0].Text, "开头段落") || got[0].HasImage {
		t.Fatalf("msg 0 should be leading text: %+v", got[0])
	}
	if !got[1].HasImage || got[1].Text != "" {
		t.Fatalf("msg 1 should be first image: %+v", got[1])
	}
	if !strings.Contains(got[2].Text, "中间段落") || got[2].HasImage {
		t.Fatalf("msg 2 should be middle text: %+v", got[2])
	}
	if !got[3].HasImage || got[3].Text != "" {
		t.Fatalf("msg 3 should be second image: %+v", got[3])
	}
	if !strings.Contains(got[4].Text, "结尾段落") || got[4].HasImage {
		t.Fatalf("msg 4 should be trailing text: %+v", got[4])
	}

	// Exhausting the text chunk budget must still append a truncation notice
	// when later text is dropped.
	mu.Lock()
	*sent = nil
	mu.Unlock()
	huge := strings.Repeat("长", maxChunkRunes*maxOutboundTextChunks) + "\n\n![图三](https://example.com/c.png)\n\n后续结论"
	if err := plugin.deliverMarkdownAndImages(ctx, acct, "wx-owner", "ctx-2", huge, ""); err != nil {
		t.Fatalf("deliverMarkdownAndImages huge: %v", err)
	}
	mu.Lock()
	got = append([]recordedSentMsg(nil), (*sent)...)
	mu.Unlock()
	var textMsgs []recordedSentMsg
	var imageMsgs int
	for _, m := range got {
		if m.HasImage {
			imageMsgs++
		} else {
			textMsgs = append(textMsgs, m)
		}
	}
	if len(textMsgs) != maxOutboundTextChunks || imageMsgs != 1 {
		t.Fatalf("expected %d text + 1 image, got %d text + %d image", maxOutboundTextChunks, len(textMsgs), imageMsgs)
	}
	if !strings.Contains(textMsgs[len(textMsgs)-1].Text, "回复过长已截断") {
		t.Fatalf("last text chunk should contain truncation notice: %+v", textMsgs[len(textMsgs)-1])
	}

	// Images beyond the per-message limit are dropped before chunking, so the
	// surrounding short text stays merged and the trailing conclusion survives.
	mu.Lock()
	*sent = nil
	mu.Unlock()
	var md5 strings.Builder
	for i := 1; i <= 5; i++ {
		md5.WriteString("正文")
		md5.WriteString(string(rune('0' + i)))
		md5.WriteString("\n\n![图")
		md5.WriteString(string(rune('0' + i)))
		md5.WriteString("](https://example.com/")
		md5.WriteString(string(rune('0' + i)))
		md5.WriteString(".png)\n\n")
	}
	md5.WriteString("最终结论")
	if err := plugin.deliverMarkdownAndImages(ctx, acct, "wx-owner", "ctx-3", md5.String(), ""); err != nil {
		t.Fatalf("deliverMarkdownAndImages five images: %v", err)
	}
	mu.Lock()
	got = append([]recordedSentMsg(nil), (*sent)...)
	mu.Unlock()
	textMsgs = nil
	imageMsgs = 0
	var lastText string
	for _, m := range got {
		if m.HasImage {
			imageMsgs++
		} else {
			textMsgs = append(textMsgs, m)
			lastText = m.Text
		}
	}
	if imageMsgs != maxImagesPerMessage {
		t.Fatalf("expected %d images, got %d", maxImagesPerMessage, imageMsgs)
	}
	if len(textMsgs) != maxOutboundTextChunks {
		t.Fatalf("expected %d merged text messages, got %d", maxOutboundTextChunks, len(textMsgs))
	}
	if !strings.Contains(lastText, "正文5") || !strings.Contains(lastText, "最终结论") || strings.Contains(lastText, "回复过长已截断") {
		t.Fatalf("trailing text should be merged and not truncated: %q", lastText)
	}
}

func TestPluginEmptyRuntimesImageFallbackAndQuotedHITL(t *testing.T) {
	ctx := context.Background()
	services, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "tuka.db"))
	if err != nil {
		t.Fatalf("NewPersistentServices: %v", err)
	}
	t.Cleanup(func() { _ = services.Close() })

	srv, sent, mu := startFakeILinkServer(t)
	acct := weixinstate.Account{
		AccountID:   "bot-empty-rt@im.bot",
		OwnerUserID: "local",
		ILinkUserID: "wx-owner",
		BotToken:    "tok-1",
		BaseURL:     srv.URL,
		CDNBaseURL:  srv.URL,
	}
	if err := services.WeixinState.SaveAccount(ctx, acct); err != nil {
		t.Fatalf("SaveAccount: %v", err)
	}

	// 1. Plugin initializes cleanly even with no model runtimes configured, allowing Logout.
	noModelPlugin, err := New(Config{
		AppName:  "tuka",
		Sessions: services.Sessions,
		State:    services.WeixinState,
		Logger:   slog.New(slog.NewTextHandler(io.Discard, nil)),
	})
	if err != nil {
		t.Fatalf("New with empty runtimes: %v", err)
	}
	if removed, err := noModelPlugin.Logout(ctx); err != nil || !removed {
		t.Fatalf("Logout without runtimes = (%v, %v)", removed, err)
	}

	// 2. Image-only response with broken image fetcher sends fallback text instead of silence.
	if err := services.WeixinState.SaveAccount(ctx, acct); err != nil {
		t.Fatalf("SaveAccount: %v", err)
	}
	questions := hitl.NewBroker()
	r := newFakeRunner(t, services.Sessions, "deepseek", func(inv agent.InvocationContext) string { return "ok" })
	plugin, err := New(Config{
		AppName:      "tuka",
		AgentName:    "tuka_general_agent",
		DefaultModel: "deepseek",
		Runtimes:     map[string]ModelRuntime{"deepseek": {Runner: r, ModelSystem: "deepseek"}},
		Sessions:     services.Sessions,
		State:        services.WeixinState,
		Images:       failingImageFetcher{},
		Questions:    questions,
		Logger:       slog.New(slog.NewTextHandler(io.Discard, nil)),
	})
	if err != nil {
		t.Fatal(err)
	}
	if err := plugin.deliverMarkdownAndImages(ctx, acct, "wx-owner", "ctx-img", "![img](https://example.com/broken.png)", ""); err != nil {
		t.Fatalf("deliverMarkdownAndImages: %v", err)
	}
	mu.Lock()
	if len(*sent) != 1 || !strings.Contains((*sent)[0].Text, "图片发送失败") {
		t.Fatalf("expected image fallback notice, got %+v", *sent)
	}
	*sent = nil
	mu.Unlock()

	// 3. Quoted reply to ask_user parses original option number "1" instead of quote prefix.
	sess, err := services.Sessions.Create(ctx, &session.CreateRequest{
		AppName: "tuka", UserID: "local", SessionID: "sess-hitl",
		State: map[string]any{"source": sessionSourceWeixin, "modelProvider": "deepseek"},
	})
	if err != nil {
		t.Fatal(err)
	}
	if err := plugin.selectSession(ctx, acct, sess.Session.ID()); err != nil {
		t.Fatal(err)
	}
	resCh := make(chan hitl.Resolution, 1)
	go func() {
		res, _ := questions.Ask(ctx, hitl.PendingQuestion{
			RequestID: "req-1",
			UserID:    "local",
			SessionID: "sess-hitl",
			Questions: []hitl.QuestionItem{{
				ID:       "q1",
				Question: "选择操作",
				Options:  []hitl.QuestionOption{{Label: "继续"}, {Label: "取消"}},
			}},
		})
		resCh <- res
	}()
	deadline := time.Now().Add(2 * time.Second)
	for time.Now().Before(deadline) && questions.PendingForSession("local", "sess-hitl") == nil {
		time.Sleep(15 * time.Millisecond)
	}
	plugin.handleInboundMessage(ctx, acct, &WeixinMessage{
		MessageID:    "m-quote-hitl",
		FromUserID:   "wx-owner",
		MessageType:  MessageTypeUser,
		ContextToken: "ctx-hitl",
		ItemList: []MessageItem{{
			Type:     MessageItemTypeText,
			TextItem: &TextItem{Text: "1"},
			RefMsg:   &RefMessage{Title: "选择操作 2) 取消"},
		}},
	})
	select {
	case res := <-resCh:
		if res.Status != hitl.StatusAnswered || len(res.Answers) != 1 || len(res.Answers[0].Selected) != 1 || res.Answers[0].Selected[0] != "继续" {
			t.Fatalf("expected option 1 ('继续') selected, got %+v", res)
		}
	case <-time.After(3 * time.Second):
		t.Fatalf("timed out waiting for quoted HITL answer")
	}

	// 4. completeLogin(AlreadyDone: true) clears stale-token cooldown, and Logout blocks subsequent inbound runs.
	pausedUntil := time.Now().UTC().Add(time.Hour)
	if err := services.WeixinState.SetPausedUntil(ctx, acct.AccountID, pausedUntil); err != nil {
		t.Fatalf("SetPausedUntil: %v", err)
	}
	if err := plugin.completeLogin(ctx, LoginResult{AlreadyDone: true}); err != nil {
		t.Fatalf("completeLogin(AlreadyDone): %v", err)
	}
	restored, err := services.WeixinState.ActiveAccount(ctx)
	if err != nil {
		t.Fatalf("ActiveAccount: %v", err)
	}
	if !restored.PausedUntil.IsZero() {
		t.Fatalf("expected PausedUntil cleared on binded_redirect, got %v", restored.PausedUntil)
	}

	if _, err := plugin.Logout(ctx); err != nil {
		t.Fatalf("Logout: %v", err)
	}
	plugin.handleInboundMessage(ctx, acct, &WeixinMessage{
		MessageID:    "m-after-logout",
		FromUserID:   "wx-owner",
		MessageType:  MessageTypeUser,
		ContextToken: "ctx-after",
		ItemList:     []MessageItem{{Type: MessageItemTypeText, TextItem: &TextItem{Text: "after logout"}}},
	})
	time.Sleep(50 * time.Millisecond)
	if plugin.hasActiveRun("local") {
		t.Fatalf("expected no active run accepted after Logout")
	}
}

type failingImageFetcher struct{}

func (failingImageFetcher) FetchImage(context.Context, string) ([]byte, string, error) {
	return nil, "", context.DeadlineExceeded
}

func intPtr(v int) *int { return &v }

type weixinTitleFixture string

func (g weixinTitleFixture) Generate(context.Context, string) (string, error) { return string(g), nil }

func TestWeixinGeneratedTitleSkipsHistoryAndStaleNotifications(t *testing.T) {
	ctx := t.Context()
	svc, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "tuka.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer svc.Close()
	_, err = svc.Sessions.Create(ctx, &session.CreateRequest{AppName: "tuka", UserID: "owner", SessionID: "chat", State: map[string]any{"title": "initial"}})
	if err != nil {
		t.Fatal(err)
	}
	var updates []string
	p := &Plugin{cfg: Config{AppName: "tuka", Sessions: svc.Sessions, OnTitleUpdated: func(id, title string) { updates = append(updates, id+"/"+title) }}}
	for _, title := range []weixinTitleFixture{"generated", "stale"} {
		<-p.startAsyncTitleRewrite(ctx, "owner", "chat", "initial", title, "message")
	}
	got, err := svc.Sessions.Get(ctx, &session.GetRequest{AppName: "tuka", UserID: "owner", SessionID: "chat"})
	if err != nil {
		t.Fatal(err)
	}
	if sessionTitle(got.Session) != "generated" || got.Session.Events().Len() != 0 || len(updates) != 1 || updates[0] != "chat/generated" {
		t.Fatalf("title=%q events=%d updates=%v", sessionTitle(got.Session), got.Session.Events().Len(), updates)
	}
}

func TestWeixinBusyPlaceholderRejectsFirstMessageAndModelChanges(t *testing.T) {
	ctx := t.Context()
	services, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "sessions.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer services.Close()
	srv, sent, mu := startFakeILinkServer(t)
	acct := weixinstate.Account{OwnerUserID: "local", ILinkUserID: "wx", AccountID: "bot", BaseURL: srv.URL, BotToken: "fake"}
	guard := services.Sessions.(interface {
		RunActive(string, string, string) bool
	})
	var calls int
	r := newFakeRunner(t, services.Sessions, "deepseek", func(agent.InvocationContext) string {
		calls++
		if !guard.RunActive("tuka", "local", "shared") {
			t.Error("runner lost the session reservation")
		}
		return "ok"
	})
	p, err := New(Config{
		AppName: "tuka", Sessions: services.Sessions, State: services.WeixinState, DefaultModel: "grok",
		Runtimes: map[string]ModelRuntime{"deepseek": {Runner: r}, "grok": {Runner: r}},
		SetDefaultModel: func(context.Context, string) error {
			t.Fatal("busy /model changed the default model")
			return nil
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	created, err := services.Sessions.Create(ctx, &session.CreateRequest{
		AppName: "tuka", UserID: "local", SessionID: "shared",
		State: map[string]any{"title": "before", "source": "weixin", "weixinEmpty": true, "modelProvider": "deepseek"},
	})
	if err != nil {
		t.Fatal(err)
	}
	if err := p.selectSession(ctx, acct, "shared"); err != nil {
		t.Fatal(err)
	}
	other, err := tukaruntime.BeginChannelRun(ctx, services.Sessions, "tuka", "local", created.Session)
	if err != nil {
		t.Fatal(err)
	}
	defer other.Close()
	if _, err := p.runAgent(ctx, acct, "rejected", nil, &activeRun{}); !errors.Is(err, tukaruntime.ErrSessionBusy) {
		t.Fatalf("first message: %v", err)
	}
	for _, cmd := range []string{"/model grok", "/new"} {
		if ok, err := p.handleSlashCommand(ctx, acct, "wx", "ctx", cmd); err != nil || !ok {
			t.Fatalf("%s: handled=%v err=%v", cmd, ok, err)
		}
	}
	mu.Lock()
	replies := append([]recordedSentMsg(nil), (*sent)...)
	mu.Unlock()
	if len(replies) != 2 || !strings.Contains(replies[0].Text, "会话正在处理") || !strings.Contains(replies[1].Text, "会话正在处理") {
		t.Fatalf("expected busy replies for /model and /new: %+v", replies)
	}
	current, err := p.currentSession(ctx, acct)
	if err != nil {
		t.Fatal(err)
	}
	if calls != 0 || current.ID() != "shared" || current.Events().Len() != 0 || !sessioncatalog.IsEmptyChannel(current) ||
		sessionTitle(current) != "before" || sessionModel(current) != "deepseek" || !current.LastUpdateTime().Equal(created.Session.LastUpdateTime()) {
		t.Fatalf("busy requests changed placeholder: calls=%d events=%d title=%q model=%q", calls, current.Events().Len(), sessionTitle(current), sessionModel(current))
	}
	ev := session.NewEvent(other.Context, "other")
	ev.Author = "system"
	ev.Actions.StateDelta["weixinEmpty"] = false
	ev.Actions.StateDelta["title"] = "other title"
	if err := services.Sessions.AppendEvent(other.Context, created.Session, ev); err != nil {
		t.Fatal(err)
	}
	other.Close()
	if err := tukaruntime.SetEmptyChannelModel(ctx, services.Sessions, current, "grok"); err == nil {
		t.Fatal("stale selection converted a conversation back into a placeholder")
	}
	if _, err := p.runAgent(ctx, acct, "accepted", nil, &activeRun{}); err != nil {
		t.Fatal(err)
	}
	current, err = p.currentSession(ctx, acct)
	if err != nil || calls != 1 || sessionTitle(current) != "other title" || sessionModel(current) != "deepseek" || sessioncatalog.IsEmptyChannel(current) || guard.RunActive("tuka", "local", "shared") {
		t.Fatalf("retry changed the other turn or leaked its reservation: calls=%d session=%v err=%v", calls, current, err)
	}
}

func TestQuestionDeliveryReloadsPeerContext(t *testing.T) {
	ctx := t.Context()
	sv, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "test.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer sv.Close()
	srv, sent, mu := startFakeILinkServer(t)
	acct := weixinstate.Account{AccountID: "fixture", OwnerUserID: "owner", ILinkUserID: "peer", BotToken: "fixture-token", BaseURL: srv.URL}
	if err = sv.WeixinState.SaveAccount(ctx, acct); err != nil {
		t.Fatal(err)
	}
	if err = sv.WeixinState.SaveContextToken(ctx, acct.AccountID, "peer", "new-context"); err != nil {
		t.Fatal(err)
	}
	p, err := New(Config{AppName: "test", State: sv.WeixinState, Sessions: sv.Sessions, Logger: slog.Default()})
	if err != nil {
		t.Fatal(err)
	}
	r := hitl.Record{PendingQuestion: hitl.PendingQuestion{UserID: "owner"}, Origin: hitl.Origin{Channel: "weixin", Account: "fixture", Peer: "peer"}}
	text := "answer"
	if err = p.QuestionDelivery(ctx, r, &text); err != nil {
		t.Fatal(err)
	}
	r.Origin.Peer = "other"
	if err = p.QuestionDelivery(ctx, r, &text); err == nil {
		t.Fatal("accepted wrong peer")
	}
	mu.Lock()
	defer mu.Unlock()
	if len(*sent) != 1 || (*sent)[0].ContextToken != "new-context" || (*sent)[0].ToUserID != "peer" {
		t.Fatal("did not use latest authorized destination")
	}
}
