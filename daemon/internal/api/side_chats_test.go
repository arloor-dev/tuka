package api

import (
	"bytes"
	"context"
	"encoding/json"
	"iter"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/contextcompact"
	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessionrun"
	"github.com/arloor/tuka/daemon/internal/turncontext"
	"github.com/arloor/tuka/daemon/internal/workspace"
	"google.golang.org/adk/v2/agent"
	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/plugin"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

func TestSideChatsForkProjectionAndCascadeDelete(t *testing.T) {
	ctx := context.Background()
	dbPath := filepath.Join(t.TempDir(), "tuka.db")
	services, err := tukaruntime.NewPersistentServices(ctx, dbPath)
	if err != nil {
		t.Fatalf("NewPersistentServices: %v", err)
	}
	defer func() { _ = services.Close() }()

	parentResp, err := services.Sessions.Create(ctx, &session.CreateRequest{
		AppName:   "tuka",
		UserID:    "default",
		SessionID: "parent-1",
		State: map[string]any{
			"title":         "主任务",
			"modelProvider": "openai",
		},
	})
	if err != nil {
		t.Fatalf("Create parent: %v", err)
	}
	ev1 := &session.Event{ID: "p-ev-1", InvocationID: "inv-1", Author: "user", Timestamp: time.Now().UTC().Add(-2 * time.Minute)}
	ev1.Content = genai.NewContentFromText("主任务提问", "user")
	if err := services.Sessions.AppendEvent(ctx, parentResp.Session, ev1); err != nil {
		t.Fatalf("AppendEvent ev1: %v", err)
	}
	ev2 := &session.Event{ID: "p-ev-2", InvocationID: "inv-1", Author: "assistant", Timestamp: time.Now().UTC().Add(-time.Minute)}
	ev2.Content = genai.NewContentFromText("主任务回答", "model")
	if err := services.Sessions.AppendEvent(ctx, parentResp.Session, ev2); err != nil {
		t.Fatalf("AppendEvent ev2: %v", err)
	}

	srv, err := NewServer(Config{
		AppName:         "tuka",
		DefaultUserID:   "default",
		DefaultModel:    "openai",
		InternalAPIKey:  "0123456789abcdef0123456789abcdef",
		Sessions:        services.Sessions,
		SessionLookup:   services.Catalog,
		SessionCatalog:  services.Catalog,
		WorkspaceDir:    t.TempDir(),
		WorkspaceLoader: workspace.Loader{},
	})
	if err != nil {
		t.Fatalf("NewServer: %v", err)
	}

	doReq := func(method, target string, body []byte) *httptest.ResponseRecorder {
		req := httptest.NewRequest(method, target, bytes.NewReader(body))
		req.Header.Set("Authorization", "Bearer 0123456789abcdef0123456789abcdef")
		if len(body) > 0 {
			req.Header.Set("Content-Type", "application/json")
		}
		rec := httptest.NewRecorder()
		srv.ServeHTTP(rec, req)
		return rec
	}

	// 1. Fork side chat
	rec := doReq(http.MethodPost, "/api/chat/sessions/parent-1/side-chats", []byte(`{"title":"侧边追问"}`))
	if rec.Code != http.StatusOK {
		t.Fatalf("POST side-chats status=%d body=%s", rec.Code, rec.Body.String())
	}
	var createOut struct {
		SideChat SideChatListItem `json:"sideChat"`
	}
	if err := json.Unmarshal(rec.Body.Bytes(), &createOut); err != nil {
		t.Fatalf("decode createSideChat: %v", err)
	}
	sideID := createOut.SideChat.ID
	if sideID == "" || createOut.SideChat.ParentSessionID != "parent-1" || createOut.SideChat.ForkAfterEventID != "p-ev-2" {
		t.Fatalf("unexpected sideChat: %+v", createOut.SideChat)
	}

	// 2. Append one new event to side chat; GET side chat detail must only project events after fork.
	childResp, err := services.Sessions.Get(ctx, &session.GetRequest{AppName: "tuka", UserID: "default", SessionID: sideID})
	if err != nil {
		t.Fatalf("Get child: %v", err)
	}
	evSide := &session.Event{ID: "s-ev-1", InvocationID: "inv-side", Author: "user", Timestamp: time.Now().UTC()}
	evSide.Content = genai.NewContentFromText("分叉后的新问题", "user")
	if err := services.Sessions.AppendEvent(ctx, childResp.Session, evSide); err != nil {
		t.Fatalf("AppendEvent child: %v", err)
	}
	evBoundary := &session.Event{
		ID:           "s-ev-boundary",
		InvocationID: "metadata-sidechat-inv-side",
		Author:       agentapp.Name,
		Timestamp:    time.Now().UTC().Add(time.Millisecond),
	}
	evBoundary.CustomMetadata = map[string]any{"tuka_side_chat_boundary": "inv-side"}
	evBoundary.Content = turncontext.BeforeInput("inv-side", agentapp.SideChatForkBoundaryNotice)
	if err := services.Sessions.AppendEvent(ctx, childResp.Session, evBoundary); err != nil {
		t.Fatalf("AppendEvent boundary: %v", err)
	}

	detailRec := doReq(http.MethodGet, "/api/chat/sessions/"+sideID, nil)
	if detailRec.Code != http.StatusOK {
		t.Fatalf("GET side chat status=%d body=%s", detailRec.Code, detailRec.Body.String())
	}
	var detailOut struct {
		Events   []EventView   `json:"events"`
		SideChat *SideChatInfo `json:"sideChat"`
	}
	if err := json.Unmarshal(detailRec.Body.Bytes(), &detailOut); err != nil {
		t.Fatalf("decode detail: %v", err)
	}
	if detailOut.SideChat == nil || detailOut.SideChat.ParentSessionID != "parent-1" {
		t.Fatalf("expected sideChat info, got %+v", detailOut.SideChat)
	}
	if len(detailOut.Events) != 1 || detailOut.Events[0].ID != "s-ev-1" {
		t.Fatalf("expected only post-fork event s-ev-1, got %+v", detailOut.Events)
	}

	// 3. List side chats returns the created item.
	listRec := doReq(http.MethodGet, "/api/chat/sessions/parent-1/side-chats", nil)
	if listRec.Code != http.StatusOK {
		t.Fatalf("GET side-chats status=%d body=%s", listRec.Code, listRec.Body.String())
	}
	var listOut struct {
		SideChats []SideChatListItem `json:"sideChats"`
	}
	if err := json.Unmarshal(listRec.Body.Bytes(), &listOut); err != nil {
		t.Fatalf("decode list: %v", err)
	}
	if len(listOut.SideChats) != 1 || listOut.SideChats[0].ID != sideID {
		t.Fatalf("unexpected list: %+v", listOut.SideChats)
	}

	// 4. Deleting parent cascades deletion of side chat.
	delRec := doReq(http.MethodDelete, "/api/chat/sessions/parent-1", nil)
	if delRec.Code != http.StatusNoContent {
		t.Fatalf("DELETE parent status=%d body=%s", delRec.Code, delRec.Body.String())
	}
	if _, err := services.Sessions.Get(ctx, &session.GetRequest{AppName: "tuka", UserID: "default", SessionID: sideID}); err == nil {
		t.Fatalf("expected side chat %s to be cascade deleted", sideID)
	}
}

func TestCreateSideChatWhileParentIsRunningAndGuardsDestructiveOps(t *testing.T) {
	ctx := context.Background()
	dbPath := filepath.Join(t.TempDir(), "tuka-running-fork.db")
	services, err := tukaruntime.NewPersistentServices(ctx, dbPath)
	if err != nil {
		t.Fatalf("NewPersistentServices: %v", err)
	}
	defer func() { _ = services.Close() }()

	parentResp, err := services.Sessions.Create(ctx, &session.CreateRequest{
		AppName:   "tuka",
		UserID:    "default",
		SessionID: "parent-run",
		State: map[string]any{
			"title":         "运行中的主任务",
			"modelProvider": "openai",
		},
	})
	if err != nil {
		t.Fatalf("Create parent: %v", err)
	}
	ev1 := &session.Event{ID: "p-1", InvocationID: "inv-1", Author: "user", Timestamp: time.Now().UTC().Add(-2 * time.Minute)}
	ev1.Content = genai.NewContentFromText("第一轮问题", "user")
	ev2 := &session.Event{ID: "p-2", InvocationID: "inv-1", Author: "assistant", Timestamp: time.Now().UTC().Add(-time.Minute)}
	ev2.Content = genai.NewContentFromText("第一轮回答", "model")
	// Simulate an active turn 2 with an in-flight unclosed tool call.
	ev3 := &session.Event{ID: "p-3", InvocationID: "inv-2", Author: "user", Timestamp: time.Now().UTC().Add(-10 * time.Second)}
	ev3.Content = genai.NewContentFromText("第二轮运行中任务", "user")
	ev4 := &session.Event{ID: "p-4", InvocationID: "inv-2", Author: "assistant", Timestamp: time.Now().UTC()}
	ev4.Content = &genai.Content{
		Role:  "model",
		Parts: []*genai.Part{{FunctionCall: &genai.FunctionCall{ID: "call-live", Name: "run_shell"}}},
	}
	for _, ev := range []*session.Event{ev1, ev2, ev3, ev4} {
		if err := services.Sessions.AppendEvent(ctx, parentResp.Session, ev); err != nil {
			t.Fatalf("AppendEvent %s: %v", ev.ID, err)
		}
	}

	srv, err := NewServer(Config{
		AppName:         "tuka",
		DefaultUserID:   "default",
		DefaultModel:    "openai",
		InternalAPIKey:  "0123456789abcdef0123456789abcdef",
		Sessions:        services.Sessions,
		SessionLookup:   services.Catalog,
		SessionCatalog:  services.Catalog,
		WorkspaceDir:    t.TempDir(),
		WorkspaceLoader: workspace.Loader{},
	})
	if err != nil {
		t.Fatalf("NewServer: %v", err)
	}

	doReq := func(method, target string, body []byte) *httptest.ResponseRecorder {
		req := httptest.NewRequest(method, target, bytes.NewReader(body))
		req.Header.Set("Authorization", "Bearer 0123456789abcdef0123456789abcdef")
		if len(body) > 0 {
			req.Header.Set("Content-Type", "application/json")
		}
		rec := httptest.NewRecorder()
		srv.ServeHTTP(rec, req)
		return rec
	}

	guard := services.Sessions.(interface {
		AcquireRun(string, string, string, context.CancelFunc) (func(), bool)
		BeginRollback(context.Context, string, string, string) (func(), error)
		TryAcquireBackgroundCommit(string, string, string) (func(), bool)
	})
	runCtx, cancel := context.WithCancel(ctx)
	defer cancel()
	releaseTurn, ok := srv.turns.tryAcquire("default", "parent-run")
	if !ok {
		t.Fatal("failed to acquire parent turn")
	}
	releaseRun, ok := guard.AcquireRun("tuka", "default", "parent-run", cancel)
	if !ok {
		t.Fatal("failed to acquire parent run")
	}

	// Forking while parent is actively running must succeed and snapshot at the safe cut (p-3, trimming unclosed p-4).
	rec := doReq(http.MethodPost, "/api/chat/sessions/parent-run/side-chats", []byte(`{"title":"运行中分叉"}`))
	if rec.Code != http.StatusOK {
		t.Fatalf("POST side-chats while running status=%d body=%s", rec.Code, rec.Body.String())
	}
	if runCtx.Err() != nil {
		t.Fatal("forking side chat cancelled the active parent run")
	}
	var createOut struct {
		SideChat SideChatListItem `json:"sideChat"`
	}
	if err := json.Unmarshal(rec.Body.Bytes(), &createOut); err != nil {
		t.Fatalf("decode createSideChat: %v", err)
	}
	if createOut.SideChat.ForkAfterEventID != "p-3" || createOut.SideChat.ForkTurnCount != 2 {
		t.Fatalf("unexpected fork snapshot while running: %+v", createOut.SideChat)
	}

	// Parent finishes its in-flight tool call after the fork; child snapshot stays frozen at p-3.
	ev5 := &session.Event{ID: "p-5", InvocationID: "inv-2", Author: "user", Timestamp: time.Now().UTC().Add(time.Second)}
	ev5.Content = &genai.Content{
		Role:  "user",
		Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{ID: "call-live", Name: "run_shell", Response: map[string]any{"ok": true}}}},
	}
	if err := services.Sessions.AppendEvent(ctx, parentResp.Session, ev5); err != nil {
		t.Fatalf("parent AppendEvent after fork: %v", err)
	}
	childGot, err := services.Sessions.Get(ctx, &session.GetRequest{AppName: "tuka", UserID: "default", SessionID: createOut.SideChat.ID})
	if err != nil {
		t.Fatalf("Get child: %v", err)
	}
	if childGot.Session.Events().Len() != 3 {
		t.Fatalf("child event count = %d, want 3 (p-1, p-2, p-3)", childGot.Session.Events().Len())
	}

	releaseRun()
	releaseTurn()

	// Destructive operations (delete / rollback) must still reject concurrent fork with 409 session_busy.
	releaseBg, ok := guard.TryAcquireBackgroundCommit("tuka", "default", "parent-run")
	if !ok {
		t.Fatal("failed to acquire background commit")
	}
	busyDeleteRec := doReq(http.MethodPost, "/api/chat/sessions/parent-run/side-chats", []byte(`{"title":"删除中分叉"}`))
	if busyDeleteRec.Code != http.StatusConflict {
		t.Fatalf("POST side-chats during delete status=%d body=%s", busyDeleteRec.Code, busyDeleteRec.Body.String())
	}
	releaseBg()

	releaseRollback, err := guard.BeginRollback(ctx, "tuka", "default", "parent-run")
	if err != nil {
		t.Fatalf("BeginRollback: %v", err)
	}
	busyRollbackRec := doReq(http.MethodPost, "/api/chat/sessions/parent-run/side-chats", []byte(`{"title":"回滚中分叉"}`))
	if busyRollbackRec.Code != http.StatusConflict {
		t.Fatalf("POST side-chats during rollback status=%d body=%s", busyRollbackRec.Code, busyRollbackRec.Body.String())
	}
	releaseRollback()
}

func TestMultiRepoGitStatusAndWorkspaceFiles(t *testing.T) {
	ctx := context.Background()
	tmp := t.TempDir()
	repoA := filepath.Join(tmp, "repo-a")
	repoB := filepath.Join(tmp, "repo-b")
	for _, dir := range []string{repoA, repoB} {
		if err := os.MkdirAll(dir, 0o755); err != nil {
			t.Fatal(err)
		}
		for _, args := range [][]string{
			{"init", "-b", "main"},
			{"config", "user.email", "test@example.com"},
			{"config", "user.name", "Tester"},
		} {
			cmd := exec.Command("git", append([]string{"-C", dir}, args...)...)
			if out, err := cmd.CombinedOutput(); err != nil {
				t.Fatalf("git %v: %v (%s)", args, err, out)
			}
		}
	}
	if err := os.WriteFile(filepath.Join(repoA, "README.md"), []byte("# Repo A\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(repoB, "notes.md"), []byte("# Repo B\n"), 0o644); err != nil {
		t.Fatal(err)
	}

	status := workspace.LoadGitStatus(ctx, []string{repoA, repoB})
	if !status.IsRepo || len(status.Repos) != 2 {
		t.Fatalf("expected 2 repos, got isRepo=%v len=%d", status.IsRepo, len(status.Repos))
	}
	diffB, err := workspace.LoadGitDiffForRepo(ctx, []string{repoA, repoB}, status.Repos[1].Root, "notes.md")
	if err != nil || diffB.Path != "notes.md" || diffB.Diff == "" {
		t.Fatalf("expected diff for repoB notes.md, got %+v err=%v", diffB, err)
	}

	files := workspace.ListWorkspaceFiles(ctx, []string{repoA, repoB}, nil, "notes", true, 20)
	if len(files) != 1 || files[0].Name != "notes.md" || !files[0].IsMarkdown {
		t.Fatalf("expected notes.md match, got %+v", files)
	}
}

func TestSideChatManualCompactionPublishesParentIDAndPreservesProjection(t *testing.T) {
	ctx := context.Background()
	services, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "side-compact.db"))
	if err != nil {
		t.Fatalf("NewPersistentServices: %v", err)
	}
	defer func() { _ = services.Close() }()

	parentResp, err := services.Sessions.Create(ctx, &session.CreateRequest{
		AppName:   "tuka",
		UserID:    "default",
		SessionID: "parent-compact",
		State: map[string]any{
			"title":         "主任务",
			"modelProvider": "openai",
		},
	})
	if err != nil {
		t.Fatalf("Create parent: %v", err)
	}
	appendDialogueTurn(t, ctx, services.Sessions, parentResp.Session, "父会话第一轮", "父会话回复")

	entered, release := make(chan struct{}), make(chan struct{})
	defer func() {
		select {
		case <-release:
		default:
			close(release)
		}
	}()
	compactor := contextcompact.NewManualCompactor(contextcompact.ManualCompactorConfig{
		Sessions: services.Sessions,
		ResolveModel: func(context.Context, session.Session) (contextcompact.IdleModelTarget, bool) {
			return contextcompact.IdleModelTarget{
				Provider: "openai",
				Summarizer: stubManualSummarizer{
					fn: func(context.Context, []*session.Event) (compaction.SummarizeResult, error) {
						close(entered)
						<-release
						return compaction.SummarizeResult{
							Content: genai.NewContentFromText("Side chat compacted summary.", genai.RoleUser),
						}, nil
					},
				},
				Estimate: func(_ context.Context, events []*session.Event) (int, error) {
					if len(events) == 1 && events[0].Actions.Compaction != nil {
						return 600, nil
					}
					return 12000, nil
				},
			}, true
		},
	})

	eventsHub := NewEventHub()
	defer eventsHub.Close()
	subID, evCh := eventsHub.subscribeWithScope(ScopeLocalAdmin, "default")
	defer eventsHub.unsubscribe(subID)

	runs := sessionrun.New(services.DB(), services.ReadDB(), "")
	srv, err := NewServer(Config{SessionRuns: runs, EnableSessionRuns: true,
		AppName:          "tuka",
		DefaultUserID:    "default",
		DefaultModel:     "openai",
		InternalAPIKey:   testInternalAPIKey,
		Sessions:         services.Sessions,
		SessionLookup:    services.Catalog,
		SessionCatalog:   services.Catalog,
		ManualCompaction: compactor,
		Events:           eventsHub,
		WorkspaceDir:     t.TempDir(),
		WorkspaceLoader:  workspace.Loader{},
	})
	if err != nil {
		t.Fatalf("NewServer: %v", err)
	}

	doReq := func(method, target string, body []byte) *httptest.ResponseRecorder {
		req := httptest.NewRequest(method, target, bytes.NewReader(body))
		req.Header.Set("Authorization", "Bearer "+testInternalAPIKey)
		if len(body) > 0 {
			req.Header.Set("Content-Type", "application/json")
		}
		rec := httptest.NewRecorder()
		srv.ServeHTTP(rec, req)
		return rec
	}

	forkRec := doReq(http.MethodPost, "/api/chat/sessions/parent-compact/side-chats", []byte(`{"title":"可压缩侧边会话"}`))
	if forkRec.Code != http.StatusOK {
		t.Fatalf("fork status=%d body=%s", forkRec.Code, forkRec.Body.String())
	}
	var forkOut struct {
		SideChat SideChatListItem `json:"sideChat"`
	}
	if err := json.Unmarshal(forkRec.Body.Bytes(), &forkOut); err != nil {
		t.Fatalf("decode fork: %v", err)
	}
	sideID := forkOut.SideChat.ID

	childResp, err := services.Sessions.Get(ctx, &session.GetRequest{AppName: "tuka", UserID: "default", SessionID: sideID})
	if err != nil {
		t.Fatalf("Get child: %v", err)
	}
	appendDialogueTurn(t, ctx, services.Sessions, childResp.Session, "侧边追问", "侧边回答")

	compactRec := doReq(http.MethodPost, "/api/chat/sessions/"+sideID+"/compact", nil)
	if compactRec.Code != http.StatusAccepted {
		t.Fatalf("compact status=%d body=%s", compactRec.Code, compactRec.Body.String())
	}

	select {
	case <-entered:
	case <-time.After(3 * time.Second):
		t.Fatal("compactor not started")
	}
	for range 2 {
		var snap sessionrun.Snapshot
		res := doReq("GET", "/api/chat/sessions/"+sideID+"/run-state", nil)
		if json.Unmarshal(res.Body.Bytes(), &snap) != nil || snap.Active == nil || snap.Active.CanSteer || snap.Active.Kind != "manual_compaction" || snap.Parent != "parent-compact" {
			t.Fatal(res.Body.String())
		}
	}
	fixtureSubmission(t, srv, "default", "waiting", RunInput{SessionID: sideID, Message: "after"})
	if keys, e := runs.Ready(ctx); e != nil || len(keys) != 0 {
		t.Fatal(keys, e)
	}
	close(release)
	seen := map[string]string{}
	deadline := time.After(5 * time.Second)
	for len(seen) < 3 {
		select {
		case evt := <-evCh:
			if evt.Type != "run_started" && evt.Type != "session_updated" && evt.Type != "run_finished" {
				continue
			}
			payload := evt.Payload
			if payload["sessionId"] != sideID {
				continue
			}
			parentID, _ := payload["parentSessionId"].(string)
			seen[evt.Type] = parentID
		case <-deadline:
			t.Fatalf("timed out waiting for side-chat compaction events, got %v", seen)
		}
	}
	for _, kind := range []string{"run_started", "session_updated", "run_finished"} {
		if seen[kind] != "parent-compact" {
			t.Fatalf("%s parentSessionId = %q, want parent-compact", kind, seen[kind])
		}
	}

	detailRec := doReq(http.MethodGet, "/api/chat/sessions/"+sideID, nil)
	if detailRec.Code != http.StatusOK {
		t.Fatalf("GET side chat status=%d body=%s", detailRec.Code, detailRec.Body.String())
	}
	var detailOut struct {
		Events []EventView `json:"events"`
	}
	if err := json.Unmarshal(detailRec.Body.Bytes(), &detailOut); err != nil {
		t.Fatalf("decode detail: %v", err)
	}
	hasCompaction := false
	for _, ev := range detailOut.Events {
		for _, p := range ev.Parts {
			if p.Text == "父会话第一轮" || p.Text == "父会话回复" {
				t.Fatalf("inherited parent event leaked after side-chat compaction: %+v", ev)
			}
			if p.Type == "compaction" {
				hasCompaction = true
			}
		}
	}
	if !hasCompaction {
		t.Fatalf("expected compaction event in post-fork projection, got %+v", detailOut.Events)
	}
}

type sideChatRollbackModel struct {
	seen [][]string
}

func (*sideChatRollbackModel) Capabilities() adkmodel.Capabilities { return adkmodel.Capabilities{} }
func (*sideChatRollbackModel) Name() string                        { return "sidechat-rollback-fixture" }

func (m *sideChatRollbackModel) GenerateContent(_ context.Context, req *adkmodel.LLMRequest, _ bool) iter.Seq2[*adkmodel.LLMResponse, error] {
	ordered := turncontext.ForModel(req.Contents)
	texts := make([]string, 0, len(ordered))
	for _, c := range ordered {
		if c == nil {
			continue
		}
		var s string
		for _, p := range c.Parts {
			if p != nil {
				s += p.Text
			}
		}
		texts = append(texts, s)
	}
	m.seen = append(m.seen, texts)
	return func(yield func(*adkmodel.LLMResponse, error) bool) {
		yield(&adkmodel.LLMResponse{
			Content:      genai.NewContentFromText("侧边答复", genai.RoleModel),
			FinishReason: genai.FinishReasonStop,
		}, nil)
	}
}

func TestSideChatBoundaryRollbackReinjects(t *testing.T) {
	ctx := context.Background()
	services, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "side-rollback.db"))
	if err != nil {
		t.Fatalf("NewPersistentServices: %v", err)
	}
	defer func() { _ = services.Close() }()

	parentResp, err := services.Sessions.Create(ctx, &session.CreateRequest{
		AppName:   "tuka",
		UserID:    "default",
		SessionID: "parent-rb",
		State:     map[string]any{"title": "主任务", "modelProvider": "openai"},
	})
	if err != nil {
		t.Fatalf("Create parent: %v", err)
	}
	appendDialogueTurn(t, ctx, services.Sessions, parentResp.Session, "主任务诉求", "主任务回复")

	forked, err := tukaruntime.ForkSession(ctx, services.Sessions, "tuka", "default", "parent-rb", "side-rb", "侧边回滚", "openai")
	if err != nil {
		t.Fatalf("ForkSession: %v", err)
	}

	rec := &sideChatRollbackModel{}
	ag, err := agentapp.New(agentapp.Config{Name: "tuka", Model: rec, Instruction: "stable"})
	if err != nil {
		t.Fatalf("agentapp.New: %v", err)
	}
	markPlugin, err := plugin.New(plugin.Config{Name: "mark_input", OnUserMessageCallback: turncontext.MarkInput})
	if err != nil {
		t.Fatalf("markPlugin: %v", err)
	}
	sidePlugin, err := agentapp.SideChatPlugin(services.Sessions)
	if err != nil {
		t.Fatalf("SideChatPlugin: %v", err)
	}
	r, err := runner.New(runner.Config{
		AppName:        "tuka",
		Agent:          ag,
		SessionService: services.Sessions,
		PluginConfig:   runner.PluginConfig{Plugins: []*plugin.Plugin{markPlugin, sidePlugin}},
	})
	if err != nil {
		t.Fatalf("runner.New: %v", err)
	}

	for _, runErr := range r.Run(ctx, "default", forked.SessionID, genai.NewContentFromText("侧边首问", genai.RoleUser), agent.RunConfig{}) {
		if runErr != nil {
			t.Fatalf("side turn 1: %v", runErr)
		}
	}
	want1 := []string{"主任务诉求", "主任务回复", agentapp.SideChatForkBoundaryNotice, "侧边首问"}
	if len(rec.seen) != 1 || !slices.Equal(rec.seen[0], want1) {
		t.Fatalf("turn 1 contents = %v, want %v", rec.seen, want1)
	}

	// Find the first post-fork user event and roll it back.
	got, err := services.Sessions.Get(ctx, &session.GetRequest{AppName: "tuka", UserID: "default", SessionID: forked.SessionID})
	if err != nil {
		t.Fatalf("Get side: %v", err)
	}
	var turn1EventID string
	for e := range got.Session.Events().All() {
		if e != nil && e.Author == "user" && e.Content != nil && len(e.Content.Parts) > 0 && e.Content.Parts[0].Text == "侧边首问" {
			turn1EventID = e.ID
			break
		}
	}
	if turn1EventID == "" {
		t.Fatal("failed to locate side turn 1 user event")
	}
	rollbacker := services.Sessions.(interface {
		Rollback(context.Context, string, string, string, string, string) error
	})
	if err := rollbacker.Rollback(ctx, "tuka", "default", forked.SessionID, turn1EventID, "openai"); err != nil {
		t.Fatalf("Rollback: %v", err)
	}

	// Re-sending after rollback must cleanly re-inject the fork boundary notice.
	for _, runErr := range r.Run(ctx, "default", forked.SessionID, genai.NewContentFromText("重发侧边首问", genai.RoleUser), agent.RunConfig{}) {
		if runErr != nil {
			t.Fatalf("side retry turn 1: %v", runErr)
		}
	}
	want2 := []string{"主任务诉求", "主任务回复", agentapp.SideChatForkBoundaryNotice, "重发侧边首问"}
	if len(rec.seen) != 2 || !slices.Equal(rec.seen[1], want2) {
		t.Fatalf("retry turn 1 contents = %v, want %v", rec.seen[1], want2)
	}
}
