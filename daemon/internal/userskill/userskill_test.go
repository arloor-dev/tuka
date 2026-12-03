package userskill

import (
	"context"
	"io"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
)

const sampleSkillMD = `---
name: daily-helper
description: Helps summarize local files
---

Run scripts/run.py to collect data.
`

const renamedSkillMD = `---
name: daily-summary
description: Renamed helper
---

Run scripts/run.py to summarize.
`

func TestLocalFilesystemSkillCRUDAndSource(t *testing.T) {
	ctx := context.Background()
	root := filepath.Join(t.TempDir(), "skills")
	store, err := NewStore(root)
	if err != nil {
		t.Fatal(err)
	}
	svc := NewService(store, []string{"agent-browser"}, nil)
	src := NewSource(store, []string{"agent-browser"}, nil)

	created, err := svc.Create(ctx, "local", Upload{
		SkillMD: []byte(sampleSkillMD),
		Resources: []UploadFile{
			{Path: "scripts/run.py", Content: []byte("print('hi')\n")},
			{Path: "scripts/.DS_Store", Content: []byte("junk")},
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	if created.Frontmatter.Name != "daily-helper" || len(created.Resources) != 1 {
		t.Fatalf("unexpected created skill: %+v", created)
	}
	// Verify scripts/run.py has executable bit.
	scriptInfo, err := os.Stat(filepath.Join(created.Directory, "scripts", "run.py"))
	if err != nil {
		t.Fatal(err)
	}
	if runtime.GOOS != "windows" && scriptInfo.Mode().Perm()&0o100 == 0 {
		t.Fatalf("expected executable bit on scripts/run.py, got %o", scriptInfo.Mode().Perm())
	}

	// Source lists deterministically and appends local path hint.
	fms, err := src.ListFrontmatters(ctx)
	if err != nil || len(fms) != 1 || fms[0].Name != "daily-helper" {
		t.Fatalf("frontmatters = %+v, err=%v", fms, err)
	}
	instr, err := src.LoadInstructions(ctx, "daily-helper")
	if err != nil || !strings.Contains(instr, created.Directory) {
		t.Fatalf("expected directory hint in instructions, got %q, err=%v", instr, err)
	}
	rc, err := src.LoadResource(ctx, "daily-helper", "scripts/run.py")
	if err != nil {
		t.Fatal(err)
	}
	raw, err := io.ReadAll(rc)
	_ = rc.Close()
	if err != nil || string(raw) != "print('hi')\n" {
		t.Fatalf("LoadResource = %q, %v", string(raw), err)
	}

	// Rename via Update removes old directory and creates new directory.
	updated, err := svc.Update(ctx, "local", "daily-helper", Upload{
		SkillMD:   []byte(renamedSkillMD),
		Resources: []UploadFile{{Path: "scripts/run.py", Content: []byte("print('v2')\n")}},
	})
	if err != nil {
		t.Fatal(err)
	}
	if updated.Frontmatter.Name != "daily-summary" {
		t.Fatalf("updated name = %q", updated.Frontmatter.Name)
	}
	if _, err := os.Stat(filepath.Join(root, "daily-helper")); !os.IsNotExist(err) {
		t.Fatalf("old directory should have been removed")
	}

	// Delete cleans up directory.
	if err := svc.Delete(ctx, "local", "daily-summary"); err != nil {
		t.Fatal(err)
	}
	fms, err = src.ListFrontmatters(ctx)
	if err != nil || len(fms) != 0 {
		t.Fatalf("expected empty list after delete, got %+v, %v", fms, err)
	}
}
