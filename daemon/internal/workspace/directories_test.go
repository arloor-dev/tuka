package workspace

import (
	"context"
	"os"
	"path/filepath"
	"testing"
)

func TestBrowse(t *testing.T) {
	root := t.TempDir()
	deny := filepath.Join(root, "data")
	l := Loader{Home: root, Denied: []string{deny}}
	for _, d := range []string{"项目 A", ".dev", ".ssh", "data"} {
		if err := os.Mkdir(filepath.Join(root, d), 0700); err != nil {
			t.Fatal(err)
		}
	}
	_ = os.Symlink(deny, filepath.Join(root, "link"))
	cursor := ""
	n := 0
	for {
		p, err := l.Browse(context.Background(), "", cursor, 1)
		if err != nil {
			t.Fatal(err)
		}
		n += len(p.Entries)
		if p.NextCursor == "" {
			break
		}
		cursor = p.NextCursor
	}
	if n != 2 {
		t.Fatal(n)
	}
	for _, p := range []string{deny, ".", filepath.Join(root, "link"), filepath.Join(root, ".ssh")} {
		if _, e := BrowseRoot(p, l.Denied); e == nil {
			t.Fatal(p)
		}
	}
}

func TestDirectoryFallbackAndStalePaths(t *testing.T) {
	root := t.TempDir()
	l := Loader{Home: filepath.Join(root, "missing"), Fallback: root}
	child := filepath.Join(root, "child")
	if err := os.Mkdir(child, 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(root, "note"), []byte("private"), 0600); err != nil {
		t.Fatal(err)
	}
	ctx := context.Background()
	page, err := l.Browse(ctx, "", "", 1)
	if err != nil || !page.Fallback || len(page.Entries) != 1 || page.Entries[0].Name != "child" || page.NextCursor == "" {
		t.Fatalf("%+v: %v", page, err)
	}
	if _, err := l.Browse(ctx, child, page.NextCursor, 1); err == nil {
		t.Fatal("accepted cursor from another directory")
	}
	if err := os.Remove(child); err != nil {
		t.Fatal(err)
	}
	if _, err := BrowseRoot(page.Entries[0].Path, nil); err == nil {
		t.Fatal("stale selection accepted")
	}
	if _, err := l.Browse(ctx, child, "", 1); err == nil {
		t.Fatal("explicit deleted path fell back to home")
	}
}
