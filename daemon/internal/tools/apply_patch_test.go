package tools

import (
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
)

func TestApplyPatchMultipleFiles(t *testing.T) {
	root := t.TempDir()
	service, err := NewFileService(FileServiceConfig{WorkingDirectory: root})
	if err != nil {
		t.Fatal(err)
	}
	for name, content := range map[string]string{
		"edit.txt": "old\r\nheading\r\nold\r\nhold\r\ntail\r\n", "move.txt": "old", "delete.txt": "obsolete\n",
	} {
		if err := os.WriteFile(filepath.Join(root, name), []byte(content), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	patch := `*** Begin Patch
*** Add File: nested/new.txt
+hello
++literal plus
*** Add File: empty.txt
*** Update File: edit.txt
@@ heading
-old
+新内容
@@
 hold
@@
-tail
+end
*** End of File
*** Update File: move.txt
*** Move to: nested/moved.txt
@@
-old
+renamed
*** Delete File: delete.txt
*** End Patch`
	editPath, err := service.resolveExistingPath("edit.txt", "Read")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := service.Read(t.Context(), ReadInput{Path: "edit.txt"}); err != nil {
		t.Fatal(err)
	}
	result, err := service.applyPatch(t.Context(), root, strings.ReplaceAll(patch, "\n", "\r\n"))
	if err != nil || result.Error != "" || len(result.Changes) != 5 {
		t.Fatalf("applyPatch = %+v, %v", result, err)
	}
	const summary = "\nOutput:\nSuccess. Updated the following files:\nA nested/new.txt\nA empty.txt\nM edit.txt\nM nested/moved.txt\nD delete.txt\n"
	if !strings.HasPrefix(result.Message, "Exit code: 0\nWall time: ") || !strings.HasSuffix(result.Message, summary) {
		t.Fatalf("unexpected execution result: %q", result.Message)
	}
	if _, ok := service.readSnapshot(t.Context(), editPath); ok {
		t.Fatal("patch left a stale Read snapshot")
	}
	for name, want := range map[string]string{
		"edit.txt": "old\r\nheading\r\n新内容\r\nhold\r\nend\r\n", "nested/new.txt": "hello\n+literal plus\n", "nested/moved.txt": "renamed\n", "empty.txt": "",
	} {
		got, err := os.ReadFile(filepath.Join(root, name))
		if err != nil || string(got) != want {
			t.Fatalf("%s = %q, %v; want %q", name, got, err, want)
		}
	}
	for _, name := range []string{"move.txt", "delete.txt"} {
		if _, err := os.Stat(filepath.Join(root, name)); !os.IsNotExist(err) {
			t.Fatalf("%s was not removed: %v", name, err)
		}
	}
}

func TestApplyPatchPreflightRejectsUnsafeOrInvalidChanges(t *testing.T) {
	root, denied := t.TempDir(), t.TempDir()
	service, err := NewFileService(FileServiceConfig{WorkingDirectory: root, DeniedDirectories: []string{denied}})
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(root, "existing.txt"), []byte("same\nsame\nlast\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(root, "binary.txt"), []byte{0xff}, 0o600); err != nil {
		t.Fatal(err)
	}
	cases := map[string]string{
		"duplicate":      "*** Add File: ./planned.txt\n+overwrite\n",
		"protected":      fmt.Sprintf("*** Add File: %s\n+oops\n", filepath.Join(denied, "secret.txt")),
		"sensitive":      "*** Add File: .env\n+oops\n",
		"move sensitive": "*** Update File: existing.txt\n*** Move to: .env\n@@\n last\n",
		"traversal":      "*** Add File: ../escape.txt\n+oops\n",
		"binary":         "*** Delete File: binary.txt\n",
		"malformed":      "*** Update File: existing.txt\n@@\nnot a patch line\n",
		"empty hunk":     "*** Update File: existing.txt\n@@\n@@\n-last\n+new\n",
		"empty update":   "*** Update File: existing.txt\n",
		"empty move":     "*** Update File: existing.txt\n*** Move to: moved.txt\n",
		"no match":       "*** Update File: existing.txt\n@@\n-missing\n+new\n",
		"not EOF":        "*** Update File: existing.txt\n@@\n-same\n+new\n*** End of File\n",
		"path NUL":       "*** Add File: bad\x00path\n+oops\n",
	}
	if runtime.GOOS == "windows" {
		cases["Windows alias"] = "*** Add File: .env.\n+oops\n"
		cases["Windows stream"] = "*** Add File: existing.txt:stream\n+oops\n"
	}
	if err := os.Symlink(denied, filepath.Join(root, "link")); err == nil {
		cases["symlink parent"] = "*** Add File: link/secret.txt\n+oops\n"
	}
	for name, hunk := range cases {
		t.Run(name, func(t *testing.T) {
			patch := "*** Begin Patch\n*** Add File: planned.txt\n+no partial write\n" + hunk + "*** End Patch"
			result, err := service.applyPatch(t.Context(), root, patch)
			if err == nil {
				t.Fatalf("accepted invalid patch: %+v", result)
			}
			if !strings.Contains(err.Error(), "apply_patch verification failed: ") {
				t.Fatalf("missing verification diagnostic: %v", err)
			}
			if _, err := os.Stat(filepath.Join(root, "planned.txt")); !os.IsNotExist(err) {
				t.Fatalf("preflight left a partial patch: %v", err)
			}
			raw, err := os.ReadFile(filepath.Join(root, "existing.txt"))
			if err != nil || string(raw) != "same\nsame\nlast\n" {
				t.Fatalf("existing file was changed: %q, %v", raw, err)
			}
		})
	}
}

func TestApplyPatchOverwritesAndExecutesInPatchOrder(t *testing.T) {
	root := t.TempDir()
	service, err := NewFileService(FileServiceConfig{WorkingDirectory: root})
	if err != nil {
		t.Fatal(err)
	}
	for name, content := range map[string]string{
		"add.txt": "overwritten\n", "source.txt": "from source\nshared\n", "dest.txt": "from destination\nshared\n", "file-to-dir": "old file\n",
	} {
		if err := os.WriteFile(filepath.Join(root, name), []byte(content), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	patch := `*** Begin Patch
*** Update File: source.txt
*** Move to: dest.txt
 shared
*** Update File: dest.txt
-shared
+new
*** Add File: add.txt
+replacement
*** Add File: ~/literal.txt
+relative
*** Delete File: file-to-dir
*** Add File: file-to-dir/nested/new.txt
+new directory
*** End Patch`
	result, err := service.applyPatch(t.Context(), root, patch)
	if err != nil || result.Error != "" || len(result.Changes) != 6 {
		t.Fatalf("applyPatch = %+v, %v", result, err)
	}
	if !strings.HasSuffix(result.Message, "\nA add.txt\nA ~/literal.txt\nA file-to-dir/nested/new.txt\nM dest.txt\nM dest.txt\nD file-to-dir\n") {
		t.Fatalf("unexpected summary: %q", result.Message)
	}
	for name, want := range map[string]string{
		"add.txt": "replacement\n", "dest.txt": "from source\nnew\n", "~/literal.txt": "relative\n", "file-to-dir/nested/new.txt": "new directory\n",
	} {
		got, err := os.ReadFile(filepath.Join(root, name))
		if err != nil || string(got) != want {
			t.Fatalf("%s = %q, %v; want %q", name, got, err, want)
		}
	}
	if _, err := os.Stat(filepath.Join(root, "source.txt")); !os.IsNotExist(err) {
		t.Fatalf("move left its source: %v", err)
	}
}

func TestApplyPatchExecutionFailureRetainsAppliedPrefix(t *testing.T) {
	root := t.TempDir()
	service, err := NewFileService(FileServiceConfig{WorkingDirectory: root})
	if err != nil {
		t.Fatal(err)
	}
	if err := os.Mkdir(filepath.Join(root, "directory"), 0o700); err != nil {
		t.Fatal(err)
	}
	patch := `*** Begin Patch
*** Add File: first.txt
+already written
*** Add File: directory
+not a file
*** Add File: last.txt
+not written
*** End Patch`
	result, err := service.applyPatch(t.Context(), root, patch)
	if err != nil || !strings.HasPrefix(result.Error, "Exit code: 1\n") || len(result.Changes) != 1 || result.Changes[0].Path != "first.txt" {
		t.Fatalf("applyPatch = %+v, %v", result, err)
	}
	if raw, err := os.ReadFile(filepath.Join(root, "first.txt")); err != nil || string(raw) != "already written\n" {
		t.Fatalf("first operation missing: %q, %v", raw, err)
	}
	if _, err := os.Stat(filepath.Join(root, "last.txt")); !os.IsNotExist(err) {
		t.Fatalf("applied past the failing operation: %v", err)
	}
	result, err = service.applyPatch(t.Context(), root, "*** Begin Patch\n*** End Patch")
	if err != nil || !strings.HasPrefix(result.Error, "Exit code: 1\n") || !strings.Contains(result.Error, "No files were modified.") || len(result.Changes) != 0 {
		t.Fatalf("empty patch = %+v, %v", result, err)
	}
}

func TestApplyPatchSafeSymlink(t *testing.T) {
	root := t.TempDir()
	service, err := NewFileService(FileServiceConfig{WorkingDirectory: root})
	if err != nil {
		t.Fatal(err)
	}
	target := filepath.Join(root, "target.txt")
	if err := os.WriteFile(target, []byte("old\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	link := filepath.Join(root, "link.txt")
	if err := os.Symlink(target, link); err != nil {
		t.Skipf("symlink unavailable: %v", err)
	}
	for _, patch := range []string{
		"*** Begin Patch\n*** Update File: link.txt\n-old\n+new\n*** End Patch",
		"*** Begin Patch\n*** Delete File: link.txt\n*** End Patch",
	} {
		result, err := service.applyPatch(t.Context(), root, patch)
		if err != nil || result.Error != "" {
			t.Fatalf("applyPatch = %+v, %v", result, err)
		}
	}
	if got, err := os.ReadFile(target); err != nil || string(got) != "new\n" {
		t.Fatalf("symlink target = %q, %v", got, err)
	}
	if _, err := os.Lstat(link); !os.IsNotExist(err) {
		t.Fatalf("delete left its symlink: %v", err)
	}
}
