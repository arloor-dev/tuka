package work

import (
	"database/sql"
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/artifact"
	"google.golang.org/adk/v2/plugin"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/database"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
	"gorm.io/driver/sqlite"
)

func TestFileBackedArtifacts(t *testing.T) {
	root := filepath.Join(t.TempDir(), "测试 data")

	ctx := t.Context()
	db, err := sql.Open(sqlite.DriverName, filepath.Join(t.TempDir(), "file.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	sessions, err := database.NewSessionService(sqlite.Dialector{Conn: db})
	if err != nil {
		t.Fatal(err)
	}
	if err := database.AutoMigrate(sessions); err != nil {
		t.Fatal(err)
	}
	store, err := NewArtifactService(ctx, root, db, db, artifact.InMemoryService(), false)
	if err != nil {
		t.Fatal(err)
	}
	f := store.Files("main", "owner", "a", true)
	restore, err := plugin.New(plugin.Config{Name: "restore", BeforeRunCallback: BeforeRun})
	if err != nil {
		t.Fatal(err)
	}
	tools, err := NewToolset()
	if err != nil {
		t.Fatal(err)
	}
	a, err := llmagent.New(llmagent.Config{
		Name:                 "main",
		Model:                &scriptModel{},
		Toolsets:             []tool.Toolset{tools},
		BeforeModelCallbacks: []llmagent.BeforeModelCallback{BeforeModel},
	})
	if err != nil {
		t.Fatal(err)
	}
	r, err := runner.New(runner.Config{ArtifactService: store, PluginConfig: runner.PluginConfig{Plugins: []*plugin.Plugin{restore}}, AppName: "main", Agent: a, SessionService: sessions, AutoCreateSession: true})
	if err != nil {
		t.Fatal(err)
	}
	run := f.Begin(ctx, nil)
	for ev, err := range r.Run(run, "owner", "a", genai.NewContentFromText("/plan design test", genai.RoleUser), agent.RunConfig{}) {
		if err != nil {
			t.Fatal(err)
		}
		if len(ev.Actions.ArtifactDelta) > 0 && len(f.eventCatalog("a", ev)) != 1 {
			t.Fatal("unpaired tracked delta")
		}
	}
	res, err := sessions.Get(ctx, &session.GetRequest{AppName: "main", UserID: "owner", SessionID: "a"})
	if err != nil {
		t.Fatal(err)
	}
	stored := res.Session
	c := f.Catalog(stored)
	if len(c) != 2 || c[0].ID != c[1].ID || c[0].File == c[1].File || c[0].Revision != 0 || c[1].Revision != 1 {
		t.Fatalf("bad catalog: %+v", c)
	}
	path := filepath.Join(f.root, c[0].ID, c[0].File)
	// The stored latest is v1. A turn retaining only v0 must not see v1
	// through either an explicit revision or the default-by-ID lookup.
	retained := turn{files: f, docs: c[:1]}
	if got, err := retained.lookup(ctx, ReadRequest{ID: c[0].ID}); err != nil || got.Revision != 0 || got.Title != "test" {
		t.Fatalf("retained version: %v, %v", got.Revision, err)
	}
	for _, req := range []ReadRequest{
		{ID: c[0].ID, Revision: new(int64(1))},
		{ID: c[0].ID, Revision: new(int64(-1))},
		{Revision: new(int64)},
		{Path: path, Revision: new(int64)},
		{ID: c[0].ID, Path: path},
		{ID: c[0].ID, Page: 1},
	} {
		if _, err := retained.lookup(ctx, req); err == nil {
			t.Fatalf("invalid or withdrawn lookup accepted: %+v", req)
		}
	}
	other := turn{files: store.Files("main", "owner", "b", true)}
	if _, err := other.lookup(ctx, ReadRequest{ID: c[0].ID}); err == nil {
		t.Fatal("different session read a plan by ID")
	}
	ref, err := other.lookup(ctx, ReadRequest{Path: path})
	if err != nil || ref.Title != "test" || ref.Modified || ref.Content != strings.Repeat("文", 5000) {
		t.Fatalf("bad cross session read: %+v err=%v", ref, err)
	}
	for _, forbidden := range []Files{NewFiles(root, "main", "owner", false), NewFiles(root, "main", "other", true)} {
		if _, err = forbidden.resolve(path); err == nil {
			t.Fatal("path exposed")
		}
	}

	// Externally modifying the file marks externally_modified but still allows reading and restore copy.
	path2 := filepath.Join(f.root, c[1].ID, c[1].File)
	if err = os.WriteFile(path2, []byte("changed"), 0600); err != nil {
		t.Fatal(err)
	}
	if r, err := other.lookup(ctx, ReadRequest{Path: path2}); err != nil || !r.Modified {
		t.Fatalf("modified file not marked: %+v err=%v", r, err)
	}
	if _, err = f.RestoreCopy(stored, c[1].ID, c[1].File, "forged"); err == nil {
		t.Fatal("forged recovery")
	}
	copyPath, err := f.RestoreCopy(stored, c[1].ID, c[1].File, strings.Repeat("改", 100))
	if err != nil || copyPath == path2 {
		t.Fatalf("restore failed: %q err=%v", copyPath, err)
	}
	if ref, err := other.lookup(ctx, ReadRequest{Path: copyPath}); err != nil || ref.Modified {
		t.Fatalf("invalid restored reference: %+v err=%v", ref, err)
	}

	// Compact only through the first write. Compaction must not hide either
	// persisted revision from the catalog or on-demand read_artifact lookups.
	events := stored.Events()
	marker := session.NewEvent(ctx, "compact")
	marker.Author = "model"
	for ev := range events.All() {
		if ev.Actions.StateDelta[versionKey] != nil {
			t.Fatal("unexpected duplicate state delta")
		}
		if n, ok := ev.Actions.ArtifactDelta[planName(c[0].ID)]; ok && n == 0 {
			marker.Actions.Compaction = &session.EventCompaction{
				StartTimestamp: events.At(0).Timestamp, EndTimestamp: ev.Timestamp,
				CompactedContent: genai.NewContentFromText("summary", genai.RoleModel),
			}
			break
		}
	}
	if marker.Actions.Compaction == nil {
		t.Fatal("missing v0 delta")
	}
	if err := sessions.AppendEvent(ctx, stored, marker); err != nil {
		t.Fatal(err)
	}
	reloaded, err := sessions.Get(ctx, &session.GetRequest{AppName: "main", UserID: "owner", SessionID: "a"})
	if err != nil {
		t.Fatal(err)
	}
	after := f.Begin(ctx, reloaded.Session)
	if len(current(after).docs) != 2 {
		t.Fatal("compaction hid the current artifact revision")
	}
	if page, err := current(after).lookup(ctx, ReadRequest{Page: 1}); err != nil || !strings.Contains(page.Content, c[1].ID+" v1") {
		t.Fatalf("compaction broke artifact catalog lookup: %+v err=%v", page, err)
	}
	if prev, err := current(after).lookup(ctx, ReadRequest{ID: c[0].ID, Revision: new(int64)}); err != nil || !strings.Contains(prev.Content, "文文") {
		t.Fatalf("compaction hid earlier artifact body: %+v err=%v", prev, err)
	}

	// Deleting session keeps published artifact files readable.
	if err = sessions.Delete(ctx, &session.DeleteRequest{AppName: "main", UserID: "owner", SessionID: "a"}); err != nil {
		t.Fatal(err)
	}
	if _, err = other.lookup(ctx, ReadRequest{Path: path}); err != nil {
		t.Fatal(err)
	}
}

func TestPublication(t *testing.T) {
	f := NewFiles(t.TempDir(), "app", "u", true)
	v, err := f.stage("", 1, Document{Type: "implementation_plan", Title: "title", Content: "# title\nbody"})
	if err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(f.root, v.ID, v.File)
	if _, err = f.resolve(path); err == nil {
		t.Fatal("uncommitted")
	}
	if err = f.commit(v); err != nil {
		t.Fatal(err)
	}
	meta, _ := os.ReadFile(path + ".json")
	if !json.Valid(meta) || strings.Contains(string(meta), "ticket") {
		t.Fatal("bad metadata")
	}
	r, err := f.read(v)
	if err != nil || r.Content != "# title\nbody" || r.Modified {
		t.Fatal(err)
	}
	if err = os.Rename(path, path+".bak"); err != nil {
		t.Fatal(err)
	}
	if err = os.Symlink(path+".bak", path); err == nil {
		if _, err = f.read(v); err == nil {
			t.Fatal("symlink")
		}
	}
}

func TestLegacyActiveWorkArtifactMigration(t *testing.T) {
	ctx := t.Context()
	f := NewFiles(t.TempDir(), "main", "owner", true)
	svc := session.InMemoryService()
	created, err := svc.Create(ctx, &session.CreateRequest{AppName: "main", UserID: "owner", SessionID: "legacy-s"})
	if err != nil {
		t.Fatal(err)
	}
	callEv := session.NewEvent(ctx, "inv-1")
	callEv.ID = "ev-call"
	callEv.Author = "assistant"
	callEv.Content = &genai.Content{
		Role: genai.RoleModel,
		Parts: []*genai.Part{{
			FunctionCall: &genai.FunctionCall{
				ID:   "c1",
				Name: "write_artifact",
				Args: map[string]any{"type": "implementation_plan", "title": "Legacy Plan", "content": "# Legacy\nBody"},
			},
		}},
	}
	if err = svc.AppendEvent(ctx, created.Session, callEv); err != nil {
		t.Fatal(err)
	}
	stateJSON, _ := json.Marshal(map[string]any{
		"work_id":       "legacy-work",
		"plan_revision": 1,
		"plan":          map[string]any{"type": "implementation_plan", "title": "Legacy Plan", "content": "# Legacy\nBody"},
	})
	resEv := session.NewEvent(ctx, "inv-1")
	resEv.ID = "ev-res"
	resEv.Author = "assistant"
	resEv.Actions.StateDelta = map[string]any{legacyStateKey: string(stateJSON)}
	resEv.Content = &genai.Content{
		Role: genai.RoleUser,
		Parts: []*genai.Part{{
			FunctionResponse: &genai.FunctionResponse{
				ID:       "c1",
				Name:     "write_artifact",
				Response: map[string]any{"work_id": "legacy-work", "revision": 1, "approval": "/approve 11111111-2222-4333-8444-555555555555"},
			},
		}},
	}
	if err = svc.AppendEvent(ctx, created.Session, resEv); err != nil {
		t.Fatal(err)
	}
	res, err := svc.Get(ctx, &session.GetRequest{AppName: "main", UserID: "owner", SessionID: "legacy-s"})
	if err != nil {
		t.Fatal(err)
	}
	cat := f.Catalog(res.Session)
	if len(cat) != 1 || cat[0].Title != "Legacy Plan" || cat[0].Revision != 1 {
		t.Fatalf("expected legacy artifact migrated into catalog, got %+v", cat)
	}
	projected := cat.ProjectResult(f, "ev-res", "c1", map[string]any{
		"work_id":  "legacy-work",
		"revision": 1,
		"approval": "/approve 11111111-2222-4333-8444-555555555555",
	})
	if projected["artifact_id"] != cat[0].ID || projected["file_path"] == nil || projected["approval"] != nil {
		t.Fatalf("unexpected legacy projection: %+v", projected)
	}
	readCtx := f.Begin(ctx, res.Session)
	readRes, err := readArtifact(requestContext{turn: current(readCtx)}, ReadRequest{})
	if err != nil || readRes.ID != cat[0].ID || readRes.Content != "# Legacy\nBody" {
		t.Fatalf("expected read_artifact() to find migrated legacy plan: %+v err=%v", readRes, err)
	}
}

func TestRunnerFailedAppendDoesNotPublish(t *testing.T) {
	dir := t.TempDir()
	s := testStore(t, dir)
	ctx := t.Context()
	sessions, err := database.NewSessionService(sqlite.Dialector{Conn: s.db})
	if err != nil {
		t.Fatal(err)
	}
	if err = database.AutoMigrate(sessions); err != nil {
		t.Fatal(err)
	}
	if _, err = s.db.Exec(`CREATE TRIGGER fail_response BEFORE INSERT ON events WHEN CAST(NEW.actions AS TEXT) LIKE '%tuka-plan-%' BEGIN SELECT RAISE(ABORT,'fixture_append_failure'); END`); err != nil {
		t.Fatal(err)
	}
	tools, err := NewToolset()
	if err != nil {
		t.Fatal(err)
	}
	ag, err := llmagent.New(llmagent.Config{Name: "main", Model: &scriptModel{}, Toolsets: []tool.Toolset{tools}, BeforeModelCallbacks: []llmagent.BeforeModelCallback{BeforeModel}})
	if err != nil {
		t.Fatal(err)
	}
	run, err := runner.New(runner.Config{AppName: "main", Agent: ag, SessionService: sessions, ArtifactService: s, AutoCreateSession: true})
	if err != nil {
		t.Fatal(err)
	}
	f := s.Files("main", "owner", "chat", true)
	var failed bool
	for _, err := range run.Run(f.Begin(ctx, nil), "owner", "chat", genai.NewContentFromText("test", genai.RoleUser), agent.RunConfig{}) {
		if err != nil {
			failed = strings.Contains(err.Error(), "fixture_append_failure")
			break
		}
	}
	if !failed {
		t.Fatal("missing injected append failure")
	}
	stored, err := sessions.Get(ctx, &session.GetRequest{AppName: "main", UserID: "owner", SessionID: "chat"})
	if err != nil || len(f.Catalog(stored.Session)) != 0 {
		t.Fatalf("unexpected published receipt: %v", err)
	}
	var raw string
	if err := s.db.QueryRow(`SELECT metadata FROM tuka_artifact_versions WHERE status='stored'`).Scan(&raw); err != nil {
		t.Fatal(err)
	}
	var v version
	if err := json.Unmarshal([]byte(raw), &v); err != nil {
		t.Fatal(err)
	}
	if _, err := f.resolve(filepath.Join(f.root, v.ID, v.File)); err == nil {
		t.Fatal("failed append exposed a path")
	}
}
