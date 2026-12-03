package harness

import (
	"context"
	webtools "github.com/arloor/tuka/daemon/internal/tools"
	"os"
	"path/filepath"
	"runtime"
	"testing"
)

func TestMemoryDirectoryIsProtectedFromOrdinaryTools(t *testing.T) {
	root := t.TempDir()
	parent := filepath.Join(root, "sessions")
	workspace := filepath.Join(root, "workspace")
	if err := os.MkdirAll(parent, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(workspace, 0o700); err != nil {
		t.Fatal(err)
	}
	database := filepath.Join(parent, "tuke.db")
	memory := filepath.Join(parent, "memory")
	if err := ValidateMemoryIsolation(database, memory); err != nil {
		t.Fatal(err)
	}
	for _, dir := range []string{parent, root, workspace, filepath.Join(root, "elsewhere")} {
		if err := ValidateMemoryIsolation(database, dir); err == nil {
			t.Fatalf("accepted unprotected root %s", dir)
		}
	}
	if err := os.Symlink(workspace, filepath.Join(parent, "escape")); err != nil {
		if runtime.GOOS == "windows" {
			t.Logf("skipping symlink escape sub-check on Windows without symlink privilege: %v", err)
		} else {
			t.Fatal(err)
		}
	} else if err := ValidateMemoryIsolation(database, filepath.Join(parent, "escape", "memory")); err == nil {
		t.Fatal("accepted symlink escape")
	}
	file := filepath.Join(memory, "MEMORY.md")
	if err := os.WriteFile(file, []byte("private memory"), 0o600); err != nil {
		t.Fatal(err)
	}
	files, err := webtools.NewFileService(webtools.FileServiceConfig{WorkingDirectory: workspace, DeniedDirectories: []string{parent}})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := files.Read(context.Background(), webtools.ReadInput{Path: file}); err == nil {
		t.Fatal("ordinary read accessed memory directory")
	}
}

func TestValidateWorkspaceIsolationRejectsOverlappingPaths(t *testing.T) {
	root := t.TempDir()
	databaseDirectory := filepath.Join(root, "data", "sessions")
	databasePath := filepath.Join(databaseDirectory, "tuke.db")
	for _, directory := range []string{
		databaseDirectory,
		filepath.Join(databaseDirectory, "workspace"),
		filepath.Join(root, "data"),
	} {
		if err := os.MkdirAll(directory, 0o700); err != nil {
			t.Fatal(err)
		}
		if err := ValidateWorkspaceIsolation(databasePath, directory); err == nil {
			t.Fatalf("overlapping workspace %q unexpectedly accepted", directory)
		}
	}

	sibling := filepath.Join(root, "workspace")
	if err := os.MkdirAll(sibling, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := ValidateWorkspaceIsolation(databasePath, sibling); err != nil {
		t.Fatalf("disjoint workspace rejected: %v", err)
	}
}

func TestValidateSkillsIsolationRejectsOverlap(t *testing.T) {
	root := t.TempDir()
	databaseDirectory := filepath.Join(root, "data", "sessions")
	workspace := filepath.Join(root, "workspace")
	if err := os.MkdirAll(databaseDirectory, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(workspace, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := ValidateSkillsIsolation(filepath.Join(databaseDirectory, "tuke.db"), workspace, workspace); err == nil {
		t.Fatal("skills workspace overlapping shell workspace unexpectedly accepted")
	}
	skills := filepath.Join(root, "skills-workspace")
	if err := os.MkdirAll(skills, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := ValidateSkillsIsolation(filepath.Join(databaseDirectory, "tuke.db"), workspace, skills); err != nil {
		t.Fatalf("disjoint skills workspace rejected: %v", err)
	}
}
