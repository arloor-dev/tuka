package usermemory

import (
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
	state.Jobs["queued"] = job{CreatedAt: expired.Add(-time.Second)}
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
	delete(state.Jobs, "queued")
	if !pruneState(&state, now) || state.Completed["queued"] || state.DeletedSessions["old"] ||
		len(state.ManualWrites) != 1024 || len(state.Deleted) != 1024 || len(state.DeletedSessions) != 1024 {
		t.Fatal("unused barriers or completed history were not pruned")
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
	defer s.Close()
	u, _ = s.user("alice")
	for i, name := range files {
		after, err := u.root.Stat(name)
		if err != nil || !os.SameFile(before[i], after) {
			t.Fatalf("unchanged %s rewritten at startup: %v", name, err)
		}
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
