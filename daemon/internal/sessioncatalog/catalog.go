package sessioncatalog

import (
	"context"
	"database/sql"
	"fmt"
	"strings"
	"time"
)

const defaultTitle = "新任务"

// ActivityTimeStateKey is the product-level conversation activity timestamp.
// ADK's update_time also advances for metadata StateDelta events; keeping the
// last real conversation activity in session state lets product lists retain
// their expected order while all mutations still use SessionService.AppendEvent.
const ActivityTimeStateKey = "_tukeActivityAtUnixMilli"

// ActivityIndexName is versioned because SQLite's IF NOT EXISTS only compares
// names, not index definitions. Increment the suffix whenever the indexed
// expression or column order changes.
const ActivityIndexName = "idx_sessions_catalog_activity_v1"

const activityTimeExpression = `COALESCE(
	CAST(json_extract(state, '$.` + ActivityTimeStateKey + `') AS INTEGER),
	CAST(strftime('%s', update_time) AS INTEGER) * 1000 + CAST(substr(strftime('%f', update_time), 4, 3) AS INTEGER)
)`

// Cursor is a stable sort key used as either page boundary.
type Cursor struct {
	UpdatedAt time.Time
	ID        string
}

type Query struct {
	AppName       string
	UserID        string
	Source        string
	Title         string
	Limit         int
	After         *Cursor
	Before        *Cursor
	StarredOnly   bool
	ProjectID     string
	FilterProject bool
	// IncludeEmptyFeishu is reserved for channel-side session selection.
	// Product lists keep hiding zero-event /new placeholders by default.
	IncludeEmptyFeishu bool
}

type Item struct {
	ProjectID string
	ID        string
	Title     string
	Source    string
	Model     string
	UpdatedAt time.Time
	Starred   bool
}

type Page struct {
	Items   []Item
	HasMore bool
}

// Store implements the product-level pagination missing from ADK's generic
// SessionService. It reads only the sessions table and never loads events.
type Store struct {
	db *sql.DB
}

func New(db *sql.DB) (*Store, error) {
	if db == nil {
		return nil, fmt.Errorf("session catalog database is required")
	}
	return &Store{db: db}, nil
}

// Migrate installs product-owned schema additions after ADK/GORM has migrated
// its tables. It is safe to call at every startup: an existing index only
// requires a sqlite_schema lookup, while a missing index is rebuilt before the
// HTTP server starts accepting traffic.
func Migrate(ctx context.Context, db *sql.DB) error {
	if db == nil {
		return fmt.Errorf("session catalog database is required")
	}
	statement := `CREATE INDEX IF NOT EXISTS ` + ActivityIndexName + `
		ON sessions (app_name, user_id, ` + activityTimeExpression + ` DESC, id DESC)`
	if _, err := db.ExecContext(ctx, statement); err != nil {
		return fmt.Errorf("create session activity index: %w", err)
	}
	return nil
}

func (s *Store) List(ctx context.Context, query Query) (Page, error) {
	if strings.TrimSpace(query.AppName) == "" || strings.TrimSpace(query.UserID) == "" {
		return Page{}, fmt.Errorf("app name and user id are required")
	}
	if query.Limit <= 0 {
		return Page{}, fmt.Errorf("limit must be positive")
	}
	if query.After != nil && query.Before != nil {
		return Page{}, fmt.Errorf("after and before cursors are mutually exclusive")
	}

	const titleExpression = `COALESCE(NULLIF(TRIM(CAST(json_extract(state, '$.title') AS TEXT)), ''), '` + defaultTitle + `')`
	const projectExpression = `COALESCE(CAST(json_extract(state, '$.projectId') AS TEXT), '')`
	const modelExpression = `COALESCE(NULLIF(TRIM(CAST(json_extract(state, '$.modelProvider') AS TEXT)), ''), '')`
	const sourceExpression = `COALESCE(NULLIF(TRIM(CAST(json_extract(state, '$.source') AS TEXT)), ''), '')`
	const starredExpression = `CASE WHEN json_extract(state, '$.starred') = 1 OR lower(CAST(json_extract(state, '$.starred') AS TEXT)) IN ('true', '1') THEN 1 ELSE 0 END`
	statement := `
		WITH candidates AS (
			SELECT id, ` + projectExpression + ` AS project_id, ` + activityTimeExpression + ` AS activity_time, ` + titleExpression + ` AS title, ` + modelExpression + ` AS model, ` + sourceExpression + ` AS source, ` + starredExpression + ` AS starred
			FROM sessions
			WHERE app_name = ? AND user_id = ?`
	args := []any{query.AppName, query.UserID}
	if query.FilterProject {
		statement += ` AND ` + projectExpression + ` = ?`
		args = append(args, query.ProjectID)
	}
	source := strings.TrimSpace(query.Source)
	if source != "" {
		statement += ` AND ` + sourceExpression + ` = ?`
		args = append(args, source)
	}
	if !query.IncludeEmptyFeishu {
		statement += `
				AND (` + sourceExpression + ` <> 'feishu' OR EXISTS (
					SELECT 1 FROM events
					WHERE events.app_name = sessions.app_name
						AND events.user_id = sessions.user_id
						AND events.session_id = sessions.id
				))`
	}
	if query.After != nil {
		statement += ` AND (` + activityTimeExpression + ` < ? OR (` + activityTimeExpression + ` = ? AND id < ?))`
		activityMillis := query.After.UpdatedAt.UnixMilli()
		args = append(args, activityMillis, activityMillis, query.After.ID)
	}
	if query.Before != nil {
		statement += ` AND (` + activityTimeExpression + ` > ? OR (` + activityTimeExpression + ` = ? AND id > ?))`
		activityMillis := query.Before.UpdatedAt.UnixMilli()
		args = append(args, activityMillis, activityMillis, query.Before.ID)
	}
	order := `DESC`
	if query.Before != nil {
		order = `ASC`
	}
	statement += `
		)
		SELECT id, title, model, source, activity_time, starred, project_id
		FROM candidates
		WHERE (? = '' OR instr(lower(title), lower(?)) > 0)
			AND (? = 0 OR starred = 1)
		ORDER BY activity_time ` + order + `, id ` + order + `
		LIMIT ?`
	title := strings.TrimSpace(query.Title)
	starredOnly := 0
	if query.StarredOnly {
		starredOnly = 1
	}
	args = append(args, title, title, starredOnly, query.Limit+1)

	rows, err := s.db.QueryContext(ctx, statement, args...)
	if err != nil {
		return Page{}, fmt.Errorf("query session page: %w", err)
	}
	defer rows.Close()

	items := make([]Item, 0, query.Limit+1)
	for rows.Next() {
		var item Item
		var activityMillis int64
		var starred int
		if err := rows.Scan(&item.ID, &item.Title, &item.Model, &item.Source, &activityMillis, &starred, &item.ProjectID); err != nil {
			return Page{}, fmt.Errorf("scan session page: %w", err)
		}
		item.UpdatedAt = time.UnixMilli(activityMillis).UTC()
		item.Starred = starred != 0
		items = append(items, item)
	}
	if err := rows.Err(); err != nil {
		return Page{}, fmt.Errorf("iterate session page: %w", err)
	}
	hasMore := len(items) > query.Limit
	if hasMore {
		items = items[:query.Limit]
	}
	if query.Before != nil {
		for left, right := 0, len(items)-1; left < right; left, right = left+1, right-1 {
			items[left], items[right] = items[right], items[left]
		}
	}
	return Page{Items: items, HasMore: hasMore}, nil
}
