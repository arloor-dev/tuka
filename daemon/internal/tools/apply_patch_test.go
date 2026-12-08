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
	if _, ok := service.readSnapshot(t.Context(), editPath); ok {
		t.Fatal("patch left a stale Read snapshot")
	}
	for name, want := range map[string]string{
		"edit.txt": "old\r\nheading\r\n新内容\r\nhold\r\nend\r\n", "nested/new.txt": "hello\n+literal plus\n", "nested/moved.txt": "renamed", "empty.txt": "",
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
	if err := os.WriteFile(filepath.Join(root, "binary.txt"), []byte{'a', 0}, 0o600); err != nil {
		t.Fatal(err)
	}
	cases := map[string]string{
		"existing":       "*** Add File: existing.txt\n+overwrite\n",
		"duplicate":      "*** Add File: planned.txt\n+overwrite\n",
		"ancestor":       "*** Add File: planned.txt/child.txt\n+oops\n",
		"protected":      fmt.Sprintf("*** Add File: %s\n+oops\n", filepath.Join(denied, "secret.txt")),
		"sensitive":      "*** Add File: .env\n+oops\n",
		"move sensitive": "*** Update File: existing.txt\n*** Move to: .env\n",
		"traversal":      "*** Add File: ../escape.txt\n+oops\n",
		"binary":         "*** Delete File: binary.txt\n",
		"malformed":      "*** Update File: existing.txt\n@@\nnot a patch line\n",
		"empty hunk":     "*** Update File: existing.txt\n@@\n@@\n-last\n+new\n",
		"no changes":     "*** Update File: existing.txt\n@@\n last\n",
		"no match":       "*** Update File: existing.txt\n@@\n-missing\n+new\n",
		"ambiguous":      "*** Update File: existing.txt\n@@\n-same\n+new\n",
		"not EOF":        "*** Update File: existing.txt\n@@\n-same\n+new\n*** End of File\n",

		"ambiguous context-only hunk": "*** Update File: existing.txt\n@@\n same\n@@\n-last\n+new\n",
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
			if strings.HasPrefix(name, "ambiguous") {
				for _, detail := range []string{"existing.txt", "hunk 1", "file lines 1 and 2", "unique preceding line after @@"} {
					if !strings.Contains(err.Error(), detail) {
						t.Errorf("ambiguous patch error %q is missing %q", err, detail)
					}
				}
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
