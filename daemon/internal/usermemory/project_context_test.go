package usermemory

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"reflect"
	"strings"
	"testing"
	"unicode/utf8"

	"github.com/arloor/tuka/daemon/internal/workspace"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

func TestExtractionIncludesOnlyContributingBoundSessions(t *testing.T) {
	m := &extractionModel{}
	s, _ := newFixture(t, m)
	sessions := &countingSessions{Service: s.cfg.Sessions}
	s.cfg.Sessions = sessions
	lookups := make(map[string]int)
	s.cfg.ProjectName = func(_ context.Context, userID, projectID string) (string, error) {
		if userID != "alice" {
			t.Fatalf("unexpected user in lookup: %q", userID)
		}
		lookups[projectID]++
		if projectID == "p1" {
			return "  Northstar  ", nil
		}
		return "", sql.ErrNoRows
	}
	var jobs []job
	for _, setup := range []struct {
		id, projectID string
		roots         []string
		messages      []string
	}{
		{"z-bound", "  p1  ", []string{"/private/clients/backend/", "/private/another/backend", `C:\private\frontend`}, []string{"本地默认启用详细日志", strings.Repeat("长期安排 ", 1100)}},
		{"unbound", "", []string{"/private/alice/tuka-workspace"}, []string{"我习惯使用简体中文"}},
		{"a-deleted", "missing", []string{"/private/clients/legacy"}, []string{"测试默认串行运行"}},
		{"empty", "empty-project", []string{"/private/clients/ignored"}, []string{"  "}},
	} {
		created, err := sessions.Create(t.Context(), &session.CreateRequest{AppName: s.cfg.AppName, UserID: "alice", SessionID: setup.id,
			State: map[string]any{workspace.ProjectKey: setup.projectID, workspace.RootsKey: setup.roots}})
		if err != nil {
			t.Fatal(err)
		}
		for i, message := range setup.messages {
			invocationID := fmt.Sprintf("%s-%d", setup.id, i)
			e := session.NewEvent(t.Context(), invocationID)
			e.Author = "user"
			e.Content = genai.NewContentFromText(message, genai.RoleUser)
			if err := sessions.AppendEvent(t.Context(), created.Session, e); err != nil {
				t.Fatal(err)
			}
			jobs = append(jobs, job{SessionID: setup.id, InvocationID: invocationID, CreatedAt: e.Timestamp})
		}
	}
	// Paths put unrelated files first in the fallback order. They would fill the
	// existing-note budget before the scoped files if metadata did not rank them.
	var notes []Note
	for i := range 4 {
		notes = append(notes, Note{Path: fmt.Sprintf("notes/decoy-%d.md", i), Name: "Unrelated", Scope: "global", Body: strings.Repeat("x", 32_000)})
	}
	for _, scope := range []string{"Northstar", "frontend"} {
		notes = append(notes, Note{Path: "notes/scoped-" + strings.ToLower(scope) + ".md", Name: "Settings", Scope: scope, Body: strings.Repeat("y", 10_000)})
	}
	_, evidence, err := s.extract(t.Context(), userState{UserID: "alice"}, notes, jobs)
	if err != nil || len(evidence.sourceTimes) != 4 || len(m.requests) != 1 {
		t.Fatalf("unexpected extraction evidence: sources=%d calls=%d err=%v", len(evidence.sourceTimes), len(m.requests), err)
	}
	if reads := sessions.reads.Load(); reads != 4 {
		t.Fatalf("session reads = %d, want one read per session (4 for 5 turns)", reads)
	}
	if want := map[string]int{"p1": 1, "missing": 1}; !reflect.DeepEqual(lookups, want) {
		t.Fatalf("project lookups = %v, want %v", lookups, want)
	}
	prompt := promptFromRequest(t, m.requests[0])
	want := []extractionSessionContext{
		{SessionID: "a-deleted", Project: "legacy"},
		{SessionID: "z-bound", Project: "Northstar", Workspaces: []string{"backend", "frontend"}},
	}
	if !reflect.DeepEqual(prompt.Sessions, want) {
		t.Fatalf("session context = %+v, want %+v", prompt.Sessions, want)
	}
	var scoped []string
	for _, file := range prompt.Existing {
		if strings.HasPrefix(file.Path, "notes/scoped-") {
			scoped = append(scoped, file.Path)
		}
	}
	if want := []string{"notes/scoped-frontend.md", "notes/scoped-northstar.md"}; !reflect.DeepEqual(scoped, want) {
		t.Fatalf("metadata did not prioritize existing scoped notes: got %v, want %v", scoped, want)
	}
}

func TestExtractionOmitsDefaultWorkspaceForUnboundSession(t *testing.T) {
	m := &extractionModel{}
	s, _ := newFixture(t, m)
	ctx := t.Context()
	created, err := s.cfg.Sessions.Create(ctx, &session.CreateRequest{AppName: s.cfg.AppName, UserID: "alice", SessionID: "unbound",
		State: map[string]any{workspace.RootsKey: []string{"/private/alice/tuka-workspace"}}})
	if err != nil {
		t.Fatal(err)
	}
	e := session.NewEvent(ctx, "turn")
	e.Author, e.Content = "user", genai.NewContentFromText("我习惯使用简体中文", genai.RoleUser)
	if err := s.cfg.Sessions.AppendEvent(ctx, created.Session, e); err != nil {
		t.Fatal(err)
	}
	_, _, err = s.extract(ctx, userState{UserID: "alice"}, nil, []job{{SessionID: "unbound", InvocationID: "turn"}})
	if err != nil || len(m.requests) != 1 {
		t.Fatalf("extract unbound session: calls=%d err=%v", len(m.requests), err)
	}
	prompt := promptFromRequest(t, m.requests[0])
	if raw := plainText(m.requests[0].Contents[0]); len(prompt.Sessions) != 0 || strings.Contains(raw, `"sessions"`) || strings.Contains(raw, "tuka-workspace") {
		t.Fatalf("unbound session disclosed workspace context: %s", raw)
	}
}

func TestExtractionBoundsProjectMetadata(t *testing.T) {
	m := &extractionModel{}
	s, _ := newFixture(t, m)
	ctx := t.Context()
	longName := strings.Repeat("项目", 70)
	longDir := strings.Repeat("库", 30)
	roots := []string{"", ".", "/", `\`, "/private/" + longDir}
	for i := range 12 {
		roots = append(roots, fmt.Sprintf("/private/workspace-%d", i))
	}
	created, err := s.cfg.Sessions.Create(ctx, &session.CreateRequest{AppName: s.cfg.AppName, UserID: "alice", SessionID: "bound",
		State: map[string]any{workspace.ProjectKey: "p1", workspace.RootsKey: roots}})
	if err != nil {
		t.Fatal(err)
	}
	meta, ok, err := s.sessionContext(ctx, "alice", created.Session)
	if err != nil || !ok || meta.Project != strings.Repeat("库", 26) || len(meta.Workspaces) != 8 || meta.Workspaces[7] != "workspace-6" {
		t.Fatalf("invalid bounded fallback context: %+v ok=%v err=%v", meta, ok, err)
	}
	s.cfg.ProjectName = func(context.Context, string, string) (string, error) { return longName, nil }
	e := session.NewEvent(ctx, "turn")
	e.Author, e.Content = "user", genai.NewContentFromText("这里默认启用增量编译", genai.RoleUser)
	if err := s.cfg.Sessions.AppendEvent(ctx, created.Session, e); err != nil {
		t.Fatal(err)
	}
	state := userState{UserID: "alice", RecentDeleted: []deletedNote{{Name: strings.Repeat("<", 100_000)}}}
	if _, _, err := s.extract(ctx, state, nil, []job{{SessionID: "bound", InvocationID: "turn"}}); err != nil {
		t.Fatal(err)
	}
	prompt := promptFromRequest(t, m.requests[0])
	want := []extractionSessionContext{{SessionID: "bound", Project: strings.Repeat("项目", 20)}}
	if !reflect.DeepEqual(prompt.Sessions, want) {
		t.Fatalf("compacted session context = %+v, want %+v", prompt.Sessions, want)
	}
	if raw := plainText(m.requests[0].Contents[0]); len(raw) > maxPromptBytes || !utf8.ValidString(raw) {
		t.Fatalf("invalid compacted prompt of %d bytes", len(raw))
	}
	lookupCtx, cancel := context.WithCancel(ctx)
	defer cancel()
	s.cfg.ProjectName = func(context.Context, string, string) (string, error) {
		cancel()
		return "", sql.ErrNoRows
	}
	if _, _, err := s.sessionContext(lookupCtx, "alice", created.Session); !errors.Is(err, context.Canceled) {
		t.Fatalf("project lookup lost context cancellation: %v", err)
	}
}
