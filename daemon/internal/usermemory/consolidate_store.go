package usermemory

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"slices"
	"strings"
	"time"

	"github.com/google/uuid"
)

const (
	consolidationDir          = ".state/consolidations"
	maxConsolidationSnapshots = 20
	defaultConsolidationLimit = 10
)

type ConsolidationStats struct {
	MergedGroups     int `json:"mergedGroups"`
	MergedSources    int `json:"mergedSources"`
	RefinedNotes     int `json:"refinedNotes"`
	PrunedNotes      int `json:"prunedNotes"`
	SkippedConflicts int `json:"skippedConflicts,omitempty"`
	TotalBefore      int `json:"totalBefore"`
	TotalAfter       int `json:"totalAfter"`
}

type ConsolidationAction struct {
	Kind        string   `json:"kind"` // merge|refine|prune
	TargetPath  string   `json:"targetPath,omitempty"`
	TargetName  string   `json:"targetName,omitempty"`
	SourcePaths []string `json:"sourcePaths,omitempty"`
	SourceNames []string `json:"sourceNames,omitempty"`
	Summary     string   `json:"summary,omitempty"`
	Reason      string   `json:"reason,omitempty"`
}

type ConsolidationRun struct {
	ID             string                `json:"id"`
	Trigger        string                `json:"trigger"` // auto|manual
	Status         string                `json:"status"`  // completed|noop|failed|rolled_back
	StartedAt      time.Time             `json:"startedAt"`
	FinishedAt     time.Time             `json:"finishedAt"`
	Summary        string                `json:"summary"`
	Error          string                `json:"error,omitempty"`
	Stats          ConsolidationStats    `json:"stats"`
	Actions        []ConsolidationAction `json:"actions,omitempty"`
	RolledBackAt   *time.Time            `json:"rolledBackAt,omitempty"`
	CanRollback    bool                  `json:"canRollback"`
	BeforeFiles    map[string]*string    `json:"beforeFiles,omitempty"`
	AfterRevisions map[string]string     `json:"afterRevisions,omitempty"`
	PrunedPaths    []string              `json:"prunedPaths,omitempty"`
	PrunedAt       time.Time             `json:"prunedAt,omitempty"`
}

func (r ConsolidationRun) summaryView() ConsolidationRun {
	view := r
	view.CanRollback = r.Status == "completed" && r.RolledBackAt == nil && len(r.BeforeFiles) > 0
	view.BeforeFiles = nil
	view.AfterRevisions = nil
	view.PrunedPaths = nil
	view.PrunedAt = time.Time{}
	return view
}

type ConsolidationStateView struct {
	LastRunAt         *time.Time `json:"lastRunAt,omitempty"`
	LastAutoAttemptAt *time.Time `json:"lastAutoAttemptAt,omitempty"`
	MutationsSinceRun int        `json:"mutationsSinceRun"`
	LastRunID         string     `json:"lastRunId,omitempty"`
	LastStatus        string     `json:"lastStatus,omitempty"`
	LastError         string     `json:"lastError,omitempty"`
	LastSummary       string     `json:"lastSummary,omitempty"`
}

func consolidationStateView(st consolidationState) ConsolidationStateView {
	v := ConsolidationStateView{
		MutationsSinceRun: st.MutationsSinceRun,
		LastRunID:         st.LastRunID,
		LastStatus:        st.LastStatus,
		LastError:         st.LastError,
		LastSummary:       st.LastSummary,
	}
	if !st.LastRunAt.IsZero() {
		t := st.LastRunAt
		v.LastRunAt = &t
	}
	if !st.LastAutoAttemptAt.IsZero() {
		t := st.LastAutoAttemptAt
		v.LastAutoAttemptAt = &t
	}
	return v
}

type ConsolidationOverview struct {
	Running     bool                   `json:"running"`
	ActiveRunID string                 `json:"activeRunId,omitempty"`
	AutoEnabled bool                   `json:"autoEnabled"`
	State       ConsolidationStateView `json:"state"`
	Runs        []ConsolidationRun     `json:"runs"`
}

func newConsolidationRunID(now time.Time) string {
	return fmt.Sprintf("cons-%s-%s", now.UTC().Format("20060102-150405"), uuid.NewString()[:8])
}

func validConsolidationRunID(id string) bool {
	if len(id) == 0 || len(id) > 80 {
		return false
	}
	for i := 0; i < len(id); i++ {
		c := id[i]
		ok := (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9') || c == '-' || c == '_'
		if !ok {
			return false
		}
	}
	return true
}

func consolidationRunPath(runID string) (string, error) {
	if !validConsolidationRunID(runID) {
		return "", ErrPath
	}
	return consolidationDir + "/" + runID + ".json", nil
}

func (u *userStore) writeConsolidationRun(run ConsolidationRun) error {
	p, err := consolidationRunPath(run.ID)
	if err != nil {
		return err
	}
	if err := safePath(u.root, consolidationDir); err != nil {
		return err
	}
	if err := u.root.MkdirAll(consolidationDir, 0o700); err != nil {
		return err
	}
	data, err := json.Marshal(run)
	if err != nil {
		return err
	}
	if err := atomicWrite(u.root, p, data); err != nil {
		return err
	}
	u.pruneConsolidationRuns()
	return nil
}

func (u *userStore) readConsolidationRun(runID string) (ConsolidationRun, error) {
	p, err := consolidationRunPath(runID)
	if err != nil {
		return ConsolidationRun{}, err
	}
	if err := safePath(u.root, p); err != nil {
		return ConsolidationRun{}, err
	}
	data, err := u.root.ReadFile(p)
	if err != nil {
		return ConsolidationRun{}, err
	}
	var run ConsolidationRun
	if err := json.Unmarshal(data, &run); err != nil {
		return ConsolidationRun{}, ErrInvalid
	}
	run.CanRollback = run.Status == "completed" && run.RolledBackAt == nil && len(run.BeforeFiles) > 0
	return run, nil
}

func (u *userStore) listConsolidationRuns(limit int) ([]ConsolidationRun, error) {
	if err := safePath(u.root, consolidationDir); err != nil {
		return nil, err
	}
	entries, err := fs.ReadDir(u.root.FS(), consolidationDir)
	if errors.Is(err, os.ErrNotExist) {
		return []ConsolidationRun{}, nil
	}
	if err != nil {
		return nil, err
	}
	runs := make([]ConsolidationRun, 0, len(entries))
	for _, entry := range entries {
		name := entry.Name()
		if entry.IsDir() || strings.HasPrefix(name, ".tmp-") || isOSMetadataFile(name) || !strings.HasSuffix(name, ".json") {
			continue
		}
		runID := strings.TrimSuffix(name, ".json")
		run, err := u.readConsolidationRun(runID)
		if err != nil {
			continue
		}
		runs = append(runs, run)
	}
	slices.SortFunc(runs, func(a, b ConsolidationRun) int {
		if c := b.StartedAt.Compare(a.StartedAt); c != 0 {
			return c
		}
		return strings.Compare(b.ID, a.ID)
	})
	if limit > 0 && len(runs) > limit {
		runs = runs[:limit]
	}
	out := make([]ConsolidationRun, 0, len(runs))
	for _, r := range runs {
		out = append(out, r.summaryView())
	}
	return out, nil
}

func (u *userStore) pruneConsolidationRuns() {
	entries, err := fs.ReadDir(u.root.FS(), consolidationDir)
	if err != nil {
		return
	}
	type item struct {
		path      string
		startedAt time.Time
		id        string
	}
	var items []item
	for _, entry := range entries {
		name := entry.Name()
		if entry.IsDir() || strings.HasPrefix(name, ".tmp-") || !strings.HasSuffix(name, ".json") {
			continue
		}
		runID := strings.TrimSuffix(name, ".json")
		run, err := u.readConsolidationRun(runID)
		if err != nil {
			continue
		}
		items = append(items, item{
			path:      consolidationDir + "/" + name,
			startedAt: run.StartedAt,
			id:        run.ID,
		})
	}
	if len(items) <= maxConsolidationSnapshots {
		return
	}
	slices.SortFunc(items, func(a, b item) int {
		if c := b.startedAt.Compare(a.startedAt); c != 0 {
			return c
		}
		return strings.Compare(b.id, a.id)
	})
	for _, old := range items[maxConsolidationSnapshots:] {
		_ = u.root.Remove(old.path)
	}
}

func (u *userStore) removeConsolidationRun(runID string) {
	if p, err := consolidationRunPath(runID); err == nil {
		_ = u.root.Remove(p)
	}
}

// ConsolidationStatus returns the current consolidation state and recent runs.
func (s *Service) ConsolidationStatus(ctx context.Context, userID string, limit int) (ConsolidationOverview, error) {
	if err := ctx.Err(); err != nil {
		return ConsolidationOverview{}, err
	}
	if limit <= 0 {
		limit = defaultConsolidationLimit
	}
	if limit > maxConsolidationSnapshots {
		limit = maxConsolidationSnapshots
	}
	u, err := s.user(userID)
	if err != nil {
		return ConsolidationOverview{}, err
	}
	u.mu.Lock()
	defer u.mu.Unlock()
	if err := u.recover(); err != nil {
		return ConsolidationOverview{}, err
	}
	runs, err := u.listConsolidationRuns(limit)
	if err != nil {
		return ConsolidationOverview{}, err
	}
	return ConsolidationOverview{
		Running:     u.consolidating,
		ActiveRunID: u.consolidateRunID,
		AutoEnabled: s.AutoConsolidate(),
		State:       consolidationStateView(u.state.Consolidation),
		Runs:        runs,
	}, nil
}

// TriggerConsolidation starts an asynchronous manual consolidation pass for userID.
func (s *Service) TriggerConsolidation(ctx context.Context, userID string) (ConsolidationOverview, error) {
	if err := ctx.Err(); err != nil {
		return ConsolidationOverview{}, err
	}
	u, err := s.user(userID)
	if err != nil {
		return ConsolidationOverview{}, err
	}
	s.mu.Lock()
	if s.closed {
		s.mu.Unlock()
		return ConsolidationOverview{}, os.ErrClosed
	}
	s.wg.Add(1)
	s.mu.Unlock()

	u.mu.Lock()
	if err := u.recover(); err != nil {
		u.mu.Unlock()
		s.wg.Done()
		return ConsolidationOverview{}, err
	}
	if u.working || u.consolidating {
		u.mu.Unlock()
		s.wg.Done()
		return ConsolidationOverview{}, ErrConsolidationRunning
	}
	notes, err := u.notes()
	if err != nil {
		u.mu.Unlock()
		s.wg.Done()
		return ConsolidationOverview{}, err
	}
	if len(notes) < 2 {
		u.mu.Unlock()
		s.wg.Done()
		return ConsolidationOverview{}, fmt.Errorf("%w: 至少需要 2 篇记忆笔记才可整理", ErrInvalid)
	}
	runID := newConsolidationRunID(s.currentTime())
	u.working = true
	u.consolidating = true
	u.consolidateRunID = runID
	runs, _ := u.listConsolidationRuns(defaultConsolidationLimit)
	overview := ConsolidationOverview{
		Running:     true,
		ActiveRunID: runID,
		AutoEnabled: s.AutoConsolidate(),
		State:       consolidationStateView(u.state.Consolidation),
		Runs:        runs,
	}
	u.mu.Unlock()

	go func() {
		defer s.wg.Done()
		defer func() {
			u.mu.Lock()
			u.working = false
			u.consolidating = false
			u.consolidateRunID = ""
			u.mu.Unlock()
			s.notify()
		}()
		_, _ = s.runConsolidation(s.runCtx, u, runID, "manual", 0)
	}()
	return overview, nil
}

// RollbackConsolidation atomically restores all notes modified, merged, or pruned by runID.
func (s *Service) RollbackConsolidation(ctx context.Context, userID, runID string, force bool) (ConsolidationRun, error) {
	if err := ctx.Err(); err != nil {
		return ConsolidationRun{}, err
	}
	if !validConsolidationRunID(runID) {
		return ConsolidationRun{}, ErrPath
	}
	u, err := s.user(userID)
	if err != nil {
		return ConsolidationRun{}, err
	}
	u.mu.Lock()
	defer u.mu.Unlock()
	if err := u.recover(); err != nil {
		return ConsolidationRun{}, err
	}
	if u.working || u.consolidating {
		return ConsolidationRun{}, ErrConsolidationRunning
	}
	run, err := u.readConsolidationRun(runID)
	if err != nil {
		return ConsolidationRun{}, err
	}
	if run.Status != "completed" || run.RolledBackAt != nil || len(run.BeforeFiles) == 0 {
		return ConsolidationRun{}, fmt.Errorf("%w: 该整理记录不可撤销", ErrInvalid)
	}
	notes, err := u.notes()
	if err != nil {
		return ConsolidationRun{}, err
	}
	liveByPath := make(map[string]Note, len(notes))
	for _, n := range notes {
		liveByPath[n.Path] = n
	}
	if !force {
		for p, expectedAfterRev := range run.AfterRevisions {
			live, exists := liveByPath[p]
			if expectedAfterRev == "" {
				if exists {
					s.metrics.conflicts.Add(ctx, 1)
					return ConsolidationRun{}, ErrConflict
				}
			} else {
				if !exists || live.Revision != expectedAfterRev {
					s.metrics.conflicts.Add(ctx, 1)
					return ConsolidationRun{}, ErrConflict
				}
			}
		}
	}
	finalCount := len(notes)
	restoreFiles := make(map[string]*string, len(run.BeforeFiles))
	for p, beforeContent := range run.BeforeFiles {
		if !notePath(p) {
			return ConsolidationRun{}, ErrPath
		}
		_, existsNow := liveByPath[p]
		if beforeContent == nil {
			if existsNow {
				finalCount--
			}
			restoreFiles[p] = nil
		} else {
			if _, err := parseNote(p, *beforeContent); err != nil {
				return ConsolidationRun{}, err
			}
			if !existsNow {
				finalCount++
			}
			copyStr := *beforeContent
			restoreFiles[p] = &copyStr
		}
	}
	if finalCount > MaxFiles {
		return ConsolidationRun{}, ErrLimit
	}
	now := s.currentTime().UTC()
	next := u.cloneState()
	next.Generation++
	if len(run.PrunedPaths) > 0 {
		prunedSet := make(map[string]bool, len(run.PrunedPaths))
		for _, p := range run.PrunedPaths {
			prunedSet[p] = true
			if at, ok := next.Deleted[p]; ok && (run.PrunedAt.IsZero() || at.Equal(run.PrunedAt)) {
				delete(next.Deleted, p)
			}
		}
		kept := next.RecentDeleted[:0]
		for _, item := range next.RecentDeleted {
			if prunedSet[item.Path] && (run.PrunedAt.IsZero() || item.DeletedAt.Equal(run.PrunedAt)) {
				continue
			}
			kept = append(kept, item)
		}
		next.RecentDeleted = kept
	}
	next.Consolidation.LastStatus = "rolled_back"
	next.Consolidation.LastError = ""
	next.Consolidation.LastSummary = "已撤销整理：" + run.Summary
	if err := u.commit(next, restoreFiles); err != nil {
		return ConsolidationRun{}, err
	}
	run.Status = "rolled_back"
	run.RolledBackAt = &now
	run.CanRollback = false
	if err := u.writeConsolidationRun(run); err != nil {
		s.cfg.Logger.Warn("update rolled back consolidation snapshot failed", "run_id", run.ID, "error", err)
	}
	s.recordConsolidation(ctx, "manual", "rolled_back", "user_rollback", now)
	return run.summaryView(), nil
}
