package localmedia

import (
	"bytes"
	"context"
	"database/sql"
	"fmt"
	"image"
	"image/color"
	"image/gif"
	"image/png"
	"io"
	"os"
	"path/filepath"
	"testing"

	"github.com/glebarez/sqlite"
)

func TestStoredThumbnailLongEdgeAndCacheIsolation(t *testing.T) {
	ctx := t.Context()
	store, err := New(ctx, t.TempDir(), openTestDB(t))
	if err != nil {
		t.Fatal(err)
	}
	raw := samplePNG(t, 128, 1024)
	obj, err := store.Save(ctx, raw, "image/png", "portrait.png")
	if err != nil {
		t.Fatal(err)
	}
	old := filepath.Join(store.root, "thumbs", obj.ID[:2], obj.ID+"_w320.png")
	if err := writeAtomic(old, []byte("legacy")); err != nil {
		t.Fatal(err)
	}
	for _, edge := range []int{320, 320, 640, 1024, 0} {
		rc, variant, err := store.OpenThumbnail(ctx, obj.ID, edge)
		if err != nil {
			t.Fatal(err)
		}
		data, err := io.ReadAll(rc)
		rc.Close()
		if err != nil || variant.Width != 128 || variant.Height != 1024 || variant.Size != int64(len(data)) {
			t.Fatalf("unexpected variant: %+v %v", variant, err)
		}
		if edge == 0 || edge == 1024 {
			if variant.Thumbnail || variant.ETagKey != obj.ID || !bytes.Equal(data, raw) {
				t.Fatal("original changed")
			}
			continue
		}
		w, h := ProbeImageDimensions(data, variant.MIMEType)
		if !variant.Thumbnail || w != edge/8 || h != edge || variant.ETagKey == fmt.Sprintf("%s-w%d", obj.ID, edge) {
			t.Fatalf("w=%d got %dx%d, tag %q", edge, w, h, variant.ETagKey)
		}
		if disk, err := os.ReadFile(store.thumbPath(obj.ID, edge, "png")); err != nil || !bytes.Equal(disk, data) {
			t.Fatalf("bad cached portrait: %v", err)
		}
	}
}

func TestStoredThumbnailPreservesAnimation(t *testing.T) {
	ctx := t.Context()
	store, err := New(ctx, t.TempDir(), openTestDB(t))
	if err != nil {
		t.Fatal(err)
	}
	frame := image.NewPaletted(image.Rect(0, 0, 640, 32), color.Palette{color.Black, color.White})
	var buf bytes.Buffer
	if err := gif.EncodeAll(&buf, &gif.GIF{Image: []*image.Paletted{frame, frame}, Delay: []int{1, 2}}); err != nil {
		t.Fatal(err)
	}
	// Only the animated VP8X header is needed for the WebP passthrough decision.
	webp := []byte("RIFF\x16\x00\x00\x00WEBPVP8X\x0a\x00\x00\x00\x02\x00\x00\x00\x7f\x02\x00\x1f\x00\x00")
	for mime, raw := range map[string][]byte{"image/gif": buf.Bytes(), "image/webp": webp} {
		obj, err := store.Save(ctx, raw, mime, "animation")
		if err != nil {
			t.Fatal(err)
		}
		rc, variant, err := store.OpenThumbnail(ctx, obj.ID, 320)
		if err != nil {
			t.Fatal(err)
		}
		got, err := io.ReadAll(rc)
		rc.Close()
		if err != nil || variant.Thumbnail || variant.Width != 640 || variant.Height != 32 ||
			variant.ETagKey != obj.ID || !bytes.Equal(got, raw) {
			t.Fatalf("%s did not return the original animation: %+v, %v", mime, variant, err)
		}
	}
}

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
