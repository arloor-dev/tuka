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

func runTestGit(t *testing.T, dir string, args ...string) string {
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
		t.Fatalf("git -C %s %v failed: %v\n%s", dir, args, err, string(out))
	}
	return strings.TrimSpace(string(out))
}

func TestLoadGitStatusAndDiffWithSubmodules(t *testing.T) {
	ctx := context.Background()

	// Create two upstream repositories to attach as submodules.
	upstreamA := initTestRepo(t)
	upstreamB := initTestRepo(t)

	parent := initTestRepo(t)
	// Attach both submodules via file:// protocol.
	runTestGit(t, parent, "-c", "protocol.file.allow=always", "submodule", "add", upstreamA, "sub_a")
	runTestGit(t, parent, "-c", "protocol.file.allow=always", "submodule", "add", upstreamB, "sub_b")
	runTestGit(t, parent, "commit", "-m", "add submodules")

	// 1. Clean repo with clean submodules should only return the parent repo.
	st := LoadGitStatus(ctx, []string{parent})
	if len(st.Repos) != 1 || st.Dirty {
		t.Fatalf("expected 1 clean parent repo, got %+v", st)
	}

	// 2. Make sub_a dirty only (no commit pointer change), and leave sub_b clean.
	subADir := filepath.Join(parent, "sub_a")
	if err := os.WriteFile(filepath.Join(subADir, "main.go"), []byte("package main\n\nfunc main() {\n\tprintln(\"dirty\")\n}\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(subADir, "extra.txt"), []byte("line1\nline2\n"), 0o600); err != nil {
		t.Fatal(err)
	}

	st = LoadGitStatus(ctx, []string{parent})
	if len(st.Repos) != 2 {
		t.Fatalf("expected parent + 1 dirty submodule, got %d repos: %+v", len(st.Repos), st.Repos)
	}
	if len(st.Repos[0].Files) != 0 || st.Repos[0].TotalAdded != 0 || st.Repos[0].TotalRemoved != 0 {
		t.Fatalf("parent repo should not include synthetic +1/-1 submodule gitlink: %+v", st.Repos[0])
	}
	subAStatus := st.Repos[1]
	if !subAStatus.IsSubmodule || subAStatus.Name != "sub_a" || subAStatus.SubmoduleRelPath != "sub_a" {
		t.Fatalf("unexpected submodule metadata: %+v", subAStatus)
	}
	if subAStatus.PointerChange != nil {
		t.Fatalf("expected nil PointerChange for dirty-only submodule, got %+v", subAStatus.PointerChange)
	}
	if len(subAStatus.Files) != 2 {
		t.Fatalf("expected 2 changed files in sub_a, got %+v", subAStatus.Files)
	}

	// Diff inside submodule should succeed via requestedRepo = subAStatus.Root.
	subFileDiff, err := LoadGitDiffForRepo(ctx, []string{parent}, subAStatus.Root, "main.go")
	if err != nil {
		t.Fatalf("LoadGitDiffForRepo inside submodule failed: %v", err)
	}
	if !strings.Contains(subFileDiff.Diff, `println("dirty")`) {
		t.Fatalf("unexpected submodule file diff:\n%s", subFileDiff.Diff)
	}

	// 3. Commit inside sub_a so it becomes pointer-changed + clean working tree.
	oldSHA := runTestGit(t, subADir, "rev-parse", "--short=7", "HEAD")
	runTestGit(t, subADir, "add", "main.go", "extra.txt")
	runTestGit(t, subADir, "commit", "-m", "feat: update sub_a")
	newSHA := runTestGit(t, subADir, "rev-parse", "--short=7", "HEAD")

	st = LoadGitStatus(ctx, []string{parent})
	if len(st.Repos) != 2 {
		t.Fatalf("expected parent + pointer-changed sub_a, got %d repos: %+v", len(st.Repos), st.Repos)
	}
	subAStatus = st.Repos[1]
	if subAStatus.PointerChange == nil {
		t.Fatalf("expected non-nil PointerChange after submodule commit: %+v", subAStatus)
	}
	if subAStatus.PointerChange.OldSHA != oldSHA || subAStatus.PointerChange.NewSHA != newSHA {
		t.Fatalf("expected pointer %s -> %s, got %+v", oldSHA, newSHA, subAStatus.PointerChange)
	}
	if !subAStatus.Dirty || len(subAStatus.Files) != 0 {
		t.Fatalf("expected Dirty=true and 0 working files for pointer-only change: %+v", subAStatus)
	}

	// Clicking header badge requests parent repo diff for the submodule gitlink path.
	ptrDiff, err := LoadGitDiffForRepo(ctx, []string{parent}, subAStatus.ParentRoot, subAStatus.SubmoduleRelPath)
	if err != nil {
		t.Fatalf("LoadGitDiffForRepo for submodule gitlink failed: %v", err)
	}
	if !strings.Contains(ptrDiff.Diff, "feat: update sub_a") || !strings.Contains(ptrDiff.Diff, "-Subproject commit ") || !strings.Contains(ptrDiff.Diff, "+Subproject commit ") {
		t.Fatalf("expected commit summary and subproject SHAs in pointer diff, got:\n%s", ptrDiff.Diff)
	}
	if !strings.Contains(ptrDiff.Diff, "extra.txt") {
		t.Fatalf("expected --stat file summary in pointer diff, got:\n%s", ptrDiff.Diff)
	}

	// 4. Regular non-submodule directory must still be rejected.
	regularDir := filepath.Join(parent, "plain_dir")
	if err := os.MkdirAll(regularDir, 0o700); err != nil {
		t.Fatal(err)
	}
	if _, err := LoadGitDiffForRepo(ctx, []string{parent}, parent, "plain_dir"); err == nil {
		t.Fatalf("expected regular directory diff to be rejected")
	}
}

func TestGitlinkScopeAndPointerHistory(t *testing.T) {
	ctx := t.Context()
	upstream, parent := initTestRepo(t), initTestRepo(t)
	const path = "mods/a sub"
	runTestGit(t, parent, "-c", "protocol.file.allow=always", "submodule", "add", upstream, path)
	runTestGit(t, parent, "commit", "-m", "add submodule")
	sub := filepath.Join(parent, filepath.FromSlash(path))
	roots := []string{parent}
	t.Run("directory starting with gitlink never exposes denied descendants", func(t *testing.T) {
		denied := filepath.Join(parent, "mods", "z")
		if err := os.Mkdir(denied, 0700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(filepath.Join(denied, "sample.txt"), []byte("fixture\n"), 0600); err != nil {
			t.Fatal(err)
		}
		runTestGit(t, parent, "add", "mods/z")
		for _, name := range []string{"mods/z/sample.txt", "mods"} {
			if diff, err := LoadGitDiffScoped(ctx, roots, []string{denied}, parent, name); err == nil || diff.Diff != "" {
				t.Errorf("unexpected diff for %q", name)
			}
		}
		if _, err := LoadGitDiffScoped(ctx, roots, []string{denied}, parent, path); err != nil {
			t.Fatal(err)
		}
		runTestGit(t, parent, "commit", "-m", "add fixture")
	})

	a := runTestGit(t, sub, "rev-parse", "HEAD")
	runTestGit(t, sub, "commit", "--allow-empty", "-m", "stage B")
	b := runTestGit(t, sub, "rev-parse", "HEAD")
	t.Run("explicit child preserves parent gitlink in either order", func(t *testing.T) {
		for i, r := range [][]string{{sub, parent}, {parent, sub}} {
			st := LoadGitStatus(ctx, r)
			if !st.Dirty || len(st.Repos) != 2 || !samePath(st.Root, r[0]) {
				t.Fatalf("wrong roots or dirty flag: %+v", st)
			}
			child := st.Repos[i]
			if !child.IsSubmodule || !samePath(child.ParentRoot, parent) || child.SubmoduleRelPath != path || !child.Dirty || len(child.Files) != 0 || len(st.Repos[1-i].Files) != 0 {
				t.Fatalf("lost or duplicated child: %+v", st)
			}
			want := GitSubmodulePointerChange{OldSHA: a[:7], NewSHA: b[:7]}
			if child.PointerChange == nil || *child.PointerChange != want {
				t.Fatalf("missing pointer: %+v", child.PointerChange)
			}
		}
	})
	runTestGit(t, parent, "add", path)
	runTestGit(t, sub, "commit", "--allow-empty", "-m", "checkout C")
	c := runTestGit(t, sub, "rev-parse", "HEAD")
	for _, tc := range []struct{ name, checkout string }{
		{"staged and advanced", c}, {"back at HEAD", a}, {"only staged", b},
	} {
		t.Run(tc.name, func(t *testing.T) {
			runTestGit(t, sub, "checkout", "-q", tc.checkout)
			st := LoadGitStatus(ctx, roots)
			want := GitSubmodulePointerChange{OldSHA: a[:7], NewSHA: b[:7], Staged: true}
			if tc.checkout != b {
				want.WorktreeSHA = tc.checkout[:7]
			}
			if len(st.Repos) != 2 || st.Repos[1].PointerChange == nil {
				t.Fatalf("missing pointer: %+v", st)
			}
			if got := *st.Repos[1].PointerChange; got != want {
				t.Fatalf("pointer=%+v want %+v", got, want)
			}
			diff, err := LoadGitDiffForRepo(ctx, roots, parent, path)
			if err != nil {
				t.Fatal(err)
			}
			staged, unstaged, hasWorktree := strings.Cut(diff.Diff, "@@ 未暂存")
			old, next := extractSubprojectSHAs(staged)
			if !strings.Contains(staged, "@@ 已暂存") || old != a || next != b || !strings.Contains(staged, "stage B") || hasWorktree != (tc.checkout != b) {
				t.Fatalf("wrong staged diff: %s", diff.Diff)
			}
			if hasWorktree {
				old, next = extractSubprojectSHAs(unstaged)
				if old != b || next != tc.checkout {
					t.Fatalf("wrong worktree diff: %s", diff.Diff)
				}
			}
		})
	}
}

func TestGitlinkRenameAndCachedRemoval(t *testing.T) {
	ctx := t.Context()
	upstream, parent := initTestRepo(t), initTestRepo(t)
	roots := []string{parent}
	const old, moved = "old sub", "new sub"
	runTestGit(t, parent, "-c", "protocol.file.allow=always", "submodule", "add", upstream, old)
	runTestGit(t, parent, "commit", "-m", "add submodule")
	sha := runTestGit(t, upstream, "rev-parse", "HEAD")
	runTestGit(t, parent, "mv", old, moved)
	t.Run("rename with unchanged commit", func(t *testing.T) {
		st := LoadGitStatus(ctx, roots)
		var renames int
		for _, file := range st.Files {
			if file.Path == moved && file.OriginalPath == old && file.Status == "R" && file.Staged {
				renames++
			}
		}
		if renames != 1 || len(st.Repos) != 2 || st.Repos[1].PointerChange != nil {
			t.Errorf("expected one staged rename and no pointer change: %+v", st)
		}
		diff, err := LoadGitDiffForRepo(ctx, roots, parent, moved)
		if err != nil || !strings.Contains(diff.Diff, "rename from "+old) || !strings.Contains(diff.Diff, "rename to "+moved) || strings.Contains(diff.Diff, "+Subproject commit") {
			t.Errorf("expected rename diff: %q, %v", diff.Diff, err)
		}
		denied := []string{filepath.Join(parent, old)}
		for _, file := range LoadGitStatusScoped(ctx, roots, denied).Files {
			if file.OriginalPath == old {
				t.Errorf("denied source path leaked: %+v", file)
			}
		}
		diff, err = LoadGitDiffScoped(ctx, roots, denied, parent, moved)
		if err == nil && strings.Contains(diff.Diff, old) {
			t.Errorf("denied source path leaked: %q", diff.Diff)
		}
	})
	runTestGit(t, parent, "commit", "-m", "rename")
	runTestGit(t, parent, "rm", "--cached", moved)
	t.Run("cached removal leaves checkout on disk", func(t *testing.T) {
		st := LoadGitStatus(ctx, roots)
		want := GitSubmodulePointerChange{OldSHA: sha[:7], Staged: true}
		if len(st.Repos) != 2 || st.Repos[1].PointerChange == nil || *st.Repos[1].PointerChange != want {
			t.Errorf("expected staged deletion without an unstaged pointer: %+v", st)
		}
		diff, err := LoadGitDiffForRepo(ctx, roots, parent, moved)
		before, after := extractSubprojectSHAs(diff.Diff)
		if err != nil || before != sha || after != "" || !strings.Contains(diff.Diff, "@@ 已暂存") || strings.Contains(diff.Diff, "@@ 未暂存") {
			t.Fatalf("expected staged deletion only: %q, %v", diff.Diff, err)
		}
	})
	t.Run("replacement directory cannot expose descendants", func(t *testing.T) {
		runTestGit(t, parent, "update-index", "--add", "--cacheinfo", "100644,"+runTestGit(t, parent, "rev-parse", "HEAD:main.go")+","+moved+"/private.txt")
		diff, err := LoadGitDiffScoped(ctx, roots, []string{filepath.Join(parent, moved, "private.txt")}, parent, moved)
		if err == nil || diff.Diff != "" {
			t.Errorf("directory diff exposed descendants: %q", diff.Diff)
		}
	})
}
