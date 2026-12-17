package sessioncatalog

import (
	"context"
	"database/sql"
	"fmt"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/glebarez/sqlite"
)

func TestNavigationFilteringAndPinnedPagination(t *testing.T) {
	db, err := sql.Open(sqlite.DriverName, ":memory:")
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = db.Close() }()
	_, err = db.Exec(`PRAGMA foreign_keys=ON;CREATE TABLE sessions(app_name TEXT,user_id TEXT,id TEXT,state TEXT,update_time TIMESTAMP,PRIMARY KEY(app_name,user_id,id));CREATE TABLE events(app_name TEXT,user_id TEXT,session_id TEXT);`)
	if err != nil {
		t.Fatal(err)
	}
	ctx := context.Background()
	if err := Migrate(ctx, db); err != nil {
		t.Fatal(err)
	}
	store, err := New(db)
	if err != nil {
		t.Fatal(err)
	}
	now := time.Now().UTC().Truncate(time.Millisecond)
	newer := now.Add(time.Minute)
	yes := true
	for id, at := range map[string]time.Time{"old": now, "new": newer} {
		if _, err = db.Exec(`INSERT INTO sessions VALUES('app','me',?,'{}',?)`, id, at); err != nil {
			t.Fatal(err)
		}
	}
	if err = store.UpdateNavigation(ctx, "app", "me", "old", NavigationPatch{Pinned: &yes}); err != nil {
		t.Fatal(err)
	}
	query := Query{AppName: "app", UserID: "me", Limit: 1, Navigation: &NavigationFilter{}}
	first, err := store.List(ctx, query)
	if err != nil || !first.HasMore || first.Items[0].ID != "old" {
		t.Fatalf("first: %+v %v", first, err)
	}
	query.After = &Cursor{Pinned: true, UpdatedAt: now, ID: "old"}
	next, err := store.List(ctx, query)
	if err != nil || len(next.Items) != 1 || next.Items[0].ID != "new" {
		t.Fatalf("next: %+v %v", next, err)
	}
	query.After = nil
	query.Limit = 2
	query.Navigation.UnreadOnly = true
	for _, step := range []struct {
		at     time.Time
		unread bool
	}{{now, true}, {newer, false}, {now, false}} {
		if err := store.UpdateNavigation(ctx, "app", "me", "new", NavigationPatch{ReadThrough: &step.at}); err != nil {
			t.Fatal(err)
		}
		page, err := store.List(ctx, query)
		if err != nil {
			t.Fatal(err)
		}
		if (len(page.Items) == 2) != step.unread {
			t.Fatalf("%s: %+v", step.at, page)
		}
	}
	if _, err = db.Exec(`UPDATE sessions SET update_time=? WHERE id='new'`, newer.Add(time.Second)); err != nil {
		t.Fatal(err)
	}
	page, err := store.List(ctx, query)
	if err != nil || len(page.Items) != 2 {
		t.Fatalf("new activity: %+v %v", page, err)
	}
	if _, err = db.Exec(`DELETE FROM sessions`); err != nil {
		t.Fatal(err)
	}
	var n int
	if err = db.QueryRow(`SELECT COUNT(*) FROM session_navigation`).Scan(&n); err != nil || n != 0 {
		t.Fatalf("orphan rows: %d, %v", n, err)
	}
}

func TestPinnedFilteringPaginationAndExplicitUnread(t *testing.T) {
	db, err := sql.Open(sqlite.DriverName, ":memory:")
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = db.Close() }()
	if _, err = db.Exec(`PRAGMA foreign_keys=ON;CREATE TABLE sessions(app_name TEXT,user_id TEXT,id TEXT,state TEXT,update_time TIMESTAMP,PRIMARY KEY(app_name,user_id,id));CREATE TABLE events(app_name TEXT,user_id TEXT,session_id TEXT);`); err != nil {
		t.Fatal(err)
	}
	ctx := context.Background()
	if err := Migrate(ctx, db); err != nil {
		t.Fatal(err)
	}
	store, err := New(db)
	if err != nil {
		t.Fatal(err)
	}
	base := time.Date(2026, 12, 11, 8, 0, 0, 0, time.UTC)
	for index, id := range []string{"plain-new", "pinned-new", "plain-old", "pinned-old"} {
		at := base.Add(time.Duration(4-index) * time.Minute)
		if _, err := db.Exec(`INSERT INTO sessions VALUES('app','me',?,'{}',?)`, id, at); err != nil {
			t.Fatal(err)
		}
	}
	yes, no := true, false
	for _, id := range []string{"pinned-new", "pinned-old"} {
		if err := store.UpdateNavigation(ctx, "app", "me", id, NavigationPatch{Pinned: &yes}); err != nil {
			t.Fatal(err)
		}
	}
	for pinned, want := range map[bool][]string{
		true:  {"pinned-new", "pinned-old"},
		false: {"plain-new", "plain-old"},
	} {
		filter := pinned
		query := Query{
			AppName: "app", UserID: "me", Limit: 1,
			Navigation: &NavigationFilter{Pinned: &filter},
		}
		var got []string
		for {
			page, err := store.List(ctx, query)
			if err != nil {
				t.Fatal(err)
			}
			for _, item := range page.Items {
				got = append(got, item.ID)
			}
			if !page.HasMore {
				break
			}
			last := page.Items[len(page.Items)-1]
			query.After = &Cursor{Pinned: last.Pinned, UpdatedAt: last.UpdatedAt, ID: last.ID}
		}
		if !slices.Equal(got, want) {
			t.Fatalf("pinned=%v: got %v, want %v", pinned, got, want)
		}
		query.After = nil
		// Use the actual oldest item as boundary; a reverse page returns the newest.
		oldest, err := store.List(ctx, Query{AppName: "app", UserID: "me", Limit: 2, Navigation: query.Navigation})
		if err != nil || len(oldest.Items) != 2 {
			t.Fatal(err)
		}
		last := oldest.Items[1]
		query.Before = &Cursor{Pinned: pinned, ID: last.ID, UpdatedAt: last.UpdatedAt}
		page, err := store.List(ctx, query)
		if err != nil || len(page.Items) != 1 || page.Items[0].ID != want[0] {
			t.Fatalf("reverse: %+v %v", page, err)
		}
		query.Before.Pinned = !pinned
		page, err = store.List(ctx, query)
		if err != nil || page.HasMore != pinned || (len(page.Items) > 0) != pinned {
			t.Fatalf("cross partition: %+v %v", page, err)
		}
	}

	readAt := base.Add(4 * time.Minute)
	if err := store.UpdateNavigation(ctx, "app", "me", "plain-new", NavigationPatch{ReadThrough: &readAt}); err != nil {
		t.Fatal(err)
	}
	assertUnread := func(want bool) {
		t.Helper()
		page, err := store.List(ctx, Query{
			AppName: "app", UserID: "me", Limit: 10,
			Navigation: &NavigationFilter{UnreadOnly: true},
		})
		if err != nil {
			t.Fatal(err)
		}
		got := slices.ContainsFunc(page.Items, func(item Item) bool { return item.ID == "plain-new" })
		if got != want {
			t.Fatalf("plain-new unread presence = %v, want %v; page=%+v", got, want, page)
		}
	}
	assertUnread(false)
	if err := store.UpdateNavigation(ctx, "app", "me", "plain-new", NavigationPatch{Unread: &yes}); err != nil {
		t.Fatal(err)
	}
	assertUnread(true)
	if err := store.UpdateNavigation(ctx, "app", "me", "plain-new", NavigationPatch{Unread: &no}); err != nil {
		t.Fatal(err)
	}
	assertUnread(false)

	var before int64
	if err := db.QueryRow(`SELECT read_ms FROM session_navigation WHERE id='plain-new'`).Scan(&before); err != nil {
		t.Fatal(err)
	}
	if err := store.UpdateNavigation(ctx, "app", "me", "plain-new", NavigationPatch{Pinned: &yes}); err != nil {
		t.Fatal(err)
	}
	if err := store.UpdateNavigation(ctx, "app", "me", "plain-new", NavigationPatch{Archived: &yes}); err != nil {
		t.Fatal(err)
	}
	var after int64
	if err := db.QueryRow(`SELECT read_ms FROM session_navigation WHERE id='plain-new'`).Scan(&after); err != nil {
		t.Fatal(err)
	}
	if before != after {
		t.Fatalf("read_ms changed on navigation-only update: %d -> %d", before, after)
	}
	if err := store.UpdateNavigation(ctx, "app", "me", "plain-new", NavigationPatch{Unread: &yes, ReadThrough: &readAt}); err == nil {
		t.Fatal("expected unread/readThrough conflict")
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
		{"weixin-empty", `{"title":"微信空会话","source":"weixin"}`, -3 * time.Minute},
		{"weixin-meta-empty", `{"title":"微信新会话","source":"weixin","weixinEmpty":true}`, -3*time.Minute - 30*time.Second},
		{"weixin-used", `{"title":"微信对话","source":"weixin"}`, -4 * time.Minute},
	} {
		if _, err := db.Exec(insert, "tuke", "owner", row.id, row.state, now.Add(row.delta)); err != nil {
			t.Fatal(err)
		}
	}
	for _, id := range []string{"feishu-used", "weixin-meta-empty", "weixin-used"} {
		if _, err := db.Exec(
			`INSERT INTO events (app_name, user_id, session_id) VALUES (?, ?, ?)`,
			"tuke", "owner", id,
		); err != nil {
			t.Fatal(err)
		}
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
	wxVisible, err := store.List(context.Background(), Query{
		AppName: "tuke", UserID: "owner", Source: "weixin", Limit: 10,
	})
	if err != nil {
		t.Fatal(err)
	}
	if got := ids(wxVisible.Items); len(got) != 1 || got[0] != "weixin-used" {
		t.Fatalf("visible Weixin sessions = %#v", got)
	}
	wxWithEmpty, err := store.List(context.Background(), Query{
		AppName: "tuke", UserID: "owner", Source: "weixin", Limit: 10, IncludeEmptyFeishu: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	if got := ids(wxWithEmpty.Items); len(got) != 3 || got[0] != "weixin-empty" || got[1] != "weixin-meta-empty" || got[2] != "weixin-used" {
		t.Fatalf("Weixin sessions including empty = %#v", got)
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
	defer func() { _ = rows.Close() }()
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
	defer func() { _ = db.Close() }()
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

func TestListIdleCandidatesFiltersWindowArchiveScheduleAndEmpty(t *testing.T) {
	ctx := t.Context()
	db, err := sql.Open(sqlite.DriverName, "file:idle-candidates?mode=memory&cache=shared")
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = db.Close() }()
	if _, err := db.Exec(`
		PRAGMA foreign_keys=ON;
		CREATE TABLE sessions (app_name TEXT, user_id TEXT, id TEXT, state TEXT, update_time TIMESTAMP, PRIMARY KEY(app_name,user_id,id));
		CREATE TABLE events (app_name TEXT, user_id TEXT, session_id TEXT);
	`); err != nil {
		t.Fatal(err)
	}
	if err := Migrate(ctx, db); err != nil {
		t.Fatal(err)
	}
	store, err := New(db)
	if err != nil {
		t.Fatal(err)
	}

	now := time.Date(2026, 12, 9, 15, 0, 0, 0, time.UTC)
	rows := []struct {
		user, id, state string
		activity        time.Time
		hasEvent        bool
		archived        bool
	}{
		{"local", "eligible-newer", fmt.Sprintf(`{"modelProvider":"openai","%s":%d}`, ActivityTimeStateKey, now.Add(-25*time.Minute).UnixMilli()), now.Add(-25 * time.Minute), true, false},
		{"local", "eligible-newer-z", `{"modelProvider":"openai"}`, now.Add(-25 * time.Minute), true, false},
		{"feishu:u1", "eligible-newer", `{"modelProvider":"gemini","source":"feishu"}`, now.Add(-25 * time.Minute), true, false},
		{"feishu:u1", "eligible-older", fmt.Sprintf(`{"modelProvider":"gemini","source":"feishu","%s":%d}`, ActivityTimeStateKey, now.Add(-45*time.Minute).UnixMilli()), now.Add(-45 * time.Minute), true, false},
		{"local", "too-fresh", fmt.Sprintf(`{"modelProvider":"openai","%s":%d}`, ActivityTimeStateKey, now.Add(-5*time.Minute).UnixMilli()), now.Add(-5 * time.Minute), true, false},
		{"local", "too-old", fmt.Sprintf(`{"modelProvider":"openai","%s":%d}`, ActivityTimeStateKey, now.Add(-3*time.Hour).UnixMilli()), now.Add(-3 * time.Hour), true, false},
		{"local", "archived-one", fmt.Sprintf(`{"modelProvider":"openai","%s":%d}`, ActivityTimeStateKey, now.Add(-30*time.Minute).UnixMilli()), now.Add(-30 * time.Minute), true, true},
		{"local", "schedule-one", fmt.Sprintf(`{"modelProvider":"openai","source":"schedule","%s":%d}`, ActivityTimeStateKey, now.Add(-30*time.Minute).UnixMilli()), now.Add(-30 * time.Minute), true, false},
		{"local", "empty-one", fmt.Sprintf(`{"modelProvider":"openai","%s":%d}`, ActivityTimeStateKey, now.Add(-30*time.Minute).UnixMilli()), now.Add(-30 * time.Minute), false, false},
	}
	for _, row := range rows {
		if _, err := db.Exec(`INSERT INTO sessions VALUES('tuka',?,?,?,?)`, row.user, row.id, row.state, row.activity); err != nil {
			t.Fatal(err)
		}
		if row.hasEvent {
			if _, err := db.Exec(`INSERT INTO events VALUES('tuka',?,?)`, row.user, row.id); err != nil {
				t.Fatal(err)
			}
		}
		if row.archived {
			yes := true
			if err := store.UpdateNavigation(ctx, "tuka", row.user, row.id, NavigationPatch{Archived: &yes}); err != nil {
				t.Fatal(err)
			}
		}
	}

	minAt, maxAt := now.Add(-2*time.Hour), now.Add(-20*time.Minute)
	got, err := store.ListIdleCandidates(ctx, "tuka", minAt, maxAt, nil, 10)
	if err != nil {
		t.Fatal(err)
	}
	want := []IdleCandidate{
		{UserID: "local", SessionID: "eligible-newer-z", Model: "openai", ActivityAt: now.Add(-25 * time.Minute)},
		{UserID: "local", SessionID: "eligible-newer", Model: "openai", ActivityAt: now.Add(-25 * time.Minute)},
		{UserID: "feishu:u1", SessionID: "eligible-newer", Model: "gemini", Source: "feishu", ActivityAt: now.Add(-25 * time.Minute)},
		{UserID: "feishu:u1", SessionID: "eligible-older", Model: "gemini", Source: "feishu", ActivityAt: now.Add(-45 * time.Minute)},
	}
	if !slices.Equal(got, want) {
		t.Fatalf("unexpected idle candidates: %+v", got)
	}
	var after *IdleCursor
	for _, candidate := range want {
		page, err := store.ListIdleCandidates(ctx, "tuka", minAt, maxAt, after, 1)
		if err != nil || len(page) != 1 || page[0] != candidate {
			t.Fatalf("page after %+v = %+v, %v, want %+v", after, page, err, candidate)
		}
		after = &IdleCursor{ActivityAt: candidate.ActivityAt, UserID: candidate.UserID, SessionID: candidate.SessionID}
	}
	if page, err := store.ListIdleCandidates(ctx, "tuka", minAt, maxAt, after, 1); err != nil || len(page) != 0 {
		t.Fatalf("page after the last candidate = %+v, %v", page, err)
	}
}

func TestCatalogProductionQueryPlans(t *testing.T) {
	db, err := sql.Open(sqlite.DriverName, ":memory:")
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	_, err = db.Exec(`CREATE TABLE sessions(app_name TEXT,user_id TEXT,id TEXT,state TEXT,update_time TIMESTAMP,PRIMARY KEY(app_name,user_id,id));CREATE TABLE events(app_name TEXT,user_id TEXT,session_id TEXT,timestamp TIMESTAMP,id TEXT);CREATE INDEX idx_events_app_user_session_ts_id ON events(app_name,user_id,session_id,timestamp DESC,id DESC)`)
	if err != nil {
		t.Fatal(err)
	}
	// Older child sessions already contain the link. Migration must make it
	// searchable without copying legacy parent events or rewriting history.
	if _, err = db.Exec(`INSERT INTO sessions (app_name,user_id,id,state) VALUES
		('child','u','old-run','{"subagent_run":{"parent_app_name":"a","parent_user_id":"u","parent_session_id":"chat","parent_call_id":"call"}}')`); err != nil {
		t.Fatal(err)
	}
	if err = Migrate(t.Context(), db); err != nil {
		t.Fatal(err)
	}
	store, err := New(db)
	if err != nil {
		t.Fatal(err)
	}
	links, err := store.SubagentSessions(t.Context(), "a", "u", "chat")
	if err != nil || len(links) != 1 || links[0].SessionID != "old-run" || links[0].ParentCallID != "call" {
		t.Fatalf("existing child: %+v %v", links, err)
	}
	for _, index := range []string{ActivityIndexName, IdleIndexName, subagentParentIndex} {
		pinned := false
		q, args := pageSQL(Query{AppName: "a", UserID: "u", Limit: 20, Navigation: &NavigationFilter{Pinned: &pinned}})
		switch index {
		case IdleIndexName:
			q, args = idleSQL("a", time.Unix(1, 0), time.Unix(2, 0), nil, 32)
		case subagentParentIndex:
			q, args = subagentSessionsSQL, []any{"u", "a", "chat", "u"}
		}
		rows, err := db.Query("EXPLAIN QUERY PLAN "+q, args...)
		if err != nil {
			t.Fatal(err)
		}
		var plan string
		for rows.Next() {
			var id, parent, unused int
			var detail string
			if err = rows.Scan(&id, &parent, &unused, &detail); err != nil {
				t.Fatal(err)
			}
			plan += detail + "\n"
		}
		rows.Close()
		if err = rows.Err(); err != nil {
			t.Fatal(err)
		}
		t.Log(plan)
		if !strings.Contains(plan, index) || strings.Contains(plan, "TEMP B-TREE FOR ORDER BY") {
			t.Fatalf("%s: %s", index, plan)
		}
	}
}
