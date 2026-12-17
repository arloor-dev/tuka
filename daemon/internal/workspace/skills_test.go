package workspace_test

import (
	"context"
	"errors"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"reflect"
	"runtime"
	"strings"
	"testing"
	"testing/fstest"

	"github.com/arloor/tuka/daemon/internal/workspace"
	"google.golang.org/adk/v2/tool/skilltoolset/skill"
)

func TestLocalSkillSourceLoadsFullBodyAndResources(t *testing.T) {
	home := t.TempDir()
	dir := filepath.Join(home, ".agents", "skills", "folder-alias")
	body := strings.Repeat("full body\n", 10000) + "END_OF_BODY"
	md := "---\nname: sample\ndescription: local sample\nversion: 1.0\nargument-hint: ignored extension\nallowed-tools: Read, Bash(go test:*)\nmetadata:\n  adk_additional_tools: inspect_image\n  requires:\n    bins: [lark-cli]\n---\n" + body
	for rel, data := range map[string]string{"SKILL.md": md, "references/info.md": "reference", "scripts/nested/run.sh": "script", "assets/template.txt": "asset", "assets/private/secret.txt": "protected"} {
		p := filepath.Join(dir, rel)
		if err := os.MkdirAll(filepath.Dir(p), 0700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(p, []byte(data), 0600); err != nil {
			t.Fatal(err)
		}
	}
	fallback := skill.NewFileSystemSource(fstest.MapFS{
		"sample/SKILL.md":                   &fstest.MapFile{Data: []byte("---\nname: sample\ndescription: bundled sample\n---\nBUNDLED")},
		"sample/references/builtin-only.md": &fstest.MapFile{Data: []byte("must not fall back")},
	})
	loader := workspace.Loader{Home: home}
	src := loader.SkillSource(fallback)
	ctx := context.Background()
	fms, err := src.ListFrontmatters(ctx)
	if err != nil || len(fms) != 1 || fms[0].Description != "local sample" {
		t.Fatalf("catalog = %v, %v", fms, err)
	}
	fm, err := src.LoadFrontmatter(ctx, "sample")
	if err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(fm.AllowedTools, []string{"Read", "Bash(go test:*)"}) || fm.Metadata["adk_additional_tools"] != "inspect_image" {
		t.Fatalf("metadata = %+v", fm)
	}
	if !strings.Contains(fm.Metadata["requires"], "lark-cli") {
		t.Fatalf("structured metadata was lost: %+v", fm.Metadata)
	}
	instructions, err := src.LoadInstructions(ctx, "sample")
	if err != nil || !strings.Contains(instructions, body) || !strings.Contains(instructions, dir) {
		t.Fatalf("full body or directory missing: %v", err)
	}
	resources, err := src.ListResources(ctx, "sample", "scripts")
	if err != nil || !reflect.DeepEqual(resources, []string{"scripts/nested/run.sh"}) {
		t.Fatalf("resources = %v, %v", resources, err)
	}
	for rel, want := range map[string]string{"references/info.md": "reference", "scripts/nested/run.sh": "script", "assets/template.txt": "asset"} {
		rc, err := src.LoadResource(ctx, "sample", rel)
		if err != nil {
			t.Fatal(err)
		}
		data, err := io.ReadAll(rc)
		_ = rc.Close()
		if err != nil || string(data) != want {
			t.Fatalf("%s = %q, %v", rel, data, err)
		}
	}
	if _, err := src.LoadResource(ctx, "sample", "references/builtin-only.md"); !errors.Is(err, skill.ErrResourceNotFound) {
		t.Fatalf("must not mix overridden resources: %v", err)
	}
	for _, rel := range []string{"../SKILL.md", "references/../../secret", "/etc/passwd", `references\..\secret`, "SKILL.md"} {
		if _, err := src.LoadResource(ctx, "sample", rel); !errors.Is(err, skill.ErrInvalidResourcePath) {
			t.Errorf("accepted invalid resource %q: %v", rel, err)
		}
	}
	protected := (workspace.Loader{Home: home, Denied: []string{filepath.Join(dir, "assets", "private")}}).SkillSource(nil)
	if _, err := protected.LoadResource(ctx, "sample", "assets/private/secret.txt"); !errors.Is(err, fs.ErrPermission) {
		t.Fatalf("protected resource: %v", err)
	}
	if err := os.WriteFile(filepath.Join(dir, "SKILL.md"), []byte(strings.Replace(md, body, "UPDATED_BODY", 1)), 0600); err != nil {
		t.Fatal(err)
	}
	instructions, err = src.LoadInstructions(ctx, "sample")
	if err != nil || !strings.Contains(instructions, "UPDATED_BODY") || strings.Contains(instructions, "END_OF_BODY") {
		t.Fatalf("skill was not refreshed: %v", err)
	}
}

func TestLocalSkillSourceSymlinksAndDeniedPaths(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("symlink creation requires privileges")
	}
	home := t.TempDir()
	realDir := t.TempDir()
	skillsDir := filepath.Join(home, ".agents", "skills")
	if err := os.MkdirAll(skillsDir, 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(filepath.Join(realDir, "references"), 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(realDir, "SKILL.md"), []byte("---\nname: linked\ndescription: linked skill\n---\nLINKED_BODY"), 0600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(realDir, "references", "info.md"), []byte("linked resource"), 0600); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(realDir, filepath.Join(skillsDir, "linked")); err != nil {
		t.Fatal(err)
	}
	outside := filepath.Join(t.TempDir(), "outside.txt")
	if err := os.WriteFile(outside, []byte("outside"), 0600); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(outside, filepath.Join(realDir, "references", "escape.txt")); err != nil {
		t.Fatal(err)
	}
	src := (workspace.Loader{Home: home}).SkillSource(nil)
	ctx := context.Background()
	body, err := src.LoadInstructions(ctx, "linked")
	if err != nil || !strings.Contains(body, "LINKED_BODY") {
		t.Fatalf("symlinked skill: %v", err)
	}
	rc, err := src.LoadResource(ctx, "linked", "references/info.md")
	if err != nil {
		t.Fatal(err)
	}
	_ = rc.Close()
	if _, err := src.LoadResource(ctx, "linked", "references/escape.txt"); !errors.Is(err, skill.ErrInvalidResourcePath) {
		t.Fatalf("escaped symlink: %v", err)
	}
	denied := (workspace.Loader{Home: home, Denied: []string{realDir}}).SkillSource(nil)
	fms, err := denied.ListFrontmatters(ctx)
	if err != nil || len(fms) != 0 {
		t.Fatalf("discovered denied skill: %v, %v", fms, err)
	}
}

func TestOfficialLocalSkillFrontmatter(t *testing.T) {
	for _, tail := range []string{"", "\r\nline\r\n"} {
		home := t.TempDir()
		dir := filepath.Join(home, ".agents", "skills", "sample")
		if err := os.MkdirAll(dir, 0700); err != nil {
			t.Fatal(err)
		}
		data := "---\r\nname: sample\r\ndescription: test\r\nversion: 2\r\nallowed_tools: Read Write\r\n---" + tail
		if err := os.WriteFile(filepath.Join(dir, "SKILL.md"), []byte(data), 0600); err != nil {
			t.Fatal(err)
		}
		src := workspace.Loader{Home: home}.SkillSource(nil)
		fm, err := src.LoadFrontmatter(t.Context(), "sample")
		if err != nil || !reflect.DeepEqual(fm.AllowedTools, []string{"Read", "Write"}) {
			t.Fatalf("frontmatter=%v err=%v", fm, err)
		}
	}
}
