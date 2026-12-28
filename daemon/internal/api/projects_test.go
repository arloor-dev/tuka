package api

import (
	"bufio"
	"context"
	"database/sql"
	"encoding/json"
	"iter"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/workspace"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
	"gorm.io/driver/sqlite"
)

func TestProjectRunSnapshotAndOwnership(t *testing.T) {
	ctx := context.Background()
	db, err := sql.Open(sqlite.DriverName, filepath.Join(t.TempDir(), "projects.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = db.Close() }()
	store, err := workspace.NewStore(ctx, db, nil)
	if err != nil {
		t.Fatal(err)
	}
	root := t.TempDir()
	second := t.TempDir()
	p, err := store.Save(ctx, "test-user", "", "project", []string{root, second})
	if err != nil {
		t.Fatal(err)
	}
	server, sessions := testServer(t, func(c *Config) { c.Projects = store; c.WorkspaceDir = root })
	// A directory can disappear after saving a project but before its first run.
	if err := os.Remove(second); err != nil {
		t.Fatal(err)
	}
	request := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(`{"message":"implement","projectId":"`+p.ID+`"}`))
	setTestIdentity(request, "test-user")
	response := httptest.NewRecorder()
	server.ServeHTTP(response, request)
	if response.Code != 200 {
		t.Fatalf("run: %d %s", response.Code, response.Body.String())
	}
	list, err := sessions.List(ctx, &session.ListRequest{AppName: "tuka", UserID: "test-user"})
	if err != nil || len(list.Sessions) != 1 {
		t.Fatalf("sessions: %v %v", list, err)
	}
	sid := list.Sessions[0].ID()
	request = httptest.NewRequest(http.MethodGet, "/api/chat/workspace?sessionId="+sid, nil)
	setTestIdentity(request, "test-user")
	response = httptest.NewRecorder()
	server.ServeHTTP(response, request)
	var degraded workspace.Context
	if err := json.Unmarshal(response.Body.Bytes(), &degraded); err != nil || len(degraded.Roots) != 1 ||
		!strings.Contains(strings.Join(degraded.Warnings, "\n"), "已跳过") {
		t.Fatalf("missing runtime warning: %d %s", response.Code, response.Body.String())
	}
	if err := os.Mkdir(second, 0700); err != nil {
		t.Fatal(err)
	}
	if _, err := store.Save(ctx, "test-user", p.ID, "renamed", []string{second}); err != nil {
		t.Fatal(err)
	}
	request = httptest.NewRequest(http.MethodGet, "/api/chat/workspace?sessionId="+sid, nil)
	setTestIdentity(request, "test-user")
	response = httptest.NewRecorder()
	server.ServeHTTP(response, request)
	var loaded workspace.Context
	if err := json.Unmarshal(response.Body.Bytes(), &loaded); err != nil {
		t.Fatal(err)
	}
	canonical, _ := filepath.EvalSymlinks(root)
	if len(loaded.Roots) != 2 || loaded.Roots[0] != canonical {
		t.Fatalf("snapshot changed: %#v", loaded.Roots)
	}
	other, err := store.Save(ctx, "test-user", "", "other", []string{root})
	if err != nil {
		t.Fatal(err)
	}
	for _, body := range []string{
		`{"message":"continue","sessionId":"` + sid + `","projectId":"` + other.ID + `"}`,
		`{"message":"continue","projectId":"missing"}`,
	} {
		request = httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(body))
		setTestIdentity(request, "test-user")
		response = httptest.NewRecorder()
		server.ServeHTTP(response, request)
		if response.Code != 409 && response.Code != 404 {
			t.Fatalf("invalid project accepted: %d %s", response.Code, response.Body.String())
		}
	}
	request = httptest.NewRequest(http.MethodGet, "/api/chat/workspace?projectId="+p.ID, nil)
	setTestIdentity(request, "other-user")
	response = httptest.NewRecorder()
	server.ServeHTTP(response, request)
	if response.Code != 404 {
		t.Fatalf("project exposed to another user: %d", response.Code)
	}

	// Git status endpoint respects project ownership and works for non-repo roots.
	request = httptest.NewRequest(http.MethodGet, "/api/chat/workspace/git?projectId="+p.ID, nil)
	setTestIdentity(request, "test-user")
	response = httptest.NewRecorder()
	server.ServeHTTP(response, request)
	if response.Code != 200 {
		t.Fatalf("git status failed: %d %s", response.Code, response.Body.String())
	}

	// Delete project rejects other user and succeeds for owner.
	request = httptest.NewRequest(http.MethodDelete, "/api/chat/projects/"+other.ID, nil)
	setTestIdentity(request, "other-user")
	response = httptest.NewRecorder()
	server.ServeHTTP(response, request)
	if response.Code != 404 {
		t.Fatalf("other user deleted project: %d", response.Code)
	}

	request = httptest.NewRequest(http.MethodDelete, "/api/chat/projects/"+other.ID, nil)
	setTestIdentity(request, "test-user")
	response = httptest.NewRecorder()
	server.ServeHTTP(response, request)
	if response.Code != 200 {
		t.Fatalf("delete project failed: %d %s", response.Code, response.Body.String())
	}

	// Create project without explicit name derives folder basename automatically.
	autoDir := filepath.Join(t.TempDir(), "antigravity-demo")
	if err := os.MkdirAll(autoDir, 0o700); err != nil {
		t.Fatal(err)
	}
	payload, _ := json.Marshal(map[string]any{"roots": []string{autoDir}})
	request = httptest.NewRequest(http.MethodPost, "/api/chat/projects", strings.NewReader(string(payload)))
	setTestIdentity(request, "test-user")
	response = httptest.NewRecorder()
	server.ServeHTTP(response, request)
	if response.Code != 200 {
		t.Fatalf("create project without name failed: %d %s", response.Code, response.Body.String())
	}
	var created struct {
		Project workspace.Project `json:"project"`
	}
	if err := json.Unmarshal(response.Body.Bytes(), &created); err != nil {
		t.Fatal(err)
	}
	if created.Project.Name != "antigravity-demo" {
		t.Fatalf("derived project name = %q, want %q", created.Project.Name, "antigravity-demo")
	}
}

func TestNewSessionWorkspaceAvailableImmediatelyOnSessionSSEEvent(t *testing.T) {
	ctx := context.Background()
	db, err := sql.Open(sqlite.DriverName, filepath.Join(t.TempDir(), "projects_race.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = db.Close() }()
	store, err := workspace.NewStore(ctx, db, nil)
	if err != nil {
		t.Fatal(err)
	}
	root := t.TempDir()
	p, err := store.Save(ctx, "test-user", "", "project", []string{root})
	if err != nil {
		t.Fatal(err)
	}

	releaseAgent := make(chan struct{})
	slowAgent, err := agent.New(agent.Config{
		Name: "slow-race-agent",
		Run: func(ctx agent.InvocationContext) iter.Seq2[*session.Event, error] {
			return func(yield func(*session.Event, error) bool) {
				select {
				case <-releaseAgent:
				case <-ctx.Done():
					return
				}
				ev := session.NewEvent(ctx, ctx.InvocationID())
				ev.Author = "slow-race-agent"
				ev.Content = genai.NewContentFromText("done", genai.RoleModel)
				yield(ev, nil)
			}
		},
	})
	if err != nil {
		t.Fatal(err)
	}

	service := session.InMemoryService()
	adkRunner, err := runner.New(runner.Config{
		AppName: "tuka", Agent: slowAgent, SessionService: service, AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}

	srv, err := NewServer(Config{
		AppName: "tuka", AgentName: "slow-race-agent",
		Runner: adkRunner, Sessions: service, Projects: store, WorkspaceDir: root,
		InternalAPIKey: testInternalAPIKey,
	})
	if err != nil {
		t.Fatal(err)
	}

	ts := httptest.NewServer(srv)
	defer ts.Close()
	defer close(releaseAgent)

	req, err := http.NewRequestWithContext(ctx, http.MethodPost, ts.URL+"/api/chat/run_sse",
		strings.NewReader(`{"message":"hello","projectId":"`+p.ID+`"}`))
	if err != nil {
		t.Fatal(err)
	}
	setTestIdentity(req, "test-user")
	resp, err := ts.Client().Do(req)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = resp.Body.Close() }()
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("run_sse status = %d", resp.StatusCode)
	}

	scanner := bufio.NewScanner(resp.Body)
	var sessionEventJSON string
	for scanner.Scan() {
		line := scanner.Text()
		if line == "event: session" && scanner.Scan() {
			sessionEventJSON = strings.TrimPrefix(scanner.Text(), "data: ")
			break
		}
	}
	if sessionEventJSON == "" {
		t.Fatal("did not receive session SSE event")
	}
	var sessionPayload struct {
		SessionID string `json:"sessionId"`
	}
	if err := json.Unmarshal([]byte(sessionEventJSON), &sessionPayload); err != nil || sessionPayload.SessionID == "" {
		t.Fatalf("invalid session event payload: %q (%v)", sessionEventJSON, err)
	}

	// While the agent is still blocked, workspace lookup for the newly created
	// sessionId must already succeed with 200 OK instead of 404.
	wsReq, err := http.NewRequestWithContext(ctx, http.MethodGet,
		ts.URL+"/api/chat/workspace?sessionId="+sessionPayload.SessionID+"&projectId="+p.ID, nil)
	if err != nil {
		t.Fatal(err)
	}
	setTestIdentity(wsReq, "test-user")
	wsResp, err := ts.Client().Do(wsReq)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = wsResp.Body.Close() }()
	if wsResp.StatusCode != http.StatusOK {
		t.Fatalf("workspace lookup immediately after session SSE event returned %d, want 200", wsResp.StatusCode)
	}
}
