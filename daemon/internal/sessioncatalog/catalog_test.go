package sessioncatalog

import (
	"context"
	"database/sql"
	"fmt"
	"strings"
	"testing"
	"time"

	"github.com/glebarez/sqlite"
)

func TestListFiltersStarredSessions(t *testing.T) {
	db, err := sql.Open(sqlite.DriverName, "file:starred-catalog?mode=memory&cache=shared")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = db.Close() })
	if _, err := db.Exec(`
 		CREATE TABLE sessions (
 			app_name TEXT, user_id TEXT, id TEXT, state TEXT, update_time TIMESTAMP
 		);
 		CREATE TABLE events (
 			app_name TEXT, user_id TEXT, session_id TEXT
 		);
 	`); err != nil {
		t.Fatal(err)
	}
	now := time.Date(2026, 8, 29, 12, 0, 0, 0, time.UTC)
	insert := `INSERT INTO sessions (app_name, user_id, id, state, update_time) VALUES (?, ?, ?, ?, ?)`
	for _, row := range []struct {
		id    string
		state string
		delta time.Duration
	}{
		{"plain", `{"title":"普通对话"}`, 0},
		{"star-bool", `{"title":"收藏对话","starred":true}`, -time.Minute},
		{"star-one", `{"title":"数字收藏","starred":1}`, -2 * time.Minute},
		{"star-false", `{"title":"取消收藏","starred":false}`, -3 * time.Minute},
	} {
		if _, err := db.Exec(insert, "tuke", "owner", row.id, row.state, now.Add(row.delta)); err != nil {
			t.Fatal(err)
		}
	}

	store, err := New(db)
	if err != nil {
		t.Fatal(err)
	}
	all, err := store.List(context.Background(), Query{AppName: "tuke", UserID: "owner", Limit: 10})
	if err != nil {
		t.Fatal(err)
	}
	if got := ids(all.Items); len(got) != 4 || got[0] != "plain" {
		t.Fatalf("all = %#v", all.Items)
	}
	if !all.Items[1].Starred || !all.Items[2].Starred || all.Items[0].Starred || all.Items[3].Starred {
		t.Fatalf("starred flags = %#v", all.Items)
	}

	starred, err := store.List(context.Background(), Query{AppName: "tuke", UserID: "owner", Limit: 10, StarredOnly: true})
	if err != nil {
		t.Fatal(err)
	}
	if got := ids(starred.Items); len(got) != 2 || got[0] != "star-bool" || got[1] != "star-one" {
		t.Fatalf("starred = %#v", starred.Items)
	}

	search, err := store.List(context.Background(), Query{AppName: "tuke", UserID: "owner", Title: "数字", Limit: 10, StarredOnly: true})
	if err != nil {
		t.Fatal(err)
	}
	if got := ids(search.Items); len(got) != 1 || got[0] != "star-one" {
		t.Fatalf("search = %#v", search.Items)
	}
}

func TestListFiltersSourceAndCanIncludeEmptyFeishuSessions(t *testing.T) {
	db, err := sql.Open(sqlite.DriverName, "file:source-catalog?mode=memory&cache=shared")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = db.Close() })
	if _, err := db.Exec(`
		CREATE TABLE sessions (
			app_name TEXT, user_id TEXT, id TEXT, state TEXT, update_time TIMESTAMP
		);
		CREATE TABLE events (
			app_name TEXT, user_id TEXT, session_id TEXT
		);
	`); err != nil {
		t.Fatal(err)
	}
	now := time.Date(2026, 8, 29, 12, 0, 0, 0, time.UTC)
	insert := `INSERT INTO sessions (app_name, user_id, id, state, update_time) VALUES (?, ?, ?, ?, ?)`
	for _, row := range []struct {
		id, state string
		delta     time.Duration
	}{
		{"web", `{"title":"网页"}`, 0},
		{"feishu-empty", `{"title":"飞书空会话","source":"feishu"}`, -time.Minute},
		{"feishu-used", `{"title":"飞书对话","source":"feishu"}`, -2 * time.Minute},
	} {
		if _, err := db.Exec(insert, "tuke", "owner", row.id, row.state, now.Add(row.delta)); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := db.Exec(
		`INSERT INTO events (app_name, user_id, session_id) VALUES (?, ?, ?)`,
		"tuke", "owner", "feishu-used",
	); err != nil {
		t.Fatal(err)
	}

	store, err := New(db)
	if err != nil {
		t.Fatal(err)
	}
	visible, err := store.List(context.Background(), Query{
		AppName: "tuke", UserID: "owner", Source: "feishu", Limit: 10,
	})
	if err != nil {
		t.Fatal(err)
	}
	if got := ids(visible.Items); len(got) != 1 || got[0] != "feishu-used" {
		t.Fatalf("visible Feishu sessions = %#v", got)
	}
	withEmpty, err := store.List(context.Background(), Query{
		AppName: "tuke", UserID: "owner", Source: "feishu", Limit: 10, IncludeEmptyFeishu: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	if got := ids(withEmpty.Items); len(got) != 2 || got[0] != "feishu-empty" || got[1] != "feishu-used" {
		t.Fatalf("Feishu sessions including empty = %#v", got)
	}
	first, err := store.List(context.Background(), Query{
		AppName: "tuke", UserID: "owner", Source: "feishu",
		Limit: 1, IncludeEmptyFeishu: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	second, err := store.List(context.Background(), Query{
		AppName: "tuke", UserID: "owner", Source: "feishu",
		Limit: 1, After: cursorFor(first.Items[0]), IncludeEmptyFeishu: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	if got := ids(second.Items); len(got) != 1 || got[0] != "feishu-used" || second.HasMore {
		t.Fatalf("second Feishu page = %#v", second)
	}
	previous, err := store.List(context.Background(), Query{
		AppName: "tuke", UserID: "owner", Source: "feishu",
		Limit: 1, Before: cursorFor(second.Items[0]), IncludeEmptyFeishu: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	if got := ids(previous.Items); len(got) != 1 || got[0] != "feishu-empty" || previous.HasMore {
		t.Fatalf("previous Feishu page = %#v", previous)
	}
}

func TestListCursorPaginationRemainsStableWhenNewSessionsArrive(t *testing.T) {
	db, err := sql.Open(sqlite.DriverName, "file:cursor-catalog?mode=memory&cache=shared")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = db.Close() })
	if _, err := db.Exec(`
		CREATE TABLE sessions (
			app_name TEXT, user_id TEXT, id TEXT, state TEXT, update_time TIMESTAMP
		);
		CREATE TABLE events (
			app_name TEXT, user_id TEXT, session_id TEXT
		);
	`); err != nil {
		t.Fatal(err)
	}
	base := time.Date(2026, 8, 29, 12, 0, 0, 0, time.UTC)
	insert := `INSERT INTO sessions (app_name, user_id, id, state, update_time) VALUES (?, ?, ?, ?, ?)`
	for index, id := range []string{"a", "b", "c", "d"} {
		if _, err := db.Exec(insert, "tuke", "owner", id, `{"source":"feishu"}`, base.Add(-time.Duration(index)*time.Minute)); err != nil {
			t.Fatal(err)
		}
	}

	store, err := New(db)
	if err != nil {
		t.Fatal(err)
	}
	first, err := store.List(context.Background(), Query{
		AppName: "tuke", UserID: "owner", Source: "feishu", Limit: 2, IncludeEmptyFeishu: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	if got := ids(first.Items); len(got) != 2 || got[0] != "a" || got[1] != "b" || !first.HasMore {
		t.Fatalf("first page = %#v", first)
	}
	if _, err := db.Exec(insert, "tuke", "owner", "new", `{"source":"feishu"}`, base.Add(time.Minute)); err != nil {
		t.Fatal(err)
	}

	second, err := store.List(context.Background(), Query{
		AppName: "tuke", UserID: "owner", Source: "feishu", Limit: 2,
		After: cursorFor(first.Items[len(first.Items)-1]), IncludeEmptyFeishu: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	if got := ids(second.Items); len(got) != 2 || got[0] != "c" || got[1] != "d" || second.HasMore {
		t.Fatalf("second page after insertion = %#v", second)
	}
	previous, err := store.List(context.Background(), Query{
		AppName: "tuke", UserID: "owner", Source: "feishu", Limit: 2,
		Before: cursorFor(second.Items[0]), IncludeEmptyFeishu: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	if got := ids(previous.Items); len(got) != 2 || got[0] != "a" || got[1] != "b" || !previous.HasMore {
		t.Fatalf("previous page after insertion = %#v", previous)
	}
}

func TestListRejectsBothCursorDirections(t *testing.T) {
	db, err := sql.Open(sqlite.DriverName, "file:invalid-cursors?mode=memory&cache=shared")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = db.Close() })
	store, err := New(db)
	if err != nil {
		t.Fatal(err)
	}
	cursor := &Cursor{UpdatedAt: time.Now(), ID: "session"}
	_, err = store.List(context.Background(), Query{
		AppName: "tuke", UserID: "owner", Limit: 1, After: cursor, Before: cursor,
	})
	if err == nil || !strings.Contains(err.Error(), "mutually exclusive") {
		t.Fatalf("both cursor directions error = %v", err)
	}
}

func TestListSortsByConversationActivityInsteadOfMetadataUpdate(t *testing.T) {
	db, err := sql.Open(sqlite.DriverName, "file:activity-catalog?mode=memory&cache=shared")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = db.Close() })
	if _, err := db.Exec(`
		CREATE TABLE sessions (
			app_name TEXT, user_id TEXT, id TEXT, state TEXT, update_time TIMESTAMP
		);
		CREATE TABLE events (
			app_name TEXT, user_id TEXT, session_id TEXT
		);
	`); err != nil {
		t.Fatal(err)
	}
	base := time.Date(2026, 8, 29, 12, 0, 0, 0, time.UTC)
	insert := `INSERT INTO sessions (app_name, user_id, id, state, update_time) VALUES (?, ?, ?, ?, ?)`
	if _, err := db.Exec(insert, "tuke", "owner", "recent-conversation",
		`{"title":"最近对话","`+ActivityTimeStateKey+`":`+fmt.Sprint(base.Add(2*time.Minute).UnixMilli())+`}`,
		base.Add(2*time.Minute)); err != nil {
		t.Fatal(err)
	}
	if _, err := db.Exec(insert, "tuke", "owner", "old-but-just-starred",
		`{"title":"旧对话","starred":true,"`+ActivityTimeStateKey+`":`+fmt.Sprint(base.UnixMilli())+`}`,
		base.Add(3*time.Minute)); err != nil {
		t.Fatal(err)
	}

	store, err := New(db)
	if err != nil {
		t.Fatal(err)
	}
	page, err := store.List(context.Background(), Query{AppName: "tuke", UserID: "owner", Limit: 10})
	if err != nil {
		t.Fatal(err)
	}
	if got := ids(page.Items); len(got) != 2 || got[0] != "recent-conversation" || got[1] != "old-but-just-starred" {
		t.Fatalf("activity order = %#v", page.Items)
	}
	if !page.Items[1].UpdatedAt.Equal(base) {
		t.Fatalf("old conversation activity = %s, want %s", page.Items[1].UpdatedAt, base)
	}
}

func TestMigrateCreatesActivityIndexUsedForOrdering(t *testing.T) {
	db, err := sql.Open(sqlite.DriverName, "file:activity-index?mode=memory&cache=shared")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = db.Close() })
	if _, err := db.Exec(`
		CREATE TABLE sessions (
			app_name TEXT, user_id TEXT, id TEXT, state TEXT, update_time TIMESTAMP,
			PRIMARY KEY (app_name, user_id, id)
		)
	`); err != nil {
		t.Fatal(err)
	}
	if err := Migrate(context.Background(), db); err != nil {
		t.Fatal(err)
	}
	if err := Migrate(context.Background(), db); err != nil {
		t.Fatalf("second migration must be idempotent: %v", err)
	}

	var definition string
	if err := db.QueryRow(
		`SELECT sql FROM sqlite_master WHERE type = 'index' AND name = ?`, ActivityIndexName,
	).Scan(&definition); err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(definition, ActivityTimeStateKey) {
		t.Fatalf("activity index definition = %q", definition)
	}

	rows, err := db.Query(`EXPLAIN QUERY PLAN
		SELECT id FROM sessions
		WHERE app_name = ? AND user_id = ?
		ORDER BY `+activityTimeExpression+` DESC, id DESC
		LIMIT ?`, "tuke", "owner", 20)
	if err != nil {
		t.Fatal(err)
	}
	defer rows.Close()
	plan := ""
	for rows.Next() {
		var id, parent, unused int
		var detail string
		if err := rows.Scan(&id, &parent, &unused, &detail); err != nil {
			t.Fatal(err)
		}
		plan += detail + "\n"
	}
	if err := rows.Err(); err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(plan, ActivityIndexName) || strings.Contains(plan, "USE TEMP B-TREE") {
		t.Fatalf("query plan does not use activity index:\n%s", plan)
	}
}

func ids(items []Item) []string {
	result := make([]string, 0, len(items))
	for _, item := range items {
		result = append(result, item.ID)
	}
	return result
}

func cursorFor(item Item) *Cursor {
	return &Cursor{UpdatedAt: item.UpdatedAt, ID: item.ID}
}

func TestProjectFilterAppliesBeforePagination(t *testing.T) {
	db, err := sql.Open(sqlite.DriverName, "file:project-filter?mode=memory&cache=shared")
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	if _, err := db.Exec(`CREATE TABLE sessions (app_name TEXT,user_id TEXT,id TEXT,state TEXT,update_time TIMESTAMP); CREATE TABLE events (app_name TEXT,user_id TEXT,session_id TEXT);`); err != nil {
		t.Fatal(err)
	}
	for _, row := range []struct{ id, state string }{{"a", `{"projectId":"a"}`}, {"b", `{"projectId":"b"}`}, {"legacy", `{}`}} {
		if _, err := db.Exec(`INSERT INTO sessions VALUES ('app','user',?,?,?)`, row.id, row.state, time.Now()); err != nil {
			t.Fatal(err)
		}
	}
	store, err := New(db)
	if err != nil {
		t.Fatal(err)
	}
	for _, project := range []string{"a", "b", ""} {
		page, err := store.List(context.Background(), Query{AppName: "app", UserID: "user", Limit: 1, ProjectID: project, FilterProject: true})
		if err != nil {
			t.Fatal(err)
		}
		if len(page.Items) != 1 || page.HasMore || page.Items[0].ProjectID != project {
			t.Fatalf("project %q: %#v", project, page)
		}
	}
}
