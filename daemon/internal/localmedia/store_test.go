package localmedia

import (
	"bytes"
	"context"
	"database/sql"
	"fmt"
	"image"
	"image/color"
	"image/png"
	"path/filepath"
	"testing"

	"github.com/glebarez/sqlite"
)

func openTestDB(t *testing.T) *sql.DB {
	t.Helper()
	dbPath := filepath.Join(t.TempDir(), "test.db")
	db, err := sql.Open(sqlite.DriverName, "file:"+filepath.ToSlash(dbPath)+"?_pragma=journal_mode(WAL)")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = db.Close() })
	return db
}

func samplePNG(t *testing.T, w, h int) []byte {
	t.Helper()
	img := image.NewRGBA(image.Rect(0, 0, w, h))
	img.Set(0, 0, color.RGBA{R: 12, G: 34, B: 56, A: 255})
	var buf bytes.Buffer
	if err := png.Encode(&buf, img); err != nil {
		t.Fatal(err)
	}
	return buf.Bytes()
}

func TestSaveStatAndReadRoundTrip(t *testing.T) {
	ctx := context.Background()
	store, err := New(ctx, filepath.Join(t.TempDir(), "media"), openTestDB(t))
	if err != nil {
		t.Fatal(err)
	}
	payload := samplePNG(t, 12, 8)
	saved, err := store.Save(ctx, payload, "image/png", "shot.png")
	if err != nil {
		t.Fatal(err)
	}
	if saved.Width != 12 || saved.Height != 8 {
		t.Fatalf("unexpected dimensions %dx%d", saved.Width, saved.Height)
	}
	if saved.URI != URI(saved.ID) || saved.URL != DisplayURL(saved.ID) {
		t.Fatalf("unexpected URIs: %+v", saved)
	}

	// Deduplication: saving the same bytes returns the same ID cleanly.
	again, err := store.Save(ctx, payload, "image/png", "copy.png")
	if err != nil {
		t.Fatal(err)
	}
	if again.ID != saved.ID {
		t.Fatalf("expected dedup ID %s, got %s", saved.ID, again.ID)
	}

	raw, mime, err := store.ReadByURI(ctx, saved.URI)
	if err != nil {
		t.Fatal(err)
	}
	if mime != "image/png" || !bytes.Equal(raw, payload) {
		t.Fatalf("read mismatch mime=%q len=%d", mime, len(raw))
	}

	if got := ToDisplayURL(saved.URI); got != saved.URL {
		t.Fatalf("ToDisplayURL = %q, want %q", got, saved.URL)
	}
	if got := ToDisplayURL("https://example.com/a.png"); got != "https://example.com/a.png" {
		t.Fatalf("unexpected rewrite of external URL: %q", got)
	}
}

func TestDimensionsAndLegacyBackfill(t *testing.T) {
	ctx := context.Background()
	db := openTestDB(t)
	store, err := New(ctx, filepath.Join(t.TempDir(), "media"), db)
	if err != nil {
		t.Fatal(err)
	}
	saved, err := store.Save(ctx, samplePNG(t, 24, 16), "image/png", "sample.png")
	if err != nil {
		t.Fatal(err)
	}
	w, h, ok := store.Dimensions(ctx, saved.URI)
	if !ok || w != 24 || h != 16 {
		t.Fatalf("Dimensions fast path = (%d,%d,%v), want (24,16,true)", w, h, ok)
	}

	// Simulate legacy row with zero dimensions; Dimensions should probe header and backfill SQLite.
	if _, err := db.ExecContext(ctx, `UPDATE tuka_media_objects SET width = 0, height = 0 WHERE sha256 = ?`, saved.ID); err != nil {
		t.Fatal(err)
	}
	w, h, ok = store.Dimensions(ctx, saved.URL)
	if !ok || w != 24 || h != 16 {
		t.Fatalf("Dimensions backfill = (%d,%d,%v), want (24,16,true)", w, h, ok)
	}
	st, err := store.Stat(ctx, saved.ID)
	if err != nil {
		t.Fatal(err)
	}
	if st.Width != 24 || st.Height != 16 {
		t.Fatalf("backfilled SQLite row = %dx%d, want 24x16", st.Width, st.Height)
	}
}

func TestLookupDimensionsBatchesAndBackfills(t *testing.T) {
	db := openTestDB(t)
	db.SetMaxOpenConns(1)
	store, err := New(t.Context(), t.TempDir(), db)
	if err != nil {
		t.Fatal(err)
	}
	obj, err := store.Save(t.Context(), samplePNG(t, 17, 19), "image/png", "old")
	if err != nil {
		t.Fatal(err)
	}
	if _, err = db.Exec(`UPDATE tuka_media_objects SET width=0,height=0`); err != nil {
		t.Fatal(err)
	}
	dims := map[string][2]int{obj.ID: {}}
	for i := range 300 {
		dims[fmt.Sprintf("%064x", i)] = [2]int{}
	}
	store.LookupDimensions(t.Context(), dims)
	if dims[obj.ID] != [2]int{17, 19} {
		t.Fatal(dims[obj.ID])
	}
}
