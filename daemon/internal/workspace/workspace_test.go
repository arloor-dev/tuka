package workspace_test

import (
	"context"
	"database/sql"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/workspace"
	"github.com/glebarez/sqlite"
)

func TestContextScopePrecedenceAndProgressiveSkills(t *testing.T) {
	base := t.TempDir()
	home := filepath.Join(base, "home")
	root := filepath.Join(base, "repo")
	second := filepath.Join(base, "second")
	files := map[string]string{
		filepath.Join(home, ".codex", "AGENTS.md"):                             "codex-user-rule",
		filepath.Join(home, ".codex", "skills", ".system", "core", "SKILL.md"): "---\nname: core\ndescription: large skill body\n---\n" + strings.Repeat("BODY_CANARY", 10000),
		filepath.Join(home, ".agents", "AGENTS.md"):                            "user-rule",
		filepath.Join(base, "AGENTS.md"):                                       "parent-rule",
		filepath.Join(root, "AGENTS.md"):                                       "repo-rule",
		filepath.Join(root, "sub", "AGENTS.md"):                                "nested-rule",
		filepath.Join(second, "AGENTS.md"):                                     "second-rule",
		filepath.Join(home, ".agents", "skills", "build", "SKILL.md"):          "---\nname: build\ndescription: user build\n---\nSECRET_SKILL_BODY",
		filepath.Join(root, ".agents", "skills", "build", "SKILL.md"):          "---\nname: build\ndescription: project build\n---\nPROJECT_SKILL_BODY",
		filepath.Join(root, ".agents", "skills", "broken", "SKILL.md"):         "not a skill",
	}
	for path, data := range files {
		if err := os.MkdirAll(filepath.Dir(path), 0700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(path, []byte(data), 0600); err != nil {
			t.Fatal(err)
		}
	}
	loader := workspace.Loader{Home: home}
	c := loader.Load([]string{root, second})
	prompt := c.Prompt()
	for _, text := range []string{"user-rule", "parent-rule", "repo-rule", "second-rule"} {
		if !strings.Contains(prompt, text) {
			t.Fatalf("missing %s", text)
		}
	}
	for _, text := range []string{"codex-user-rule", "nested-rule", "SECRET_SKILL_BODY", "PROJECT_SKILL_BODY", "BODY_CANARY"} {
		if strings.Contains(prompt, text) {
			t.Fatalf("unexpectedly loaded %s", text)
		}
	}
	if len(c.Skills) != 2 || c.Skills[0].Description != "project build" || c.Skills[1].Name != "core" {
		t.Fatalf("skills: %#v", c.Skills)
	}
	if strings.Count(prompt, "parent-rule") != 1 {
		t.Fatal("duplicate ancestor rules")
	}
	if len(c.Warnings) != 1 {
		t.Fatalf("warnings: %v", c.Warnings)
	}
	if err := os.WriteFile(filepath.Join(root, "AGENTS.md"), []byte("updated-rule"), 0600); err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(loader.Load([]string{root}).Prompt(), "updated-rule") {
		t.Fatal("context not refreshed")
	}
}

func TestContextRejectsProtectedSymlinkAndOversizedRules(t *testing.T) {
	root := t.TempDir()
	denied := t.TempDir()
	secret := filepath.Join(denied, "secret")
	if err := os.WriteFile(secret, []byte("DO_NOT_LOAD"), 0600); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(secret, filepath.Join(root, "AGENTS.md")); err != nil {
		t.Fatal(err)
	}
	c := (workspace.Loader{Denied: []string{denied}}).Load([]string{root})
	if strings.Contains(c.Prompt(), "DO_NOT_LOAD") || len(c.Warnings) == 0 {
		t.Fatalf("protected context: %#v", c)
	}
	if err := os.Remove(filepath.Join(root, "AGENTS.md")); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(root, "AGENTS.md"), []byte(strings.Repeat("x", 65<<10)), 0600); err != nil {
		t.Fatal(err)
	}
	c = (workspace.Loader{}).Load([]string{root})
	if len(c.Instructions) != 0 || len(c.Warnings) == 0 {
		t.Fatal("oversized instructions accepted")
	}
}

func TestProjectsPersistValidateAndIsolateOwners(t *testing.T) {
	ctx := context.Background()
	path := filepath.Join(t.TempDir(), "projects.db")
	db, err := sql.Open(sqlite.DriverName, path)
	if err != nil {
		t.Fatal(err)
	}
	denied := t.TempDir()
	root := t.TempDir()
	second := t.TempDir()
	store, err := workspace.NewStore(ctx, db, []string{denied})
	if err != nil {
		t.Fatal(err)
	}
	p, err := store.Save(ctx, "alice", "", "Client + Server", []string{root, second, root})
	if err != nil {
		t.Fatal(err)
	}
	if len(p.Roots) != 2 {
		t.Fatal("roots not deduplicated")
	}
	if _, err := store.Get(ctx, "bob", p.ID); err != sql.ErrNoRows {
		t.Fatalf("other owner: %v", err)
	}
	if _, err := store.Save(ctx, "bob", p.ID, "stolen", []string{root}); err != sql.ErrNoRows {
		t.Fatalf("other owner update: %v", err)
	}
	for _, roots := range [][]string{nil, {"relative"}, {denied}, {filepath.Join(root, "missing")}} {
		if _, err := store.Save(ctx, "alice", "", "invalid", roots); err == nil {
			t.Fatalf("accepted invalid roots: %v", roots)
		}
	}
	if err := db.Close(); err != nil {
		t.Fatal(err)
	}
	db, err = sql.Open(sqlite.DriverName, path)
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	store, err = workspace.NewStore(ctx, db, []string{denied})
	if err != nil {
		t.Fatal(err)
	}
	restored, err := store.Get(ctx, "alice", p.ID)
	if err != nil {
		t.Fatal(err)
	}
	if restored.Name != p.Name || len(restored.Roots) != 2 {
		t.Fatalf("restored %#v", restored)
	}
}
