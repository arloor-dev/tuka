package asynctask

import (
	"cmp"
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"time"

	"google.golang.org/adk/v2/session"
)

// Each task is a bounded aggregate. Its notices (including delivery and
// ack IDs) commit atomically with the state, never in a session transaction.
func Migrate(ctx context.Context, db *sql.DB) error {
	_, err := db.ExecContext(ctx, `CREATE TABLE IF NOT EXISTS tuka_async_tasks(
 id TEXT PRIMARY KEY, owner TEXT NOT NULL, anchor TEXT NOT NULL, call_id TEXT NOT NULL,
 finished INTEGER NOT NULL, body BLOB NOT NULL, UNIQUE(owner,anchor,call_id));
 CREATE INDEX IF NOT EXISTS async_finished ON tuka_async_tasks(finished)`)
	return err
}
func (m *Manager) save(t *task) (err error) {
	if m.db == nil {
		return nil
	}
	started := time.Now()
	attempts := 0
	defer func() {
		elapsed := time.Since(started)
		if err != nil {
			m.Logger.Error("async task persistence failed", "task_id", t.ID, "attempts", attempts, "elapsed_ms", elapsed.Milliseconds())
		} else if elapsed >= slowTaskOperation {
			m.Logger.Warn("slow_async_save", "task_id", t.ID, "attempts", attempts, "elapsed_ms", elapsed.Milliseconds())
		}
	}()
	rec := t.record
	if !rec.Background {
		rec.Export = nil
	}
	data, err := json.Marshal(rec)
	if err != nil {
		return err
	}
	o, _ := json.Marshal(t.Owner)
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	for range 3 {
		attempts++
		_, err = m.db.ExecContext(ctx, `INSERT INTO tuka_async_tasks VALUES(?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET finished=excluded.finished,body=excluded.body`, t.ID, string(o), t.Anchor, t.CallID, t.Finished, data)
		if err == nil || ctx.Err() != nil {
			break
		}
	}
	return err
}

func (t *task) closeLogs(c *Capture) {
	truncated := c.CloseLogs()
	t.StdoutLogTruncated, t.StderrLogTruncated = truncated[0], truncated[1]
	t.logBytes = c.logWritten
	t.LogStartOffset, t.LogResumes = c.logStartOffset, c.logResumes
}

func (m *Manager) removeTaskLogs(t *task) {
	var dirs []string
	for i, p := range []string{t.StdoutPath, t.StderrPath} {
		if p == "" {
			continue
		}
		if err := os.Remove(p); err == nil || errors.Is(err, os.ErrNotExist) {
			m.diskBytes.Add(-t.logBytes[i])
			t.logBytes[i] = 0
		} else {
			m.Logger.Warn("async log cleanup failed", "task_id", t.ID, "error", err)
		}
		dirs = append(dirs, filepath.Dir(p))
	}
	t.StdoutPath = ""
	t.StderrPath = ""
	for _, d := range dirs {
		_ = os.Remove(d) // removes only if empty
	}
}

func (m *Manager) pruneOrphanLogs() {
	root := m.logRoot()
	entries, err := os.ReadDir(root)
	if err != nil {
		return
	}
	keep := map[string]bool{}
	for _, t := range m.tasks {
		if !t.Expired {
			if t.StdoutPath != "" {
				keep[filepath.Clean(t.StdoutPath)] = true
			}
			if t.StderrPath != "" {
				keep[filepath.Clean(t.StderrPath)] = true
			}
		}
	}
	for _, ent := range entries {
		if !ent.IsDir() {
			continue
		}
		dir := filepath.Join(root, ent.Name())
		files, err := os.ReadDir(dir)
		if err != nil {
			continue
		}
		for _, f := range files {
			if f.IsDir() || !strings.HasSuffix(f.Name(), ".log") {
				continue
			}
			full := filepath.Clean(filepath.Join(dir, f.Name()))
			if !keep[full] {
				_ = os.Remove(full)
			}
		}
		_ = os.Remove(dir)
	}
}

// Recover is only called after acquiring the instance's dispatcher lease.
func (m *Manager) Recover(ctx context.Context) error {
	m.lock("Recover")
	defer m.mu.Unlock()
	if m.ready {
		return nil
	}
	if m.db != nil {
		rows, err := m.db.QueryContext(ctx, `SELECT body FROM tuka_async_tasks`)
		if err != nil {
			return err
		}
		defer rows.Close()
		for rows.Next() {
			var b []byte
			if err = rows.Scan(&b); err != nil {
				return err
			}
			t := new(task)
			if err = json.Unmarshal(b, &t.record); err != nil {
				return err
			}
			m.tasks[t.ID] = t
		}
		if err = rows.Err(); err != nil {
			return err
		}
		rows.Close()
		owners := map[Owner]bool{}
		for _, t := range m.tasks {
			owners[t.Owner] = true
			if t.active() {
				t.Status = "interrupted"
				t.Expired = true
				t.Shots = nil
				t.ScreenshotCount = 0
				t.UIResult = nil
				t.StopReason = "daemon_restarted"
				t.Finished = time.Now().UnixMilli()
				m.removeTaskLogs(t)
				t.update()
				if t.Background {
					t.notice("terminal")
				}
				if err = m.save(t); err != nil {
					return err
				}
			}
		}
		if m.sessions != nil {
			// Under the dispatcher lease no coding worker can still be alive.
			// Include inline and pre-receipt runs, which have no durable task row.
			// Only patch metadata: preserve terminal reports and ADK history.
			if _, err := m.db.ExecContext(ctx, `UPDATE sessions SET state=json_set(state,
				'$.subagent_run.status','interrupted',
				'$.subagent_run.stop_reason','daemon_restarted',
				'$.subagent_run.finished_at',?)
				WHERE app_name=? AND json_extract(state,'$.subagent_run.tool')='coding_agent'
				AND json_extract(state,'$.subagent_run.status')='running'`,
				time.Now().UTC().Format(time.RFC3339Nano), CodingSessionApp); err != nil {
				return err
			}
			for o := range owners {
				resp, err := m.sessions.Get(ctx, &session.GetRequest{AppName: o.App, UserID: o.User, SessionID: o.Session})
				if errors.Is(err, session.ErrNotFound) {
					for _, t := range m.tasks {
						if t.Owner == o {
							if err = m.remove(t); err != nil {
								return err
							}
						}
					}
					continue
				}
				if err != nil {
					return err
				}
				m.reconcile(o, resp.Session)
			}
		}
	}
	// Account for pre-upgrade logs too, without stat calls on the hot path.
	var retained int64
	for _, t := range m.tasks {
		for i, path := range []string{t.StdoutPath, t.StderrPath} {
			if path == "" {
				continue
			}
			if info, err := os.Lstat(path); err == nil && info.Mode().IsRegular() {
				t.logBytes[i] = info.Size()
				retained += info.Size()
			}
		}
	}
	m.diskBytes.Store(retained)
	m.prune()
	m.pruneOrphanLogs()
	m.ready = true
	return nil
}
func (m *Manager) remove(t *task) error {
	if m.db != nil {
		if _, err := m.db.Exec(`DELETE FROM tuka_async_tasks WHERE id=?`, t.ID); err != nil {
			return err
		}
	}
	m.removeTaskLogs(t)
	delete(m.tasks, t.ID)
	return nil
}

const userOutputBudget = 32 << 20

func (m *Manager) PrunePeriodic(ctx context.Context) {
	tick := time.NewTicker(time.Minute)
	defer tick.Stop()
	for {
		select {
		case <-ctx.Done():
			return
		case <-tick.C:
			m.lock("PrunePeriodic")
			if !m.frozen {
				m.prune()
			}
			m.mu.Unlock()
		}
	}
}

func (m *Manager) prune() {
	var done []*task
	for _, t := range m.tasks {
		if !t.active() {
			done = append(done, t)
		}
	}
	// Allocate space to unacknowledged notices first, even if they have
	// already been appended to history. UI reads do not count as model ACKs.
	unread := func(t *task) bool {
		return slices.ContainsFunc(t.Notices, func(n Notice) bool { return !n.Ack })
	}
	slices.SortFunc(done, func(a, b *task) int {
		if unread(a) != unread(b) {
			if unread(a) {
				return -1
			}
			return 1
		}
		return cmp.Compare(b.Finished, a.Finished)
	})
	used := map[string]int{}
	now := time.Now().UnixMilli()
	for _, t := range done {
		age := time.Duration(now-t.Finished) * time.Millisecond
		if age > 7*24*time.Hour || !t.Background && age > time.Hour {
			_ = m.remove(t)
			continue
		}
		if t.Expired {
			continue
		}
		size := len(t.Saved[0].Bytes) + len(t.Saved[1].Bytes)
		for _, shot := range t.Shots {
			size += len(shot.Path) + len(shot.ID)
		}
		if t.Export != nil {
			data, _ := json.Marshal(t.Export)
			size += len(data)
		}
		if t.UIResult != nil {
			data, _ := json.Marshal(t.UIResult)
			size += len(data)
		}
		if age > 24*time.Hour || used[t.Owner.User]+size > userOutputBudget {
			t.Expired = true
			t.Shots = nil
			t.ScreenshotCount = 0
			t.StepRecords = nil
			t.Saved = [2]Buffer{}
			t.Export = nil
			t.UIResult = nil
			m.removeTaskLogs(t)
			_ = m.commit(t)
		} else {
			used[t.Owner.User] += size
		}
	}
	// Leave room for one full pair of streams. Discard files, not task
	// details, starting with the oldest acknowledged results.
	for i := len(done) - 1; i >= 0 && m.diskBytes.Load() > logDiskBudget-2*maxLogFileBytes; i-- {
		t := done[i]
		if t.logBytes == [2]int64{} || (t.StdoutPath == "" && t.StderrPath == "") {
			continue
		}
		m.removeTaskLogs(t)
		t.LogsExpired = true
		_ = m.commit(t)
	}
}
func (m *Manager) Freeze() bool {
	m.lock("Freeze")
	defer m.mu.Unlock()
	for _, t := range m.tasks {
		if t.active() {
			return false
		}
	}
	m.frozen = true
	return true
}
func (m *Manager) Thaw() { m.lock("Thaw"); defer m.mu.Unlock(); m.frozen = false }
func (m *Manager) Close(ctx context.Context) {
	m.lock("Close")
	m.frozen = true
	for _, t := range m.tasks {
		if t.active() && t.StopReason == "" {
			t.StopReason = "daemon_shutdown"
		}
		m.stop(t)
	}
	m.mu.Unlock()
	done := make(chan struct{})
	go func() { m.jobs.Wait(); close(done) }()
	select {
	case <-ctx.Done():
	case <-done:
	}
}
func (r *Run) Finish(stopped bool) {
	m := r.M
	m.lock("Finish")
	defer m.mu.Unlock()
	for _, t := range m.tasks {
		if t.Owner != r.Owner {
			continue
		}
		if t.RunID == r.ID && (stopped || t.Receipt == "") {
			if t.active() && t.StopReason == "" {
				if stopped {
					t.StopReason = "run_stopped"
				} else {
					t.StopReason = "unconfirmed_receipt"
				}
			}
			m.stop(t)
		}
	}
}

// Retire is called under the session's mutation reservation. A nil keep set
// means deletion. Wait outside the manager lock for workers to close journals.
func (m *Manager) Retire(ctx context.Context, o Owner, keep map[string]bool, remove bool) error {
	ctx, cancel := context.WithTimeout(ctx, 8*time.Second)
	defer cancel()
	m.lock("Retire")
	defer m.mu.Unlock()
	var retiring []*task
	for _, t := range m.tasks {
		if t.Owner != o {
			continue
		}
		if keep[t.Anchor] {
			if remove {
				t.retain(keep)
			}
			if err := m.save(t); err != nil {
				return err
			}
			continue
		}
		m.stop(t)
		retiring = append(retiring, t)
	}
	for _, t := range retiring {
		if t.active() {
			m.mu.Unlock()
			select {
			case <-ctx.Done():
				m.lock("Retire")
				return errors.New("task cleanup incomplete")
			case <-t.done:
			}
			m.lock("Retire")
		}
		if remove {
			if err := m.remove(t); err != nil {
				return err
			}
		}
	}
	return nil
}
