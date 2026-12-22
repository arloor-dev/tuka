package api

import (
	"bytes"
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"testing"
	"time"

	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/workspace"
	"google.golang.org/adk/v2/session"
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
