package workspace

import (
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

func initTestRepo(t *testing.T) string {
	t.Helper()
	dir := t.TempDir()
	run := func(args ...string) {
		t.Helper()
		cmd := exec.Command("git", append([]string{"-C", dir}, args...)...)
		cmd.Env = append(os.Environ(),
			"GIT_AUTHOR_NAME=Tuka Test",
			"GIT_AUTHOR_EMAIL=tuka@example.com",
			"GIT_COMMITTER_NAME=Tuka Test",
			"GIT_COMMITTER_EMAIL=tuka@example.com",
		)
		out, err := cmd.CombinedOutput()
		if err != nil {
			t.Fatalf("git %v failed: %v\n%s", args, err, string(out))
		}
	}
	run("init", "-b", "main")
	if err := os.WriteFile(filepath.Join(dir, "main.go"), []byte("package main\n\nfunc main() {}\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	run("add", "main.go")
	run("commit", "-m", "initial")
	return dir
}

func TestLoadGitStatusAndDiff(t *testing.T) {
	ctx := context.Background()
	nonRepo := t.TempDir()
	st := LoadGitStatus(ctx, []string{nonRepo})
	if st.IsRepo {
		t.Fatalf("expected non-repo to have IsRepo=false, got %+v", st)
	}

	repo := initTestRepo(t)
	st = LoadGitStatus(ctx, []string{repo})
	if !st.IsRepo || st.Branch != "main" || st.Dirty || len(st.Files) != 0 {
		t.Fatalf("unexpected clean status: %+v", st)
	}

	// Modify tracked file and add untracked file.
	if err := os.WriteFile(filepath.Join(repo, "main.go"), []byte("package main\n\nimport \"fmt\"\n\nfunc main() {\n\tfmt.Println(\"hi\")\n}\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(repo, "notes.txt"), []byte("hello\nworld\n"), 0o600); err != nil {
		t.Fatal(err)
	}

	st = LoadGitStatus(ctx, []string{repo})
	if !st.IsRepo || !st.Dirty || len(st.Files) != 2 {
		t.Fatalf("unexpected dirty status: %+v", st)
	}
	if st.TotalAdded < 4 {
		t.Fatalf("expected added lines >= 4, got %+v", st)
	}

	diff, err := LoadGitDiff(ctx, []string{repo}, "main.go")
	if err != nil {
		t.Fatalf("LoadGitDiff main.go: %v", err)
	}
	if !strings.Contains(diff.Diff, "+import \"fmt\"") {
		t.Fatalf("expected unified diff content, got:\n%s", diff.Diff)
	}

	untrackedDiff, err := LoadGitDiff(ctx, []string{repo}, "notes.txt")
	if err != nil {
		t.Fatalf("LoadGitDiff notes.txt: %v", err)
	}
	if !strings.Contains(untrackedDiff.Diff, "+hello") {
		t.Fatalf("expected synthetic diff for untracked file, got:\n%s", untrackedDiff.Diff)
	}

	// Path traversal must be rejected.
	if _, err := LoadGitDiff(ctx, []string{repo}, "../outside.txt"); err == nil {
		t.Fatalf("expected path traversal to be rejected")
	}
}
