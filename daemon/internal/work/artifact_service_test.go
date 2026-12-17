package work

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"io/fs"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"testing"

	"github.com/glebarez/sqlite"
	"github.com/google/uuid"
	"google.golang.org/adk/v2/artifact"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

func testStore(t *testing.T, dir string) *ArtifactService {
	t.Helper()
	db, err := sql.Open(sqlite.DriverName, filepath.Join(dir, "artifacts.db")+"?_pragma=busy_timeout(5000)&_pragma=journal_mode(WAL)")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { db.Close() })
	db.SetMaxOpenConns(1)
	store, err := NewArtifactService(t.Context(), dir, db, db, artifact.InMemoryService(), false)
	if err != nil {
		t.Fatal(err)
	}
	return store
}

func TestArtifactAllocationRestartAndIsolation(t *testing.T) {
	dir := t.TempDir()
	one, two := testStore(t, dir), testStore(t, dir)
	doc := Document{ID: uuid.NewString(), Type: "implementation_plan", Title: "Title", Summary: "summary", Content: "body"}
	ctx := context.WithValue(t.Context(), saveKey{}, planSave{"app", "owner", "chat", doc, -1})
	req := &artifact.SaveRequest{AppName: "app", UserID: "owner", SessionID: "chat", FileName: planName(doc.ID), Part: genai.NewPartFromText(doc.Content), Version: 123}
	if _, err := one.Save(t.Context(), req); err == nil {
		t.Fatal("untrusted save")
	}
	var wg sync.WaitGroup
	for i := range 12 {
		svc := []*ArtifactService{one, two}[i%2]
		wg.Go(func() {
			if _, err := svc.Save(ctx, req); err != nil {
				t.Error(err)
			}
		})
	}
	wg.Wait()
	svc := testStore(t, dir)
	paused, err := NewArtifactService(ctx, dir, svc.db, svc.reader, artifact.InMemoryService(), true)
	if err != nil {
		t.Fatal(err)
	}
	if _, err = paused.Save(ctx, req); !errors.Is(err, errWritesPaused) {
		t.Fatalf("pause: %v", err)
	}
	if _, err = paused.Load(ctx, &artifact.LoadRequest{AppName: "app", UserID: "owner", SessionID: "chat", FileName: req.FileName}); err != nil {
		t.Fatal(err)
	}
	vs := &artifact.VersionsRequest{AppName: "app", UserID: "owner", SessionID: "chat", FileName: req.FileName}
	all, err := svc.Versions(ctx, vs)
	if err != nil || !slices.Equal(all.Versions, []int64{0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11}) {
		t.Fatalf("versions: %v %v", all, err)
	}
	read := artifact.LoadRequest{AppName: "app", UserID: "owner", SessionID: "chat", FileName: req.FileName}
	for _, n := range []*int64{nil, new(int64)} {
		read.Version = n
		loaded, err := svc.Load(ctx, &read)
		if err != nil || loaded.Part.Text != "body" {
			t.Fatalf("load %v %v", loaded, err)
		}
		got, err := svc.GetArtifactVersion(ctx, (*artifact.GetArtifactVersionRequest)(&read))
		if err != nil {
			t.Fatal(err)
		}
		m := got.ArtifactVersion
		want := int64(11)
		if n != nil {
			want = 0
		}
		if m.Version != want || m.CustomMetadata["title"] != "Title" || m.MimeType != "text/markdown" || m.CreateTime.IsZero() || strings.Contains(m.CanonicalURI, dir) {
			t.Fatalf("metadata: %+v", m)
		}
		for k, v := range m.CustomMetadata {
			if _, ok := v.(string); !ok {
				t.Fatalf("metadata %s: %T", k, v)
			}
		}
	}
	for _, bad := range []string{"user:" + req.FileName, "../" + req.FileName, "tuka-plan-x.md", strings.ToUpper(req.FileName)} {
		r := read
		r.FileName = bad
		if _, err := svc.Load(ctx, &r); err == nil {
			t.Error("invalid name accepted")
		}
	}
	for i := range 3 {
		r := read
		fields := []*string{&r.AppName, &r.UserID, &r.SessionID}
		*fields[i] = "other"
		if _, err := svc.Load(ctx, &r); !errors.Is(err, fs.ErrNotExist) {
			t.Fatalf("scope %d: %v", i, err)
		}
	}
	other := *req
	other.FileName = "other.txt"
	if _, err = svc.Save(ctx, &other); err != nil {
		t.Fatal(err)
	}
	list, err := svc.List(ctx, &artifact.ListRequest{AppName: "app", UserID: "owner", SessionID: "chat"})
	if err != nil || !slices.Equal(list.FileNames, []string{"other.txt", req.FileName}) {
		t.Fatalf("list: %+v %v", list, err)
	}
	read.Version = new(int64(-1))
	if _, err := svc.Load(ctx, &read); err == nil {
		t.Fatal("negative revision")
	}
	read.Version = new(int64(11))
	if err = svc.Delete(ctx, (*artifact.DeleteRequest)(&read)); err != nil {
		t.Fatal(err)
	}
	if _, err = svc.Load(ctx, &read); !errors.Is(err, fs.ErrNotExist) {
		t.Fatalf("deleted: %v", err)
	}
	if got, err := one.Save(ctx, req); err != nil || got.Version != 12 {
		t.Fatalf("reused deleted version %v %v", got, err)
	}
	read.Version = nil
	if err = svc.Delete(ctx, (*artifact.DeleteRequest)(&read)); err != nil {
		t.Fatal(err)
	}
	if _, err = svc.Load(ctx, &read); !errors.Is(err, fs.ErrNotExist) {
		t.Fatal(err)
	}
	if got, err := two.Save(ctx, req); err != nil || got.Version != 13 {
		t.Fatalf("reused after delete all: %v %v", got, err)
	}
}

func TestLegacyUpperBoundAndFailedPublication(t *testing.T) {
	dir := t.TempDir()
	s := testStore(t, dir)
	f := s.Files("app", "user", "s", true)
	doc := Document{ID: uuid.NewString(), Type: "implementation_plan", Title: "Plan", Content: "text"}
	ctx := context.WithValue(t.Context(), saveKey{}, planSave{"app", "user", "s", doc, 1})
	r := &artifact.SaveRequest{AppName: "app", UserID: "user", SessionID: "s", FileName: planName(doc.ID), Part: genai.NewPartFromText(doc.Content)}
	var retained *session.Event
	for n := int64(1); n <= 2; n++ {
		v, err := f.stage(doc.ID, n, doc)
		if err != nil || f.commit(v) != nil {
			t.Fatal(err)
		}
		if n == 1 {
			retained = session.NewEvent(ctx, "old")
			raw, _ := json.Marshal(v)
			retained.Actions.StateDelta[versionKey] = string(raw)
		} else {
			if err := os.Remove(filepath.Join(f.root, v.ID, v.File)); err != nil {
				t.Fatal(err)
			}
		}
	}
	c := f.eventCatalog("s", retained)
	if len(c) != 1 || c[0].Revision != 1 || c.find(doc.ID, new(int64)) != nil {
		t.Fatal("legacy renumbered")
	}
	if got, err := s.Save(ctx, r); err != nil || got.Version != 3 {
		t.Fatalf("legacy save %v %v", got, err)
	}
	if _, err := s.db.Exec(`CREATE TRIGGER fail_publish BEFORE UPDATE ON tuka_artifact_versions BEGIN SELECT RAISE(ABORT, 'failure'); END`); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Save(ctx, r); err == nil {
		t.Fatal("injected failure ignored")
	}
	if _, err := s.db.Exec(`DROP TRIGGER fail_publish`); err != nil {
		t.Fatal(err)
	}
	if got, err := s.Save(ctx, r); err != nil || got.Version != 5 {
		t.Fatalf("failed reservation reused: %v %v", got, err)
	}
	all, err := s.Versions(ctx, &artifact.VersionsRequest{AppName: "app", UserID: "user", SessionID: "s", FileName: r.FileName})
	if err != nil || !slices.Equal(all.Versions, []int64{3, 5}) {
		t.Fatalf("versions: %v %v", all, err)
	}
	if _, err := s.db.Exec(`UPDATE tuka_artifact_versions SET version=2147483647 WHERE version=4`); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Save(ctx, r); err == nil {
		t.Fatal("client integer overflow")
	}
}

func TestReceiptRequiresCommittedMatchingDelta(t *testing.T) {
	dir := t.TempDir()
	s := testStore(t, dir)
	f := s.Files("app", "user", "s", true)
	doc := Document{ID: uuid.NewString(), Type: "implementation_plan", Title: "Plan", Content: "text"}
	ctx := context.WithValue(t.Context(), saveKey{}, planSave{"app", "user", "s", doc, -1})
	name := planName(doc.ID)
	_, err := s.Save(ctx, &artifact.SaveRequest{AppName: "app", UserID: "user", SessionID: "s", FileName: name, Part: genai.NewPartFromText(doc.Content)})
	if err != nil {
		t.Fatal(err)
	}
	v, err := s.version(ctx, "app", "user", "s", name, nil)
	if err != nil {
		t.Fatal(err)
	}
	raw := map[string]any{"artifact_id": doc.ID, "file": v.File, "sha256": v.Hash, "type": doc.Type, "revision": 0}
	ev := session.NewEvent(ctx, "inv")
	ev.ID = "event"
	ev.Content = &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{ID: "call", Name: "write_artifact", Response: raw}}}}
	reject := func() {
		t.Helper()
		if len(f.eventCatalog("s", ev)) != 0 {
			t.Fatal("invalid event accepted")
		}
	}
	reject()
	ev.Actions.ArtifactDelta["wrong"] = 0
	reject()
	ev.Actions.ArtifactDelta[name] = 1
	reject()
	ev.Actions.ArtifactDelta[name] = 0
	ev.Partial = true
	reject()
	ev.Partial = false
	for _, key := range []string{"revision", "file", "sha256", "error"} {
		old, ok := raw[key]
		if key == "revision" {
			delete(raw, key)
		} else {
			raw[key] = "invalid"
		}
		reject()
		if ok {
			raw[key] = old
		} else {
			delete(raw, key)
		}
	}
	if len(s.Files("app", "user", "other", true).eventCatalog("other", ev)) > 0 {
		t.Fatal("cross-session replay")
	}
	path := filepath.Join(f.root, v.ID, v.File)
	if _, err := f.resolve(path); err == nil {
		t.Fatal("invalid event published a path")
	}
	if c := f.eventCatalog("s", ev); len(c) != 1 || c[0].Revision != 0 {
		t.Fatalf("valid zero lost: %v", c)
	}
	if _, err := f.resolve(path); err != nil {
		t.Fatal(err)
	}
}
