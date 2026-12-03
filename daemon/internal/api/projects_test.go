package api

import (
	"context"
	"database/sql"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/workspace"
	"github.com/glebarez/sqlite"
	"google.golang.org/adk/v2/session"
)

func TestProjectRunSnapshotAndOwnership(t *testing.T) {
	ctx := context.Background()
	db, err := sql.Open(sqlite.DriverName, filepath.Join(t.TempDir(), "projects.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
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
	request := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(`{"message":"implement","projectId":"`+p.ID+`"}`))
	setTestIdentity(request, "test-user")
	response := httptest.NewRecorder()
	server.ServeHTTP(response, request)
	if response.Code != 200 {
		t.Fatalf("run: %d %s", response.Code, response.Body.String())
	}
	list, err := sessions.List(ctx, &session.ListRequest{AppName: "tuke", UserID: "test-user"})
	if err != nil || len(list.Sessions) != 1 {
		t.Fatalf("sessions: %v %v", list, err)
	}
	sid := list.Sessions[0].ID()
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
}
