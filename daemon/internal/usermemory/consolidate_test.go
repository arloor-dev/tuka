package usermemory

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"sync"
	"testing"
	"time"

	"google.golang.org/adk/v2/model"
)

func makeTestNote(name, summary, category, scope, body string) string {
	return fmt.Sprintf("---\nname: %s\nsummary: %s\ncategory: %s\nscope: %s\n---\n\n%s\n", name, summary, category, scope, body)
}

func TestShouldAutoConsolidateGates(t *testing.T) {
	base := time.Date(2026, 12, 14, 12, 0, 0, 0, time.UTC)
	idleAfter := 30 * time.Minute

	readyState := userState{
		LastActivity: base.Add(-time.Hour),
		Consolidation: consolidationState{
			LastRunAt:         base.Add(-25 * time.Hour),
			MutationsSinceRun: consolidationMinMutations,
		},
	}

	if !shouldAutoConsolidate(readyState, nil, consolidationMinNotes, base, idleAfter) {
		t.Fatal("expected normal gate to pass")
	}
	if shouldAutoConsolidate(readyState, map[string]string{"inv": "s1"}, consolidationMinNotes, base, idleAfter) {
		t.Fatal("active session must block auto consolidation")
	}
	withJobs := readyState
	withJobs.Jobs = map[string]job{"j1": {InvocationID: "j1", SessionID: "s1", Ready: true}}
	if shouldAutoConsolidate(withJobs, nil, consolidationMinNotes, base, idleAfter) {
		t.Fatal("pending extraction jobs must block auto consolidation")
	}
	if shouldAutoConsolidate(readyState, nil, consolidationMinNotes-1, base, idleAfter) {
		t.Fatal("below min note count must not trigger")
	}
	notIdle := readyState
	notIdle.LastActivity = base.Add(-10 * time.Minute)
	if shouldAutoConsolidate(notIdle, nil, consolidationMinNotes, base, idleAfter) {
		t.Fatal("recent activity must wait for idleAfter")
	}
	tooSoon := readyState
	tooSoon.Consolidation.LastRunAt = base.Add(-12 * time.Hour)
	if shouldAutoConsolidate(tooSoon, nil, consolidationMinNotes, base, idleAfter) {
		t.Fatal("interval < 24h must not trigger normal gate")
	}
	fewMutations := readyState
	fewMutations.Consolidation.MutationsSinceRun = consolidationMinMutations - 1
	if shouldAutoConsolidate(fewMutations, nil, consolidationMinNotes, base, idleAfter) {
		t.Fatal("mutations < 5 must not trigger normal gate")
	}
	backedOff := readyState
	backedOff.Consolidation.LastAutoAttemptAt = base.Add(-time.Hour)
	if shouldAutoConsolidate(backedOff, nil, consolidationMinNotes, base, idleAfter) {
		t.Fatal("recent auto attempt within retry backoff must block")
	}

	// High-water pressure gate bypasses 24h/mutation gate when >= 160 notes and >= 6h since attempt.
	pressure := userState{
		LastActivity: base.Add(-time.Hour),
		Consolidation: consolidationState{
			LastRunAt:         base.Add(-8 * time.Hour),
			LastAutoAttemptAt: base.Add(-7 * time.Hour),
			MutationsSinceRun: 0,
		},
	}
	if !shouldAutoConsolidate(pressure, nil, consolidationHighWaterNotes, base, idleAfter) {
		t.Fatal("high-water pressure gate should trigger at >=160 notes after 6h")
	}
	pressureRecent := pressure
	pressureRecent.Consolidation.LastAutoAttemptAt = base.Add(-3 * time.Hour)
	if shouldAutoConsolidate(pressureRecent, nil, consolidationHighWaterNotes, base, idleAfter) {
		t.Fatal("high-water pressure gate must wait 6h between attempts")
	}
}

func TestConsolidationMergePruneAndRollback(t *testing.T) {
	now := time.Date(2026, 12, 14, 12, 0, 0, 0, time.UTC)
	var stepCalls int
	var mu sync.Mutex
	var capturedRevs map[string]string

	m := scriptedMemoryModel(func(req *model.LLMRequest) (string, error) {
		mu.Lock()
		defer mu.Unlock()
		stepCalls++
		sys := plainText(req.Config.SystemInstruction)
		if strings.Contains(sys, "consolidation planner") {
			var planPrompt consolidationPlanPrompt
			if err := json.Unmarshal([]byte(plainText(req.Contents[0])), &planPrompt); err != nil {
				return "", err
			}
			if planPrompt.Today != "2026-12-14" || len(planPrompt.Catalog) != 4 {
				return "", fmt.Errorf("unexpected plan prompt: today=%s count=%d", planPrompt.Today, len(planPrompt.Catalog))
			}
			return `{
				"tasks": [
					{"kind": "merge", "paths": ["notes/tuka-github.md", "notes/tuka-release.md"], "reason": "合并同项目发版与构建规范，统一为本机发布流程"},
					{"kind": "prune", "paths": ["notes/tuka-regression-tmp.md"], "reason": "一次性回归测试任务记录，无长期偏好"}
				]
			}`, nil
		}
		var taskPrompt consolidationTaskPrompt
		if err := json.Unmarshal([]byte(plainText(req.Contents[0])), &taskPrompt); err != nil {
			return "", err
		}
		switch taskPrompt.Kind {
		case "merge":
			if len(taskPrompt.Notes) != 2 {
				return "", fmt.Errorf("expected 2 notes in merge task, got %d", len(taskPrompt.Notes))
			}
			mergedContent := makeTestNote(
				"Tuka 发版与签名规范",
				"三端共用 SemVer，macOS 与 Windows 均本机打包发布，签名证书存本机钥匙串。",
				"project",
				"tuka",
				"三端共用 desktop/Cargo.toml SemVer。macOS 通过本机 npm run release:macos 打包签名，已禁用 GitHub Actions macOS 工作流；日常签名使用本机钥匙串。",
			)
			resp := consolidationTaskResult{
				Writes: []consolidationWrite{{
					Path:     "notes/tuka-release.md",
					Content:  mergedContent,
					Expected: capturedRevs["notes/tuka-release.md"],
					MergeFrom: []mergeSource{{
						Path:     "notes/tuka-github.md",
						Expected: capturedRevs["notes/tuka-github.md"],
					}},
				}},
				Summary: "合并 Tuka 发版与签名笔记并移除旧 Actions 流程",
			}
			b, _ := json.Marshal(resp)
			return string(b), nil
		case "prune":
			resp := consolidationTaskResult{
				Archives: []consolidationArchive{{
					Path:     "notes/tuka-regression-tmp.md",
					Expected: capturedRevs["notes/tuka-regression-tmp.md"],
					Reason:   "一次性回归测试任务，已完成",
				}},
				Summary: "归档一次性回归测试记录",
			}
			b, _ := json.Marshal(resp)
			return string(b), nil
		default:
			return `{"writes":[],"archives":[],"summary":""}`, nil
		}
	})

	s, _ := newFixture(t, m)
	s.now = func() time.Time { return now }

	n1, err := s.Write(t.Context(), "alice", "notes/tuka-github.md",
		makeTestNote("Tuka GitHub 与 Runner", "本机 Runner 跑 macOS Actions。", "project", "tuka", "使用 GitHub Actions self-hosted runner。"),
		"", []Source{{SessionID: "s1", EventID: "e1"}})
	if err != nil {
		t.Fatal(err)
	}
	n2, err := s.Write(t.Context(), "alice", "notes/tuka-release.md",
		makeTestNote("Tuka 发版与 SemVer", "三端共用 SemVer，本机发布。", "project", "tuka", "macOS 改用本机 npm run release:macos 发布。"),
		"", []Source{{SessionID: "s2", EventID: "e2"}})
	if err != nil {
		t.Fatal(err)
	}
	n3, err := s.Write(t.Context(), "alice", "notes/tuka-regression-tmp.md",
		makeTestNote("Tuka 压缩回归测试", "补充某次上下文压缩回归测试。", "project", "tuka", "昨天跑通了压缩回归测试。"),
		"", []Source{{SessionID: "s3", EventID: "e3"}})
	if err != nil {
		t.Fatal(err)
	}
	n4, err := s.Write(t.Context(), "alice", "notes/coffee.md",
		makeTestNote("咖啡偏好", "用户偏好手冲浅烘咖啡。", "preference", "global", "偏好浅烘手冲。"),
		"", []Source{{SessionID: "s4", EventID: "e4"}})
	if err != nil {
		t.Fatal(err)
	}
	capturedRevs = map[string]string{
		n1.Path: n1.Revision,
		n2.Path: n2.Revision,
		n3.Path: n3.Revision,
		n4.Path: n4.Revision,
	}

	u, err := s.user("alice")
	if err != nil {
		t.Fatal(err)
	}
	run, err := s.runConsolidation(t.Context(), u, newConsolidationRunID(now), "manual", 0)
	if err != nil {
		t.Fatalf("runConsolidation failed: %v", err)
	}
	if run.Status != "completed" || !run.CanRollback {
		t.Fatalf("unexpected run status: %+v", run)
	}
	if run.Stats.MergedGroups != 1 || run.Stats.MergedSources != 1 || run.Stats.PrunedNotes != 1 || run.Stats.TotalBefore != 4 || run.Stats.TotalAfter != 2 {
		t.Fatalf("unexpected stats: %+v", run.Stats)
	}

	notesAfter, err := s.List(t.Context(), "alice")
	if err != nil {
		t.Fatal(err)
	}
	if len(notesAfter) != 2 {
		t.Fatalf("expected 2 notes after consolidation, got %d", len(notesAfter))
	}
	// Verify merged note inherited sources from both notes.
	var merged Note
	for _, n := range notesAfter {
		if n.Path == "notes/tuka-release.md" {
			merged = n
		}
	}
	if len(merged.Sources) != 2 {
		t.Fatalf("expected merged note to inherit 2 sources, got %+v", merged.Sources)
	}
	// Verify pruned note has tombstone recorded.
	u.mu.Lock()
	_, hasTombstone := u.state.Deleted["notes/tuka-regression-tmp.md"]
	u.mu.Unlock()
	if !hasTombstone {
		t.Fatal("pruned note must record Deleted tombstone")
	}

	// Editing the merged note after consolidation should make non-forced rollback return ErrConflict.
	_, err = s.Write(t.Context(), "alice", "notes/tuka-release.md",
		makeTestNote("Tuka 发版与签名规范", "手动微调摘要。", "project", "tuka", "手动追加一行。"),
		merged.Revision, merged.Sources)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := s.RollbackConsolidation(t.Context(), "alice", run.ID, false); !errors.Is(err, ErrConflict) {
		t.Fatalf("expected ErrConflict on rollback after manual edit, got %v", err)
	}

	// Forced rollback restores all 4 notes and clears pruned tombstone.
	rolled, err := s.RollbackConsolidation(t.Context(), "alice", run.ID, true)
	if err != nil {
		t.Fatalf("forced rollback failed: %v", err)
	}
	if rolled.Status != "rolled_back" || rolled.CanRollback {
		t.Fatalf("unexpected rolled back run: %+v", rolled)
	}
	notesRestored, err := s.List(t.Context(), "alice")
	if err != nil {
		t.Fatal(err)
	}
	if len(notesRestored) != 4 {
		t.Fatalf("expected 4 notes after rollback, got %d", len(notesRestored))
	}
	u.mu.Lock()
	_, tombstoneStillThere := u.state.Deleted["notes/tuka-regression-tmp.md"]
	u.mu.Unlock()
	if tombstoneStillThere {
		t.Fatal("rollback must clear tombstone added by the rolled-back consolidation")
	}
	// Second rollback must be rejected.
	if _, err := s.RollbackConsolidation(t.Context(), "alice", run.ID, true); !errors.Is(err, ErrInvalid) {
		t.Fatalf("second rollback should fail with ErrInvalid, got %v", err)
	}
}

func TestAutoConsolidationGuardsManualGraceAndConflicts(t *testing.T) {
	now := time.Date(2026, 12, 14, 12, 0, 0, 0, time.UTC)
	var s *Service
	var revs map[string]string
	var editDuringTask sync.Once

	m := scriptedMemoryModel(func(req *model.LLMRequest) (string, error) {
		sys := plainText(req.Config.SystemInstruction)
		if strings.Contains(sys, "consolidation planner") {
			// Intentionally return overlapping path and a manualGrace prune attempt.
			return `{
				"tasks": [
					{"kind": "prune", "paths": ["notes/n0.md"], "reason": "尝试归档刚手动编辑的笔记"},
					{"kind": "refine", "paths": ["notes/n1.md"], "reason": "精简 n1"},
					{"kind": "refine", "paths": ["notes/n1.md", "notes/n2.md"], "reason": "重叠路径 n1 应被去重，只保留 n2"}
				]
			}`, nil
		}
		var taskPrompt consolidationTaskPrompt
		if err := json.Unmarshal([]byte(plainText(req.Contents[0])), &taskPrompt); err != nil {
			return "", err
		}
		if len(taskPrompt.Notes) == 1 && taskPrompt.Notes[0].Path == "notes/n1.md" {
			// Simulate concurrent manual edit on n1 while LLM is executing.
			editDuringTask.Do(func() {
				_, _ = s.Write(context.Background(), "alice", "notes/n1.md",
					makeTestNote("并发修改", "用户刚改了 n1。", "fact", "global", "最新用户正文。"),
					revs["notes/n1.md"], nil)
			})
			resp := consolidationTaskResult{
				Writes: []consolidationWrite{{
					Path:     "notes/n1.md",
					Content:  makeTestNote("精简 n1", "旧版本精简。", "fact", "global", "精简后正文。"),
					Expected: revs["notes/n1.md"],
				}},
				Summary: "精简 n1",
			}
			b, _ := json.Marshal(resp)
			return string(b), nil
		}
		if len(taskPrompt.Notes) == 1 && taskPrompt.Notes[0].Path == "notes/n2.md" {
			resp := consolidationTaskResult{
				Writes: []consolidationWrite{{
					Path:     "notes/n2.md",
					Content:  makeTestNote("精简 n2", "规范化 n2 摘要。", "fact", "global", "规范化 n2 正文。"),
					Expected: revs["notes/n2.md"],
				}},
				Summary: "精简 n2",
			}
			b, _ := json.Marshal(resp)
			return string(b), nil
		}
		return `{"writes":[],"archives":[],"summary":""}`, nil
	})

	s, _ = newFixture(t, m)
	s.now = func() time.Time { return now }
	revs = map[string]string{}

	for i := range consolidationMinNotes {
		p := fmt.Sprintf("notes/n%d.md", i)
		n, err := s.Write(t.Context(), "alice", p,
			makeTestNote(fmt.Sprintf("主题 %d", i), fmt.Sprintf("摘要 %d", i), "fact", "global", fmt.Sprintf("正文 %d", i)),
			"", nil)
		if err != nil {
			t.Fatal(err)
		}
		revs[p] = n.Revision
	}

	u, err := s.user("alice")
	if err != nil {
		t.Fatal(err)
	}
	u.mu.Lock()
	u.state.LastActivity = now.Add(-2 * time.Hour)
	u.state.Consolidation.LastRunAt = now.Add(-48 * time.Hour)
	u.state.Consolidation.MutationsSinceRun = 10
	// n0 stays within manual grace (now); age others past 24h.
	u.state.ManualWrites["notes/n0.md"] = now.Add(-1 * time.Hour)
	for i := 1; i < consolidationMinNotes; i++ {
		u.state.ManualWrites[fmt.Sprintf("notes/n%d.md", i)] = now.Add(-48 * time.Hour)
	}
	u.mu.Unlock()

	run, err := s.runConsolidation(t.Context(), u, newConsolidationRunID(now), "auto", 30*time.Minute)
	if err != nil {
		t.Fatalf("auto consolidation failed: %v", err)
	}
	if run.Status != "completed" {
		t.Fatalf("expected completed run, got %+v", run)
	}
	// n0 must NOT have been pruned (manualGrace), n1 skipped due to concurrent edit conflict, n2 refined!
	if run.Stats.PrunedNotes != 0 || run.Stats.RefinedNotes != 1 || run.Stats.SkippedConflicts != 1 {
		t.Fatalf("unexpected stats: %+v", run.Stats)
	}
	n0File, err := s.Read(t.Context(), "alice", "notes/n0.md", 0, 0)
	if err != nil || !strings.Contains(n0File.Content, "主题 0") {
		t.Fatalf("n0 must be preserved by manual grace: err=%v", err)
	}
	n1File, err := s.Read(t.Context(), "alice", "notes/n1.md", 0, 0)
	if err != nil || !strings.Contains(n1File.Content, "最新用户正文") {
		t.Fatalf("n1 concurrent user edit must not be overwritten: err=%v content=%s", err, n1File.Content)
	}
	n2File, err := s.Read(t.Context(), "alice", "notes/n2.md", 0, 0)
	if err != nil || !strings.Contains(n2File.Content, "规范化 n2 正文") {
		t.Fatalf("n2 must be refined: err=%v content=%s", err, n2File.Content)
	}
}

func TestTriggerConsolidationAsyncAndConcurrentReject(t *testing.T) {
	started := make(chan struct{})
	release := make(chan struct{})
	m := scriptedMemoryModel(func(req *model.LLMRequest) (string, error) {
		close(started)
		<-release
		return `{"tasks":[]}`, nil
	})
	s, _ := newFixture(t, m)
	for i := range 2 {
		_, err := s.Write(t.Context(), "alice", fmt.Sprintf("notes/a%d.md", i),
			makeTestNote(fmt.Sprintf("A%d", i), "摘要", "fact", "global", "正文"), "", nil)
		if err != nil {
			t.Fatal(err)
		}
	}

	overview, err := s.TriggerConsolidation(t.Context(), "alice")
	if err != nil || !overview.Running || overview.ActiveRunID == "" {
		t.Fatalf("unexpected trigger overview: %+v err=%v", overview, err)
	}
	<-started
	if _, err := s.TriggerConsolidation(t.Context(), "alice"); !errors.Is(err, ErrConsolidationRunning) {
		t.Fatalf("expected ErrConsolidationRunning, got %v", err)
	}
	close(release)

	deadline := time.Now().Add(3 * time.Second)
	for time.Now().Before(deadline) {
		st, err := s.ConsolidationStatus(t.Context(), "alice", 5)
		if err != nil {
			t.Fatal(err)
		}
		if !st.Running && st.State.LastStatus == "noop" && len(st.Runs) == 1 {
			return
		}
		time.Sleep(20 * time.Millisecond)
	}
	t.Fatal("timed out waiting for async consolidation completion")
}

func TestConsolidationRejectsCaseInsensitiveAliasAndEnforcesTouchedLimit(t *testing.T) {
	now := time.Date(2026, 12, 14, 12, 0, 0, 0, time.UTC)
	liveByPath := map[string]Note{
		"notes/topic.md": {Path: "notes/topic.md", Name: "旧主题", Revision: "rev-topic"},
		"notes/a.md":     {Path: "notes/a.md", Name: "A", Revision: "rev-a"},
		"notes/b.md":     {Path: "notes/b.md", Name: "B", Revision: "rev-b"},
	}
	liveByLower := map[string]string{
		"notes/topic.md": "notes/topic.md",
		"notes/a.md":     "notes/a.md",
		"notes/b.md":     "notes/b.md",
	}

	// Case-insensitive alias notes/Topic.md collides with existing notes/topic.md.
	aliasItem := plannedTaskOutput{
		task: consolidationTask{Kind: "merge", Paths: []string{"notes/a.md", "notes/b.md"}, Reason: "合并"},
		inputRevisions: map[string]string{
			"notes/a.md": "rev-a",
			"notes/b.md": "rev-b",
		},
		result: consolidationTaskResult{
			Writes: []consolidationWrite{{
				Path:     "notes/Topic.md",
				Content:  makeTestNote("新主题", "摘要", "fact", "global", "正文"),
				Expected: "",
				MergeFrom: []mergeSource{
					{Path: "notes/a.md", Expected: "rev-a"},
					{Path: "notes/b.md", Expected: "rev-b"},
				},
			}},
		},
	}
	if _, err := validateConsolidationTask(aliasItem, nil, liveByPath, liveByLower, userState{}, "manual", now, map[string]*string{}, map[string]string{}, 5, 20); !errors.Is(err, ErrConflict) {
		t.Fatalf("expected ErrConflict for case-insensitive alias, got %v", err)
	}

	// Touch limit must count merge target + merge source together (2 > remainingTouched=1).
	limitItem := plannedTaskOutput{
		task: consolidationTask{Kind: "merge", Paths: []string{"notes/a.md", "notes/b.md"}, Reason: "合并"},
		inputRevisions: map[string]string{
			"notes/a.md": "rev-a",
			"notes/b.md": "rev-b",
		},
		result: consolidationTaskResult{
			Writes: []consolidationWrite{{
				Path:     "notes/a.md",
				Content:  makeTestNote("A+B", "摘要", "fact", "global", "正文"),
				Expected: "rev-a",
				MergeFrom: []mergeSource{
					{Path: "notes/b.md", Expected: "rev-b"},
				},
			}},
		},
	}
	if _, err := validateConsolidationTask(limitItem, nil, liveByPath, liveByLower, userState{}, "manual", now, map[string]*string{}, map[string]string{}, 5, 1); !errors.Is(err, ErrLimit) {
		t.Fatalf("expected ErrLimit when merge target+source exceed remainingTouched=1, got %v", err)
	}
}

func TestConsolidationSkipsTaskWhenUntouchedInputChanged(t *testing.T) {
	now := time.Date(2026, 12, 14, 12, 0, 0, 0, time.UTC)
	var s *Service
	var revA, revB string
	var editB sync.Once

	m := scriptedMemoryModel(func(req *model.LLMRequest) (string, error) {
		if strings.Contains(plainText(req.Config.SystemInstruction), "consolidation planner") {
			return `{"tasks":[{"kind":"refine","paths":["notes/a.md","notes/b.md"],"reason":"跨笔记核对"}]}`, nil
		}
		// While LLM uses B to rewrite A, user edits B (leaving A untouched).
		editB.Do(func() {
			_, _ = s.Write(context.Background(), "alice", "notes/b.md",
				makeTestNote("B", "用户刚更正了 B。", "fact", "global", "B 最新事实。"), revB, nil)
		})
		resp := consolidationTaskResult{
			Writes: []consolidationWrite{{
				Path:     "notes/a.md",
				Content:  makeTestNote("A", "基于旧 B 改写 A。", "fact", "global", "基于旧 B。"),
				Expected: revA,
			}},
			Summary: "基于 B 更新 A",
		}
		b, _ := json.Marshal(resp)
		return string(b), nil
	})
	s, _ = newFixture(t, m)
	s.now = func() time.Time { return now }
	a, err := s.Write(t.Context(), "alice", "notes/a.md", makeTestNote("A", "旧 A", "fact", "global", "旧 A 正文"), "", nil)
	if err != nil {
		t.Fatal(err)
	}
	b, err := s.Write(t.Context(), "alice", "notes/b.md", makeTestNote("B", "旧 B", "fact", "global", "旧 B 正文"), "", nil)
	if err != nil {
		t.Fatal(err)
	}
	revA, revB = a.Revision, b.Revision

	u, _ := s.user("alice")
	run, err := s.runConsolidation(t.Context(), u, newConsolidationRunID(now), "manual", 0)
	if err != nil {
		t.Fatal(err)
	}
	if run.Status != "noop" || run.Stats.SkippedConflicts != 1 {
		t.Fatalf("expected task skipped due to changed untouched input B, got %+v", run)
	}
	afterA, err := s.Read(t.Context(), "alice", "notes/a.md", 0, 0)
	if err != nil || !strings.Contains(afterA.Content, "旧 A 正文") {
		t.Fatalf("A should remain untouched when B changed concurrently: err=%v content=%s", err, afterA.Content)
	}
}

func TestConsolidationAllTasksFailedReportsFailedAndPreservesMutations(t *testing.T) {
	now := time.Date(2026, 12, 14, 12, 0, 0, 0, time.UTC)
	var s *Service
	var addDuringRun sync.Once

	m := scriptedMemoryModel(func(req *model.LLMRequest) (string, error) {
		if strings.Contains(plainText(req.Config.SystemInstruction), "consolidation planner") {
			return `{"tasks":[{"kind":"refine","paths":["notes/a.md"],"reason":"精简 A"}]}`, nil
		}
		return "", errors.New("upstream rate limit")
	})
	s, _ = newFixture(t, m)
	s.now = func() time.Time { return now }
	for _, p := range []string{"notes/a.md", "notes/b.md"} {
		if _, err := s.Write(t.Context(), "alice", p, makeTestNote("T", "摘要", "fact", "global", "正文"), "", nil); err != nil {
			t.Fatal(err)
		}
	}
	u, _ := s.user("alice")
	u.mu.Lock()
	u.state.Consolidation.MutationsSinceRun = 6
	u.mu.Unlock()

	run, err := s.runConsolidation(t.Context(), u, newConsolidationRunID(now), "manual", 0)
	if err == nil || run.Status != "failed" {
		t.Fatalf("expected failed run when all execution tasks fail, got status=%s err=%v", run.Status, err)
	}
	u.mu.Lock()
	if u.state.Consolidation.MutationsSinceRun != 6 || !u.state.Consolidation.LastRunAt.IsZero() {
		t.Fatalf("failed run must preserve MutationsSinceRun and not advance LastRunAt: %+v", u.state.Consolidation)
	}
	u.mu.Unlock()

	// Now verify concurrent writes during a successful noop preserve newly added mutations.
	mNoop := scriptedMemoryModel(func(req *model.LLMRequest) (string, error) {
		addDuringRun.Do(func() {
			_, _ = s.Write(context.Background(), "alice", "notes/c.md", makeTestNote("C", "新增", "fact", "global", "新正文"), "", nil)
		})
		return `{"tasks":[]}`, nil
	})
	s.cfg.Model = mNoop
	run2, err := s.runConsolidation(t.Context(), u, newConsolidationRunID(now.Add(time.Minute)), "manual", 0)
	if err != nil || run2.Status != "noop" {
		t.Fatalf("expected noop run, got %+v err=%v", run2, err)
	}
	u.mu.Lock()
	defer u.mu.Unlock()
	if u.state.Consolidation.MutationsSinceRun != 1 {
		t.Fatalf("expected 1 mutation added during run to be preserved, got %d", u.state.Consolidation.MutationsSinceRun)
	}
}
