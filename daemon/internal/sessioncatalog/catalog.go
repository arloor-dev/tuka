package sessioncatalog

import (
	"context"
	"database/sql"
	"fmt"
	"strings"
	"time"

	"google.golang.org/adk/v2/session"
)

const defaultTitle = "新任务"

const (
	SourceFeishu   = "feishu"
	SourceWeixin   = "weixin"
	SourceSchedule = "schedule"
)

// ReducedToolSource identifies the reduced tool profile by creation source, never
// by the transport of the current turn. Missing/unknown sources are not eligible.
func ReducedToolSource(s session.Session) string {
	if s != nil {
		raw, _ := s.State().Get("source")
		source, _ := raw.(string)
		source = strings.TrimSpace(source)
		switch source {
		case SourceFeishu, SourceWeixin, SourceSchedule:
			return source
		}
	}
	return ""
}

// IsEmptyChannel recognizes /new placeholders even after a model
// change has already added metadata events. Always use the creator's flag.
func IsEmptyChannel(s session.Session) bool {
	source := ReducedToolSource(s)
	if source == "" || source == SourceSchedule {
		return false
	}
	raw, _ := s.State().Get(source + "Empty")
	if empty, ok := raw.(bool); ok {
		return empty
	}
	return s.Events().Len() == 0
}

// InitChannelTurn prepares the first message's state delta. A placeholder may
// have been created on the other channel; its original identity must survive.
func InitChannelTurn(state map[string]any, placeholder session.Session) {
	source, _ := state["source"].(string)
	if placeholder != nil {
		source = ReducedToolSource(placeholder)
		delete(state, "source")
		delete(state, "createdAt")
	}
	state[source+"Empty"] = false
}

// ActivityTimeStateKey is the product-level conversation activity timestamp.
// ADK's update_time also advances for metadata StateDelta events; keeping the
// last real conversation activity in session state lets product lists retain
// their expected order. Display-only title updates leave both timestamps alone.
const ActivityTimeStateKey = "_tukeActivityAtUnixMilli"

// ActivityIndexName is versioned because SQLite's IF NOT EXISTS only compares
// names, not index definitions. Increment the suffix whenever the indexed
// expression or column order changes.
const ActivityIndexName = "idx_sessions_catalog_activity_v1"

// IdleIndexName orders idle candidates across all users of one app.
const IdleIndexName = "idx_sessions_idle_activity_v1"

const subagentParentIndex = "idx_sessions_subagent_parent_v1"

const (
	// SideChatStateKey stores side-chat fork metadata inside session state JSON.
	SideChatStateKey    = "side_chat"
	sideChatParentIndex = "idx_sessions_side_chat_parent_v1"
)

const activityTimeExpression = `COALESCE(
	CAST(json_extract(state, '$.` + ActivityTimeStateKey + `') AS INTEGER),
	CAST(strftime('%s', update_time) AS INTEGER) * 1000 + CAST(substr(strftime('%f', update_time), 4, 3) AS INTEGER)
)`

// Cursor is a stable sort key used as either page boundary.
type Cursor struct {
	Pinned    bool
	UpdatedAt time.Time
	ID        string
}

type Query struct {
	AppName          string
	UserID           string
	Source           string
	ReducedToolsOnly bool // Restrict channel pickers before pagination.
	Title            string
	Limit            int
	After            *Cursor
	Before           *Cursor
	Navigation       *NavigationFilter
	ProjectID        string
	FilterProject    bool
	// IncludeEmptyFeishu is reserved for channel-side session selection.
	// Product lists keep hiding zero-event /new placeholders by default.
	IncludeEmptyFeishu bool
}

// Channel pickers omit Navigation and retain activity-only ordering.
type NavigationFilter struct {
	UnreadOnly bool
	Archived   bool
	Pinned     *bool
}

type NavigationPatch struct {
	Pinned      *bool      `json:"pinned"`
	Archived    *bool      `json:"archived"`
	ReadThrough *time.Time `json:"readThrough"`
	Unread      *bool      `json:"unread"`
}

type Item struct {
	ProjectID                string
	ID                       string
	Title                    string
	Source                   string
	Model                    string
	UpdatedAt                time.Time
	Pinned, Archived, Unread bool
}

type Page struct {
	Items   []Item
	HasMore bool
}

// SideChatItem summarizes one forked side-chat session belonging to a parent session.
type SideChatItem struct {
	ID               string
	ParentSessionID  string
	Title            string
	Model            string
	UpdatedAt        time.Time
	ForkAfterEventID string
	ForkTurnCount    int
	Unread           bool
}

// IdleCandidate identifies one non-archived, non-empty session whose latest
// conversational activity falls inside an idle compaction window.
type IdleCandidate struct {
	UserID     string
	SessionID  string
	Model      string
	Source     string
	ActivityAt time.Time
}

// IdleCursor marks the last candidate in a page ordered newest first.
type IdleCursor struct {
	ActivityAt time.Time
	UserID     string
	SessionID  string
}

// Store implements the product-level pagination missing from ADK's generic
// SessionService. Desktop navigation flags are independent of chat history.
type Store struct {
	reader *sql.DB
	db     *sql.DB
}

func New(db *sql.DB) (*Store, error) {
	return NewWithReader(db, db)
}

func NewWithReader(db, reader *sql.DB) (*Store, error) {
	if reader == nil {
		return nil, fmt.Errorf("reader is required")
	}
	if db == nil {
		return nil, fmt.Errorf("session catalog database is required")
	}
	return &Store{reader: reader, db: db}, nil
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
	if _, err := db.ExecContext(ctx, `CREATE INDEX IF NOT EXISTS `+IdleIndexName+` ON sessions (app_name, `+activityTimeExpression+` DESC, user_id DESC, id DESC)`); err != nil {
		return fmt.Errorf("create idle activity index: %w", err)
	}
	// The child already owns the durable link, including for older databases.
	// Avoid a second write to the running parent's ADK event stream.
	if _, err := db.ExecContext(ctx, `CREATE INDEX IF NOT EXISTS `+subagentParentIndex+`
		ON sessions (user_id, json_extract(state,'$.subagent_run.parent_app_name'),
			json_extract(state,'$.subagent_run.parent_session_id'),
			json_extract(state,'$.subagent_run.started_at'), id)
		WHERE json_extract(state,'$.subagent_run.parent_session_id') IS NOT NULL`); err != nil {
		return fmt.Errorf("create subagent parent index: %w", err)
	}
	if _, err := db.ExecContext(ctx, `CREATE INDEX IF NOT EXISTS `+sideChatParentIndex+`
		ON sessions (app_name, user_id, json_extract(state,'$.side_chat.parentSessionId'), `+activityTimeExpression+` DESC, id DESC)
		WHERE json_extract(state,'$.side_chat.parentSessionId') IS NOT NULL`); err != nil {
		return fmt.Errorf("create side chat parent index: %w", err)
	}
	_, err := db.ExecContext(ctx, `CREATE TABLE IF NOT EXISTS session_navigation (
        app_name TEXT NOT NULL, user_id TEXT NOT NULL, id TEXT NOT NULL,
        pinned INTEGER NOT NULL DEFAULT 0, archived INTEGER NOT NULL DEFAULT 0, read_ms INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (app_name, user_id, id),
        FOREIGN KEY (app_name, user_id, id) REFERENCES sessions(app_name, user_id, id) ON DELETE CASCADE
    )`)
	return err
}

// SubagentSession identifies an execution even when the parent tool never
// returned a response. The child session ID is the run ID.
type SubagentSession struct {
	AppName, SessionID, ParentInvocationID, ParentCallID string
}

const subagentSessionsSQL = `SELECT app_name, id,
		COALESCE(json_extract(state,'$.subagent_run.parent_invocation_id'),''),
		COALESCE(json_extract(state,'$.subagent_run.parent_call_id'),'')
		FROM sessions WHERE user_id=? AND json_extract(state,'$.subagent_run.parent_app_name')=?
		AND json_extract(state,'$.subagent_run.parent_session_id')=?
		AND json_extract(state,'$.subagent_run.parent_user_id')=?
		ORDER BY json_extract(state,'$.subagent_run.started_at'), id`

// SubagentSessions looks up durable run records independently of parent history.
func (s *Store) SubagentSessions(ctx context.Context, app, user, id string) ([]SubagentSession, error) {
	rows, err := s.reader.QueryContext(ctx, subagentSessionsSQL, user, app, id, user)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var runs []SubagentSession
	for rows.Next() {
		var run SubagentSession
		if err := rows.Scan(&run.AppName, &run.SessionID, &run.ParentInvocationID, &run.ParentCallID); err != nil {
			return nil, err
		}
		runs = append(runs, run)
	}
	return runs, rows.Err()
}

const sideChatsSQL = `SELECT s.id,
		COALESCE(NULLIF(TRIM(CAST(json_extract(s.state, '$.title') AS TEXT)), ''), '侧边会话'),
		COALESCE(NULLIF(TRIM(CAST(json_extract(s.state, '$.modelProvider') AS TEXT)), ''), ''),
		` + activityTimeExpression + ` AS activity_time,
		COALESCE(CAST(json_extract(s.state, '$.side_chat.forkAfterEventId') AS TEXT), ''),
		COALESCE(CAST(json_extract(s.state, '$.side_chat.forkTurnCount') AS INTEGER), 0),
		(` + activityTimeExpression + ` > COALESCE(n.read_ms, 0))
	FROM sessions s
	LEFT JOIN session_navigation n ON n.app_name = s.app_name AND n.user_id = s.user_id AND n.id = s.id
	WHERE s.app_name = ? AND s.user_id = ?
		AND json_extract(s.state, '$.side_chat.parentSessionId') = ?
	ORDER BY activity_time DESC, s.id DESC`

// ListSideChats returns forked side-chat sessions linked to a parent session, newest first.
func (s *Store) ListSideChats(ctx context.Context, appName, userID, parentSessionID string) ([]SideChatItem, error) {
	if strings.TrimSpace(appName) == "" || strings.TrimSpace(userID) == "" || strings.TrimSpace(parentSessionID) == "" {
		return nil, nil
	}
	rows, err := s.reader.QueryContext(ctx, sideChatsSQL, appName, userID, parentSessionID)
	if err != nil {
		return nil, fmt.Errorf("query side chats: %w", err)
	}
	defer func() { _ = rows.Close() }()
	items := make([]SideChatItem, 0, 4)
	for rows.Next() {
		var item SideChatItem
		var activityMillis int64
		item.ParentSessionID = parentSessionID
		if err := rows.Scan(
			&item.ID,
			&item.Title,
			&item.Model,
			&activityMillis,
			&item.ForkAfterEventID,
			&item.ForkTurnCount,
			&item.Unread,
		); err != nil {
			return nil, fmt.Errorf("scan side chat: %w", err)
		}
		item.UpdatedAt = time.UnixMilli(activityMillis).UTC()
		items = append(items, item)
	}
	return items, rows.Err()
}

// UpdateNavigation neither appends a chat event nor locks a running turn. A late
// read receipt must not acknowledge newer activity or regress a newer receipt.
func (s *Store) UpdateNavigation(ctx context.Context, app, user, id string, patch NavigationPatch) error {
	if patch.Unread != nil && patch.ReadThrough != nil {
		return fmt.Errorf("unread and readThrough are mutually exclusive")
	}
	var seen *int64
	if patch.ReadThrough != nil {
		ms := patch.ReadThrough.UnixMilli()
		seen = &ms
	}
	readMode := 0
	if patch.Unread != nil {
		if *patch.Unread {
			readMode = 1
		} else {
			readMode = 2
		}
	}
	result, err := s.db.ExecContext(ctx, `INSERT INTO session_navigation(app_name,user_id,id,pinned,archived,read_ms)
        SELECT app_name,user_id,id,COALESCE(?,0),COALESCE(?,0),
            CASE
                WHEN ? = 1 THEN 0
                WHEN ? = 2 THEN `+activityTimeExpression+`
                ELSE MIN(COALESCE(?,0),`+activityTimeExpression+`)
            END
        FROM sessions WHERE app_name=? AND user_id=? AND id=?
        ON CONFLICT(app_name,user_id,id) DO UPDATE SET
            pinned=COALESCE(?,pinned),
            archived=COALESCE(?,archived),
            read_ms=CASE
                WHEN ? = 1 THEN 0
                ELSE MAX(read_ms,excluded.read_ms)
            END`,
		patch.Pinned, patch.Archived, readMode, readMode, seen,
		app, user, id,
		patch.Pinned, patch.Archived, readMode)
	if err != nil {
		return err
	}
	n, err := result.RowsAffected()
	if err == nil && n == 0 {
		return sql.ErrNoRows
	}
	return err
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

	statement, args := pageSQL(query)
	rows, err := s.reader.QueryContext(ctx, statement, args...)
	if err != nil {
		return Page{}, fmt.Errorf("query session page: %w", err)
	}
	defer func() { _ = rows.Close() }()

	items := make([]Item, 0, query.Limit+1)
	for rows.Next() {
		var item Item
		var activityMillis int64
		if err := rows.Scan(&item.ID, &item.Title, &item.Model, &item.Source, &activityMillis, &item.ProjectID, &item.Pinned, &item.Archived, &item.Unread); err != nil {
			return Page{}, fmt.Errorf("scan session page: %w", err)
		}
		item.UpdatedAt = time.UnixMilli(activityMillis).UTC()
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

// ListIdleCandidates returns non-archived, non-empty sessions for appName
// whose conversation activity timestamp falls within [minActivityAt, maxActivityAt],
// ordered newest-first so recently idle sessions (closest to prompt-cache expiry)
// are processed first.
func (s *Store) ListIdleCandidates(ctx context.Context, appName string, minActivityAt, maxActivityAt time.Time, after *IdleCursor, limit int) ([]IdleCandidate, error) {
	if strings.TrimSpace(appName) == "" {
		return nil, fmt.Errorf("app name is required")
	}
	if limit <= 0 {
		return nil, fmt.Errorf("limit must be positive")
	}
	if maxActivityAt.Before(minActivityAt) {
		return nil, nil
	}
	statement, args := idleSQL(appName, minActivityAt, maxActivityAt, after, limit)
	rows, err := s.reader.QueryContext(ctx, statement, args...)
	if err != nil {
		return nil, fmt.Errorf("query idle compaction candidates: %w", err)
	}
	defer func() { _ = rows.Close() }()
	candidates := make([]IdleCandidate, 0, min(limit, 32))
	for rows.Next() {
		var item IdleCandidate
		var activityMillis int64
		if err := rows.Scan(&item.UserID, &item.SessionID, &item.Model, &item.Source, &activityMillis); err != nil {
			return nil, fmt.Errorf("scan idle compaction candidate: %w", err)
		}
		item.ActivityAt = time.UnixMilli(activityMillis).UTC()
		candidates = append(candidates, item)
	}
	if err := rows.Err(); err != nil {
		return nil, fmt.Errorf("iterate idle compaction candidates: %w", err)
	}
	return candidates, nil
}

func pageSQL(query Query) (string, []any) {
	const titleExpression = `COALESCE(NULLIF(TRIM(CAST(json_extract(state, '$.title') AS TEXT)), ''), '` + defaultTitle + `')`
	const projectExpression = `COALESCE(CAST(json_extract(state, '$.projectId') AS TEXT), '')`
	const modelExpression = `COALESCE(NULLIF(TRIM(CAST(json_extract(state, '$.modelProvider') AS TEXT)), ''), '')`
	const sourceExpression = `COALESCE(NULLIF(TRIM(CAST(json_extract(state, '$.source') AS TEXT)), ''), '')`
	flags, from := `0 AS pinned, 0 AS archived, 0 AS read_ms`, "sessions"
	if query.Navigation != nil {
		flags = `COALESCE(n.pinned,0) AS pinned, COALESCE(n.archived,0) AS archived, COALESCE(n.read_ms,0) AS read_ms`
		from = `sessions LEFT JOIN session_navigation n USING (app_name,user_id,id)`
		if pinned := query.Navigation.Pinned; pinned != nil && *pinned {
			// CROSS JOIN with USING fixes SQLite's loop order for sparse pins:
			// filter navigation rows before probing sessions by primary key.
			from = `session_navigation n CROSS JOIN sessions USING (app_name,user_id,id)`
		}
	}
	statement := `WITH candidates AS (
        SELECT id, ` + projectExpression + ` AS project_id, ` + activityTimeExpression + ` AS activity_time, ` + titleExpression + ` AS title, ` + modelExpression + ` AS model, ` + sourceExpression + ` AS source, ` + flags + `
        FROM ` + from + ` WHERE app_name = ? AND user_id = ?
            AND json_extract(state, '$.side_chat.parentSessionId') IS NULL`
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
	if query.ReducedToolsOnly {
		statement += ` AND ` + sourceExpression + ` IN (?, ?, ?)`
		args = append(args, SourceFeishu, SourceWeixin, SourceSchedule)
	}
	if !query.IncludeEmptyFeishu {
		statement += `
				AND COALESCE(json_extract(state, '$.feishuEmpty'), 0) <> 1
				AND COALESCE(json_extract(state, '$.weixinEmpty'), 0) <> 1
				AND (` + sourceExpression + ` NOT IN ('feishu', 'weixin') OR EXISTS (
					SELECT 1 FROM events
					WHERE events.app_name = sessions.app_name
						AND events.user_id = sessions.user_id
						AND events.session_id = sessions.id
				))`
	}
	statement += `) SELECT id,title,model,source,activity_time,project_id,pinned,archived,(activity_time > read_ms)
        FROM candidates WHERE (? = '' OR instr(lower(title),lower(?)) > 0)`
	title := strings.TrimSpace(query.Title)
	args = append(args, title, title)
	if nav := query.Navigation; nav != nil {
		statement += ` AND archived = ?`
		args = append(args, nav.Archived)
		if nav.UnreadOnly {
			statement += ` AND activity_time > read_ms`
		}
		if nav.Pinned != nil {
			statement += ` AND pinned = ?`
			args = append(args, *nav.Pinned)
		}
	}
	cursor, cmp, order := query.After, "<", " DESC"
	if query.Before != nil {
		cursor, cmp, order = query.Before, ">", " ASC"
	}
	if cursor != nil {
		if nav := query.Navigation; nav != nil && (nav.Pinned == nil || cursor.Pinned != *nav.Pinned) {
			statement += ` AND (pinned,activity_time,id) ` + cmp + ` (?,?,?)`
			args = append(args, cursor.Pinned)
		} else {
			statement += ` AND (activity_time,id) ` + cmp + ` (?,?)`
		}
		args = append(args, cursor.UpdatedAt.UnixMilli(), cursor.ID)
	}
	statement += ` ORDER BY `
	// A fixed partition needs only the activity index, not a temporary sort on the joined column.
	if query.Navigation != nil && query.Navigation.Pinned == nil {
		statement += `pinned` + order + `,`
	}
	statement += `activity_time` + order + `,id` + order + ` LIMIT ?`
	args = append(args, query.Limit+1)

	return statement, args
}

func idleSQL(appName string, minActivityAt, maxActivityAt time.Time, after *IdleCursor, limit int) (string, []any) {
	const modelExpression = `COALESCE(NULLIF(TRIM(CAST(json_extract(s.state, '$.modelProvider') AS TEXT)), ''), '')`
	const sourceExpression = `COALESCE(NULLIF(TRIM(CAST(json_extract(s.state, '$.source') AS TEXT)), ''), '')`
	statement := `SELECT s.user_id, s.id, ` + modelExpression + ` AS model, ` + sourceExpression + ` AS source, ` + activityTimeExpression + ` AS activity_time
		FROM sessions s
		LEFT JOIN session_navigation n ON n.app_name = s.app_name AND n.user_id = s.user_id AND n.id = s.id
		WHERE s.app_name = ?
			AND json_extract(s.state, '$.side_chat.parentSessionId') IS NULL
			AND COALESCE(n.archived, 0) = 0
			AND ` + sourceExpression + ` <> 'schedule'
			AND ` + activityTimeExpression + ` >= ?
			AND ` + activityTimeExpression + ` <= ?
			AND EXISTS (
				SELECT 1 FROM events e
				WHERE e.app_name = s.app_name
					AND e.user_id = s.user_id
					AND e.session_id = s.id
			)`
	args := []any{appName, minActivityAt.UnixMilli(), maxActivityAt.UnixMilli()}
	if after != nil {
		statement += ` AND (` + activityTimeExpression + `, s.user_id, s.id) < (?, ?, ?)`
		args = append(args, after.ActivityAt.UnixMilli(), after.UserID, after.SessionID)
	}
	statement += ` ORDER BY activity_time DESC, s.user_id DESC, s.id DESC LIMIT ?`
	return statement, append(args, limit)
}
