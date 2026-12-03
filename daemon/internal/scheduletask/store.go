package scheduletask

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"time"
)

// Store persists scheduled tasks in the local SQLite database.
type Store struct {
	db *sql.DB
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
	for _, stmt := range []string{createTableStatement, createUserIndex, createDueIndex} {
		if _, err := db.ExecContext(ctx, stmt); err != nil {
			return fmt.Errorf("migrate tuka_scheduled_tasks: %w", err)
		}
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
	return tasks, nil
}

func (s *Store) Get(ctx context.Context, userID string, id int64) (Task, error) {
	return scanTask(s.db.QueryRowContext(ctx, `
		SELECT id, user_id, name, prompt, schedule_kind, time_of_day, weekday, timezone,
			enabled, last_run_at, next_run_at, last_status, last_error, last_session_id,
			created_at, updated_at
		FROM tuka_scheduled_tasks
		WHERE user_id = ? AND id = ?`, userID, id))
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
	result, err := s.db.ExecContext(ctx,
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
	return nil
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
		task.LastRunAt = &runAt
		task.NextRunAt = &next
		task.LastStatus = StatusRunning
		task.LastError = ""
		task.UpdatedAt = runAt
		claimed = append(claimed, task)
	}
	if err := tx.Commit(); err != nil {
		return nil, fmt.Errorf("commit claimed scheduled tasks: %w", err)
	}
	return claimed, nil
}

func (s *Store) Finish(ctx context.Context, userID string, id int64, status, lastError, sessionID string, finishedAt time.Time) error {
	result, err := s.db.ExecContext(ctx, `
		UPDATE tuka_scheduled_tasks SET
			last_status = ?, last_error = ?, last_session_id = ?, updated_at = ?
		WHERE user_id = ? AND id = ?`,
		status, truncateError(lastError), sessionID, formatTimeText(finishedAt), userID, id)
	if err != nil {
		return fmt.Errorf("finish scheduled task: %w", err)
	}
	affected, err := result.RowsAffected()
	if err != nil {
		return fmt.Errorf("finish scheduled task: %w", err)
	}
	if affected == 0 {
		return ErrNotFound
	}
	return nil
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
	task.LastRunAt = &runAt
	task.LastStatus = StatusRunning
	task.LastError = ""
	task.UpdatedAt = runAt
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
