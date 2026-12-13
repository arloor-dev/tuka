package usermemory

import (
	"context"
	"encoding/json"
	"fmt"
	"os"
	"testing"
	"time"
)

func TestPruneStatePreservesQueuedEvidenceBarriers(t *testing.T) {
	now := time.Now().UTC()
	expired := now.Add(-31 * 24 * time.Hour)
	var state userState
	if err := json.Unmarshal([]byte(`{"completed":{"legacy":true},"deletedSessions":{"legacy":true}}`), &state); err != nil {
		t.Fatal(err)
	}
	state.initMaps()
	state.Jobs["queued"] = job{SessionID: "queued-session", CreatedAt: expired.Add(-time.Second)}
	state.SessionLastActivity["queued-session"] = expired
	state.SessionLastActivity["expired-session"] = expired
	state.Completed["queued"], state.CompletedAt["queued"] = true, expired
	state.Completed["expired"], state.CompletedAt["expired"] = true, expired
	state.ManualWrites["notes/work.md"] = expired
	state.Deleted["notes/deleted.md"] = expired
	state.DeletedSessions["old"], state.DeletedSessionAt["old"] = true, expired
	for i := range 2100 {
		id := fmt.Sprintf("id-%04d", i)
		at := now.Add(time.Duration(i-1) * time.Second)
		state.Completed[id], state.CompletedAt[id] = true, at
		state.Deleted[id], state.ManualWrites[id] = at, at
		state.DeletedSessions[id], state.DeletedSessionAt[id] = true, at
		state.SessionLastActivity[id] = at
		state.RecentDeleted = append(state.RecentDeleted, deletedNote{Path: id, DeletedAt: at})
		state.FailedJobs = append(state.FailedJobs, failedJob{InvocationID: id, FailedAt: at})
	}
	if !pruneState(&state, now) {
		t.Fatal("expected state migration and pruning")
	}
	if len(state.Completed) != 2048 || len(state.CompletedAt) != 2048 || !state.Completed["queued"] || state.Completed["expired"] {
		t.Fatalf("completion retention incorrect: %d %d", len(state.Completed), len(state.CompletedAt))
	}
	if len(state.ManualWrites) != 2101 || len(state.Deleted) != 2101 || !state.DeletedSessions["old"] {
		t.Fatal("pruned a barrier with older queued evidence")
	}
	if len(state.RecentDeleted) != 64 || len(state.FailedJobs) != 64 || !state.DeletedSessionAt["legacy"].Equal(now) {
		t.Fatal("recent history bounds or migration missing")
	}
	if len(state.SessionLastActivity) != 1024 || !state.SessionLastActivity["queued-session"].Equal(expired) || !state.SessionLastActivity["expired-session"].IsZero() {
		t.Fatal("session activity pruning did not preserve the queued session")
	}
	delete(state.Jobs, "queued")
	if !pruneState(&state, now) || state.Completed["queued"] || state.DeletedSessions["old"] ||
		len(state.ManualWrites) != 1024 || len(state.Deleted) != 1024 || len(state.DeletedSessions) != 1024 || !state.SessionLastActivity["queued-session"].IsZero() {
		t.Fatal("unused barriers or completed history were not pruned")
	}
}

func TestLegacySessionActivityFallback(t *testing.T) {
	var state userState
	if err := json.Unmarshal([]byte(`{
		"lastActivity":"2026-01-01T01:00:00Z",
		"jobs":{
			"old":{"sessionId":"chat","createdAt":"2026-01-01T00:30:00Z","ready":true},
			"new":{"sessionId":"chat","createdAt":"2026-01-01T00:45:00Z","ready":true},
			"other":{"sessionId":"other","createdAt":"2026-01-01T00:55:00Z","ready":true}
		}
	}`), &state); err != nil {
		t.Fatal(err)
	}
	last := state.LastActivity
	if got := sessionLastActivity(state, "chat"); !got.Equal(last) || len(selectEligibleJobs(state, nil, last.Add(30*time.Second), time.Minute)) != 0 {
		t.Fatalf("legacy idle check did not use lastActivity: %v", got)
	}
	withoutGlobal := state
	withoutGlobal.LastActivity = time.Time{}
	if got := sessionLastActivity(withoutGlobal, "chat"); !got.Equal(state.Jobs["new"].CreatedAt) {
		t.Fatalf("expected the newest queued turn in chat, got %v", got)
	}
	withoutGlobal.initMaps()
	if got := withoutGlobal.SessionLastActivity["chat"]; !got.Equal(state.Jobs["new"].CreatedAt) {
		t.Fatalf("initialization did not preserve the newest queued turn: %v", got)
	}
	state.initMaps()
	state.LastActivity = last.Add(time.Hour)
	if got := sessionLastActivity(state, "chat"); !got.Equal(last) || len(selectEligibleJobs(state, nil, last.Add(time.Hour), time.Minute)) != 3 {
		t.Fatalf("another session's new activity displaced legacy queue activity: %v", got)
	}
}

func TestStartupKeepsUnchangedMemoryFilesAndClosePersistsFastState(t *testing.T) {
	s, _ := newFixture(t, &extractionModel{})
	u, _ := queueEvidence(t, s, "chat", "turn", "可持久化的证据")
	if err := u.saveFast(); err != nil || !u.dirty {
		t.Fatalf("fast write error=%v dirty=%v", err, u.dirty)
	}
	if err := s.Close(); err != nil || u.dirty {
		t.Fatalf("close error=%v dirty=%v", err, u.dirty)
	}
	s, err := New(s.cfg)
	if err != nil {
		t.Fatal(err)
	}
	u, err = s.user("alice")
	if err != nil || !u.state.Jobs["turn"].Ready {
		t.Fatalf("reloaded queue not ready: %v", err)
	}
	files := []string{"MEMORY.md", ".state/state.json"}
	before := make([]os.FileInfo, len(files))
	for i, name := range files {
		before[i], err = u.root.Stat(name)
		if err != nil {
			t.Fatal(err)
		}
	}
	if err := s.Close(); err != nil {
		t.Fatal(err)
	}
	s, err = New(s.cfg)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = s.Close() }()
	u, _ = s.user("alice")
	for i, name := range files {
		after, err := u.root.Stat(name)
		if err != nil || !os.SameFile(before[i], after) {
			t.Fatalf("unchanged %s rewritten at startup: %v", name, err)
		}
	}
}

func TestStartupDoesNotRewriteLegacyStateWithoutQueuedJobs(t *testing.T) {
	s, _ := newFixture(t, &extractionModel{})
	u, err := s.user("alice")
	if err != nil {
		t.Fatal(err)
	}
	const statePath = ".state/state.json"
	if err := u.root.WriteFile(statePath, []byte(`{"userId":"alice","jobs":{},"lastActivity":"2026-01-01T01:00:00Z"}`), 0o600); err != nil {
		t.Fatal(err)
	}
	before, err := u.root.Stat(statePath)
	if err != nil {
		t.Fatal(err)
	}
	if err := s.Close(); err != nil {
		t.Fatal(err)
	}
	reopened, err := New(s.cfg)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = reopened.Close() }()
	u, err = reopened.user("alice")
	if err != nil {
		t.Fatal(err)
	}
	after, err := u.root.Stat(statePath)
	if err != nil || !os.SameFile(before, after) || u.state.SessionLastActivity == nil {
		t.Fatalf("legacy state did not initialize without a rewrite: %v", err)
	}
}

func TestStartupAndNotesIgnoreOSMetadataFiles(t *testing.T) {
	s, _ := newFixture(t, &extractionModel{})
	ctx := context.Background()
	if _, err := s.Write(ctx, "alice", "notes/coffee.md", coffeeNote, "", nil); err != nil {
		t.Fatal(err)
	}
	appDir := hash(s.cfg.AppName)
	for _, rel := range []string{
		appDir + "/.DS_Store",
		appDir + "/._metadata",
		appDir + "/Thumbs.db",
	} {
		if err := s.root.WriteFile(rel, []byte("meta"), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	u, err := s.user("alice")
	if err != nil {
		t.Fatal(err)
	}
	for _, rel := range []string{
		"notes/.DS_Store",
		"notes/._coffee.md",
		"notes/desktop.ini",
	} {
		if err := u.root.WriteFile(rel, []byte("meta"), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	if err := s.Close(); err != nil {
		t.Fatal(err)
	}

	reopened, err := New(s.cfg)
	if err != nil {
		t.Fatalf("startup failed with OS metadata files present: %v", err)
	}
	defer func() { _ = reopened.Close() }()

	notes, err := reopened.List(ctx, "alice")
	if err != nil {
		t.Fatalf("List failed with OS metadata files present: %v", err)
	}
	if len(notes) != 1 || notes[0].Path != "notes/coffee.md" {
		t.Fatalf("expected 1 note (notes/coffee.md), got %+v", notes)
	}
}

func TestChineseRankingAndExistingBudget(t *testing.T) {
	notes := []Note{
		{Path: "notes/rare.md", Name: "咖啡", Body: "用户偏好", Scope: "global"},
		{Path: "notes/irrelevant.md", Name: "我的这个可以", Body: "请问可以帮我给我一下谢谢", Scope: "other"},
	}
	for i := range 9 {
		notes = append(notes, Note{
			Path: fmt.Sprintf("notes/filler-%d.md", i), Name: "填充", Category: "preference", Scope: "global",
			UpdatedAt: time.Unix(int64(i), 0), Body: "用户偏好",
		})
	}
	got := ranked(notes, "请给我推荐咖啡")
	if len(got) == 0 || got[0].Path != notes[0].Path || containsNote(got, notes[1].Path) {
		t.Fatalf("poor lexical ranking: %+v", got)
	}
	all, selected := selectExistingNotes(notes, "咖啡", nil, existingNoteBudget)
	if len(all) != len(notes) || !selected[notes[0].Path] {
		t.Fatal("available budget left cold notes out")
	}
	priorityBudget := 0
	for _, note := range notes[:2] {
		data, _ := json.Marshal(extractionFile(note))
		priorityBudget += len(data) + 1
	}
	files, selected := selectExistingNotes(notes, "咖啡", map[string]bool{notes[1].Path: true}, priorityBudget)
	if len(files) != 2 || files[0].Path != notes[1].Path || files[1].Path != notes[0].Path || !selected[notes[1].Path] {
		t.Fatalf("forced and relevant notes must win, then sort by path: %+v", files)
	}
}

func containsNote(notes []Note, path string) bool {
	for _, n := range notes {
		if n.Path == path {
			return true
		}
	}
	return false
}
