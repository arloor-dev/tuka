package scheduletask

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"time"

	"github.com/arloor/tuka/daemon/internal/sessionrun"
	"github.com/google/uuid"
)

// Store persists scheduled tasks in the local SQLite database.
type Store struct {
	db   *sql.DB
	Runs *sessionrun.Controller
	App  string
}

const createTableStatement = `CREATE TABLE IF NOT EXISTS tuka_scheduled_tasks (
	id INTEGER PRIMARY KEY AUTOINCREMENT,
	user_id TEXT NOT NULL,
	name TEXT NOT NULL,
	prompt TEXT NOT NULL,
	schedule_kind TEXT NOT NULL,
	time_of_day TEXT NOT NULL,
	weekday INTEGER NULL,
	timezone TEXT NOT NULL,
	enabled INTEGER NOT NULL DEFAULT 1,
	last_run_at TEXT NULL,
	next_run_at TEXT NULL,
	last_status TEXT NOT NULL DEFAULT '',
	last_error TEXT NOT NULL DEFAULT '',
	last_session_id TEXT NOT NULL DEFAULT '',
	created_at TEXT NOT NULL,
	updated_at TEXT NOT NULL
)`

const createUserIndex = `CREATE INDEX IF NOT EXISTS idx_tuka_scheduled_tasks_user ON tuka_scheduled_tasks (user_id)`
const createDueIndex = `CREATE INDEX IF NOT EXISTS idx_tuka_scheduled_tasks_due ON tuka_scheduled_tasks (enabled, next_run_at)`

// Migrate creates the tuka_scheduled_tasks table idempotently.
func Migrate(ctx context.Context, db *sql.DB) error {
	if db == nil {
		return fmt.Errorf("scheduled task database handle is required")
	}
	for _, stmt := range []string{createTableStatement, createUserIndex, createDueIndex, `CREATE TABLE IF NOT EXISTS tuka_schedule_occurrences(occurrence TEXT PRIMARY KEY,owner TEXT,task INTEGER,at TEXT,status TEXT,sid TEXT DEFAULT '')`, `CREATE INDEX IF NOT EXISTS tuka_occurrence_task ON tuka_schedule_occurrences(owner,task)`} {
		if _, err := db.ExecContext(ctx, stmt); err != nil {
			return fmt.Errorf("migrate tuka_scheduled_tasks: %w", err)
		}
	}
	// Remove, pre-start stop and rollback can settle without entering the
	// scheduler. Do not leave the most recent task permanently "running".
	var queued bool
	if err := db.QueryRowContext(ctx, `SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='tuka_run_items')`).Scan(&queued); err != nil {
		return err
	}
	if queued {
		_, err := db.ExecContext(ctx, `CREATE TRIGGER IF NOT EXISTS tuka_schedule_queue_cancel AFTER UPDATE OF state ON tuka_run_items
    WHEN NEW.origin='schedule' AND NEW.state IN ('cancelled','deleted','rolled_back') AND OLD.state!=NEW.state
    BEGIN
     UPDATE tuka_scheduled_tasks SET last_status='skipped',last_error=''
     WHERE user_id=NEW.user AND last_status='running' AND NEW.sid=(SELECT sid FROM tuka_schedule_occurrences WHERE owner=NEW.user AND task=tuka_scheduled_tasks.id AND status='running' ORDER BY rowid DESC LIMIT 1)
     AND NEW.sid=(SELECT sid FROM tuka_schedule_occurrences WHERE owner=NEW.user AND task=tuka_scheduled_tasks.id ORDER BY rowid DESC LIMIT 1);
     UPDATE tuka_schedule_occurrences SET status='skipped' WHERE owner=NEW.user AND sid=NEW.sid AND status='running';
    END`)
		return err
	}
	return nil
}

// NewStore wraps an existing SQLite handle and ensures the scheduled-task table exists.
func NewStore(ctx context.Context, db *sql.DB) (*Store, error) {
	if err := Migrate(ctx, db); err != nil {
		return nil, err
	}
	return &Store{db: db}, nil
}

func (s *Store) List(ctx context.Context, userID string) ([]Task, error) {
	rows, err := s.db.QueryContext(ctx, `
		SELECT id, user_id, name, prompt, schedule_kind, time_of_day, weekday, timezone,
			enabled, last_run_at, next_run_at, last_status, last_error, last_session_id,
			created_at, updated_at
		FROM tuka_scheduled_tasks
		WHERE user_id = ?
		ORDER BY created_at DESC, id DESC`, userID)
	if err != nil {
		return nil, fmt.Errorf("list scheduled tasks: %w", err)
	}
	defer func() { _ = rows.Close() }()
	var tasks []Task
	for rows.Next() {
		task, scanErr := scanTask(rows)
		if scanErr != nil {
			return nil, scanErr
		}
		tasks = append(tasks, task)
	}
	if err := rows.Err(); err != nil {
		return nil, fmt.Errorf("list scheduled tasks: %w", err)
	}
	if err := rows.Close(); err != nil {
		return nil, err
	}
	if err := s.pending(ctx, userID, tasks); err != nil {
		return nil, err
	}
	return tasks, nil
}

func (s *Store) pending(ctx context.Context, user string, tasks []Task) error {
	if len(tasks) == 0 {
		return nil
	}
	var available bool
	if err := s.db.QueryRowContext(ctx, `SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='tuka_run_sessions')`).Scan(&available); err != nil || !available {
		return err
	}
	rows, err := s.db.QueryContext(ctx, `SELECT o.task,o.occurrence,o.sid,i.state,s.pause FROM tuka_schedule_occurrences o JOIN tuka_run_items i ON i.user=o.owner AND i.sid=o.sid AND i.origin='schedule' JOIN tuka_run_sessions s ON s.app=i.app AND s.user=i.user AND s.sid=i.sid WHERE o.owner=? AND o.status='running' AND i.state NOT IN ('cancelled','deleted','rolled_back') ORDER BY o.rowid`, user)
	if err != nil {
		return err
	}
	defer rows.Close()
	byID := make(map[int64]*Task, len(tasks))
	for i := range tasks {
		byID[tasks[i].ID] = &tasks[i]
	}
	for rows.Next() {
		var id int64
		var o PendingOccurrence
		if err = rows.Scan(&id, &o.ID, &o.Session, &o.State, &o.Pause); err != nil {
			return err
		}
		if t := byID[id]; t != nil {
			t.Pending = append(t.Pending, o)
		}
	}
	return rows.Err()
}

func (s *Store) Get(ctx context.Context, userID string, id int64) (Task, error) {
	task, err := scanTask(s.db.QueryRowContext(ctx, `
		SELECT id, user_id, name, prompt, schedule_kind, time_of_day, weekday, timezone,
			enabled, last_run_at, next_run_at, last_status, last_error, last_session_id,
			created_at, updated_at
		FROM tuka_scheduled_tasks
		WHERE user_id = ? AND id = ?`, userID, id))
	if err != nil {
		return Task{}, err
	}
	tasks := []Task{task}
	err = s.pending(ctx, userID, tasks)
	return tasks[0], err
}

func (s *Store) CountByUser(ctx context.Context, userID string) (int, error) {
	var count int
	err := s.db.QueryRowContext(ctx,
		"SELECT COUNT(*) FROM tuka_scheduled_tasks WHERE user_id = ?", userID).Scan(&count)
	if err != nil {
		return 0, fmt.Errorf("count scheduled tasks: %w", err)
	}
	return count, nil
}

func (s *Store) Create(ctx context.Context, task Task) (Task, error) {
	result, err := s.db.ExecContext(ctx, `
		INSERT INTO tuka_scheduled_tasks (
			user_id, name, prompt, schedule_kind, time_of_day, weekday, timezone,
			enabled, last_run_at, next_run_at, last_status, last_error, last_session_id,
			created_at, updated_at
		) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
		task.UserID, task.Name, task.Prompt, task.Kind, task.TimeOfDay, weekdayValue(task.Weekday),
		task.Timezone, boolToInt(task.Enabled), nullableTimeText(task.LastRunAt), nullableTimeText(task.NextRunAt),
		task.LastStatus, task.LastError, task.LastSession, formatTimeText(task.CreatedAt), formatTimeText(task.UpdatedAt))
	if err != nil {
		return Task{}, fmt.Errorf("insert scheduled task: %w", err)
	}
	id, err := result.LastInsertId()
	if err != nil {
		return Task{}, fmt.Errorf("insert scheduled task id: %w", err)
	}
	return s.Get(ctx, task.UserID, id)
}

func (s *Store) Update(ctx context.Context, task Task) error {
	result, err := s.db.ExecContext(ctx, `
		UPDATE tuka_scheduled_tasks SET
			name = ?, prompt = ?, schedule_kind = ?, time_of_day = ?, weekday = ?,
			timezone = ?, enabled = ?, last_run_at = ?, next_run_at = ?,
			last_status = ?, last_error = ?, last_session_id = ?, updated_at = ?
		WHERE user_id = ? AND id = ?`,
		task.Name, task.Prompt, task.Kind, task.TimeOfDay, weekdayValue(task.Weekday),
		task.Timezone, boolToInt(task.Enabled), nullableTimeText(task.LastRunAt), nullableTimeText(task.NextRunAt),
		task.LastStatus, task.LastError, task.LastSession, formatTimeText(task.UpdatedAt),
		task.UserID, task.ID)
	if err != nil {
		return fmt.Errorf("update scheduled task: %w", err)
	}
	affected, err := result.RowsAffected()
	if err != nil {
		return fmt.Errorf("update scheduled task: %w", err)
	}
	if affected == 0 {
		return ErrNotFound
	}
	return nil
}

func (s *Store) Delete(ctx context.Context, userID string, id int64) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	var available bool
	if err = tx.QueryRow(`SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='tuka_run_sessions')`).Scan(&available); err != nil {
		return err
	}
	if available {
		rows, err := tx.Query(`SELECT occurrence,sid FROM tuka_schedule_occurrences WHERE owner=? AND task=? AND status='running' AND sid!=''`, userID, id)
		if err != nil {
			return err
		}
		var pending []PendingOccurrence
		for rows.Next() {
			var o PendingOccurrence
			if err = rows.Scan(&o.ID, &o.Session); err != nil {
				rows.Close()
				return err
			}
			pending = append(pending, o)
		}
		if err = rows.Err(); err != nil {
			return err
		}
		if err = rows.Close(); err != nil {
			return err
		}
		for _, o := range pending {
			cancelled, e := sessionrun.CancelScheduleTx(tx, sessionrun.Key{App: s.App, User: userID, Session: o.Session}, o.ID)
			if e != nil {
				return e
			}
			if cancelled {
				if _, err = tx.Exec(`UPDATE tuka_schedule_occurrences SET status='skipped' WHERE occurrence=?`, o.ID); err != nil {
					return err
				}
			}
		}
	}
	result, err := tx.ExecContext(ctx,
		"DELETE FROM tuka_scheduled_tasks WHERE user_id = ? AND id = ?", userID, id)
	if err != nil {
		return fmt.Errorf("delete scheduled task: %w", err)
	}
	affected, err := result.RowsAffected()
	if err != nil {
		return fmt.Errorf("delete scheduled task: %w", err)
	}
	if affected == 0 {
		return ErrNotFound
	}
	return tx.Commit()
}

// ClaimDue atomically claims due tasks inside a SQLite transaction.
func (s *Store) ClaimDue(ctx context.Context, now time.Time, limit int) ([]Task, error) {
	if limit < 1 {
		limit = 1
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, fmt.Errorf("begin claim scheduled tasks: %w", err)
	}
	defer func() { _ = tx.Rollback() }()
	staleBefore := now.Add(-runningLeaseAfter)
	rows, err := tx.QueryContext(ctx, `
		SELECT id, user_id, name, prompt, schedule_kind, time_of_day, weekday, timezone,
			enabled, last_run_at, next_run_at, last_status, last_error, last_session_id,
			created_at, updated_at
		FROM tuka_scheduled_tasks
		WHERE enabled = 1
			AND next_run_at IS NOT NULL
			AND next_run_at <= ?
			AND (last_status <> ? OR last_run_at IS NULL OR last_run_at < ?)
		ORDER BY next_run_at ASC, id ASC
		LIMIT ?`, formatTimeText(now), StatusRunning, formatTimeText(staleBefore), limit)
	if err != nil {
		return nil, fmt.Errorf("select due scheduled tasks: %w", err)
	}
	var due []Task
	for rows.Next() {
		task, scanErr := scanTask(rows)
		if scanErr != nil {
			_ = rows.Close()
			return nil, scanErr
		}
		due = append(due, task)
	}
	if err := rows.Err(); err != nil {
		_ = rows.Close()
		return nil, fmt.Errorf("select due scheduled tasks: %w", err)
	}
	if err := rows.Close(); err != nil {
		return nil, err
	}
	claimed := make([]Task, 0, len(due))
	for _, task := range due {
		next, nextErr := NextRunAt(task.Kind, task.TimeOfDay, task.Weekday, task.Timezone, now)
		if nextErr != nil {
			return nil, nextErr
		}
		runAt := now.UTC()
		if _, err := tx.ExecContext(ctx, `
			UPDATE tuka_scheduled_tasks SET
				last_run_at = ?, next_run_at = ?, last_status = ?, last_error = '', updated_at = ?
			WHERE id = ?`, formatTimeText(runAt), formatTimeText(next), StatusRunning, formatTimeText(runAt), task.ID); err != nil {
			return nil, fmt.Errorf("claim scheduled task: %w", err)
		}
		task.OccurrenceID = fmt.Sprintf("%d:%d", task.ID, task.NextRunAt.UnixNano())
		if _, err = tx.ExecContext(ctx, `INSERT INTO tuka_schedule_occurrences(occurrence,owner,task,at,status) VALUES(?,?,?,?,?)`, task.OccurrenceID, task.UserID, task.ID, formatTimeText(runAt), StatusRunning); err != nil {
			return nil, err
		}
		task.LastRunAt = &runAt
		task.NextRunAt = &next
		task.LastStatus = StatusRunning
		task.LastError = ""
		task.UpdatedAt = runAt
		if err = s.enqueue(tx, &task); err != nil {
			return nil, err
		}
		claimed = append(claimed, task)
	}
	if err := tx.Commit(); err != nil {
		return nil, fmt.Errorf("commit claimed scheduled tasks: %w", err)
	}
	return claimed, nil
}

func (s *Store) Finish(ctx context.Context, userID string, id int64, occurrence, status, lastError, sessionID string, finishedAt time.Time) error {
	_, err := s.finish(ctx, userID, id, occurrence, status, lastError, sessionID, finishedAt)
	return err
}

// Distinguish a committed late occurrence from a duplicate completion. Both
// leave the current task untouched and return ErrNotFound through Finish.
func (s *Store) finish(ctx context.Context, userID string, id int64, occurrence, status, lastError, sessionID string, finishedAt time.Time) (bool, error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return false, err
	}
	defer tx.Rollback()
	res, err := tx.ExecContext(ctx, `UPDATE tuka_schedule_occurrences SET status=?,sid=? WHERE occurrence=? AND task=? AND owner=? AND status=?`, status, sessionID, occurrence, id, userID, StatusRunning)
	if err != nil {
		return false, err
	}
	if n, _ := res.RowsAffected(); n != 1 {
		return false, ErrNotFound
	}
	result, err := tx.ExecContext(ctx, `
		UPDATE tuka_scheduled_tasks SET
			last_status = ?, last_error = ?, last_session_id = ?, updated_at = ?
		WHERE user_id = ? AND id = ? AND ?=(SELECT occurrence FROM tuka_schedule_occurrences WHERE owner=? AND task=? ORDER BY rowid DESC LIMIT 1)`,
		status, truncateError(lastError), sessionID, formatTimeText(finishedAt), userID, id, occurrence, userID, id)
	if err != nil {
		return false, fmt.Errorf("finish scheduled task: %w", err)
	}
	affected, err := result.RowsAffected()
	if err != nil {
		return false, fmt.Errorf("finish scheduled task: %w", err)
	}
	if affected == 0 {
		if err = tx.Commit(); err != nil {
			return false, err
		}
		return true, ErrNotFound
	}
	err = tx.Commit()
	return err == nil, err
}

func (s *Store) ClaimManual(ctx context.Context, userID string, id int64, now time.Time) (Task, error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return Task{}, fmt.Errorf("begin claim manual scheduled task: %w", err)
	}
	defer func() { _ = tx.Rollback() }()
	task, err := scanTask(tx.QueryRowContext(ctx, `
		SELECT id, user_id, name, prompt, schedule_kind, time_of_day, weekday, timezone,
			enabled, last_run_at, next_run_at, last_status, last_error, last_session_id,
			created_at, updated_at
		FROM tuka_scheduled_tasks
		WHERE user_id = ? AND id = ?`, userID, id))
	if err != nil {
		return Task{}, err
	}
	staleBefore := now.Add(-runningLeaseAfter)
	if task.LastStatus == StatusRunning && task.LastRunAt != nil && !task.LastRunAt.Before(staleBefore) {
		return Task{}, ErrAlreadyRunning
	}
	runAt := now.UTC()
	if _, err := tx.ExecContext(ctx, `
		UPDATE tuka_scheduled_tasks SET
			last_run_at = ?, last_status = ?, last_error = '', updated_at = ?
		WHERE id = ?`, formatTimeText(runAt), StatusRunning, formatTimeText(runAt), task.ID); err != nil {
		return Task{}, fmt.Errorf("claim manual scheduled task: %w", err)
	}
	task.OccurrenceID = uuid.NewString()
	if _, err = tx.ExecContext(ctx, `INSERT INTO tuka_schedule_occurrences(occurrence,owner,task,at,status) VALUES(?,?,?,?,?)`, task.OccurrenceID, task.UserID, task.ID, formatTimeText(runAt), StatusRunning); err != nil {
		return Task{}, err
	}
	task.LastRunAt = &runAt
	task.LastStatus = StatusRunning
	task.LastError = ""
	task.UpdatedAt = runAt
	if err = s.enqueue(tx, &task); err != nil {
		return Task{}, err
	}
	if err := tx.Commit(); err != nil {
		return Task{}, fmt.Errorf("commit manual scheduled task: %w", err)
	}
	return task, nil
}

type rowScanner interface {
	Scan(dest ...any) error
}

func scanTask(row rowScanner) (Task, error) {
	var (
		task      Task
		weekday   sql.NullInt64
		lastRun   sql.NullString
		nextRun   sql.NullString
		createdAt string
		updatedAt string
		enabled   int
	)
	err := row.Scan(
		&task.ID, &task.UserID, &task.Name, &task.Prompt, &task.Kind, &task.TimeOfDay, &weekday,
		&task.Timezone, &enabled, &lastRun, &nextRun, &task.LastStatus, &task.LastError,
		&task.LastSession, &createdAt, &updatedAt,
	)
	if errors.Is(err, sql.ErrNoRows) {
		return Task{}, ErrNotFound
	}
	if err != nil {
		return Task{}, fmt.Errorf("load scheduled task: %w", err)
	}
	task.Enabled = enabled != 0
	if weekday.Valid {
		value := int(weekday.Int64)
		task.Weekday = &value
	}
	if lastRun.Valid && lastRun.String != "" {
		if parsed, parseErr := parseTimeText(lastRun.String); parseErr == nil {
			task.LastRunAt = &parsed
		}
	}
	if nextRun.Valid && nextRun.String != "" {
		if parsed, parseErr := parseTimeText(nextRun.String); parseErr == nil {
			task.NextRunAt = &parsed
		}
	}
	if parsed, parseErr := parseTimeText(createdAt); parseErr == nil {
		task.CreatedAt = parsed
	}
	if parsed, parseErr := parseTimeText(updatedAt); parseErr == nil {
		task.UpdatedAt = parsed
	}
	return task, nil
}

func formatTimeText(t time.Time) string {
	return t.UTC().Format("2006-01-02T15:04:05.000000000Z")
}

func parseTimeText(raw string) (time.Time, error) {
	if parsed, err := time.Parse("2006-01-02T15:04:05.000000000Z", raw); err == nil {
		return parsed.UTC(), nil
	}
	parsed, err := time.Parse(time.RFC3339Nano, raw)
	return parsed.UTC(), err
}

func weekdayValue(weekday *int) any {
	if weekday == nil {
		return nil
	}
	return *weekday
}

func nullableTimeText(value *time.Time) any {
	if value == nil {
		return nil
	}
	return formatTimeText(*value)
}

func boolToInt(value bool) int {
	if value {
		return 1
	}
	return 0
}

func truncateError(value string) string {
	runes := []rune(value)
	if len(runes) > 1024 {
		return string(runes[:1024])
	}
	return value
}

func (s *Store) enqueue(tx *sql.Tx, t *Task) error {
	if s.Runs == nil {
		return nil
	}
	b, e := json.Marshal(t)
	if e != nil {
		return e
	}
	r, e := s.Runs.EnqueueScheduleTx(tx, sessionrun.Key{App: s.App, User: t.UserID}, t.OccurrenceID, b)
	if e != nil {
		return e
	}
	t.Pending = []PendingOccurrence{{ID: t.OccurrenceID, Session: r.Session, State: "queued"}}
	_, e = tx.Exec(`UPDATE tuka_schedule_occurrences SET sid=? WHERE occurrence=?`, r.Session, t.OccurrenceID)
	return e
}
