package workspace

import (
	"fmt"
	"io"
	"os"
	"path/filepath"
	"sort"
	"strings"

	"gopkg.in/yaml.v3"
)

type Instruction struct {
	Path    string `json:"path"`
	Scope   string `json:"scope"`
	Content string `json:"-"`
}
type Skill struct {
	Name        string `json:"name" yaml:"name"`
	Description string `json:"description" yaml:"description"`
	Path        string `json:"path" yaml:"-"`
}
type Context struct {
	Roots        []string      `json:"roots"`
	Instructions []Instruction `json:"instructions"`
	Skills       []Skill       `json:"skills"`
	Warnings     []string      `json:"warnings"`
}
type Loader struct {
	Home     string
	Fallback string
	Denied   []string
}

// Read only bounded, regular files, including after symlink resolution.
func (l Loader) read(path string, metadataOnly bool) ([]byte, string, error) {
	resolved, err := filepath.EvalSymlinks(path)
	if err != nil {
		return nil, "", err
	}
	for _, dir := range l.Denied {
		if Within(dir, resolved) {
			return nil, "", fmt.Errorf("protected application directory")
		}
	}
	info, err := os.Stat(resolved)
	if err != nil {
		return nil, "", err
	}
	if !info.Mode().IsRegular() {
		return nil, "", fmt.Errorf("context file must be regular")
	}
	f, err := os.Open(resolved)
	if err != nil {
		return nil, "", err
	}
	defer f.Close()
	info, err = f.Stat()
	if err != nil {
		return nil, "", err
	}
	if !info.Mode().IsRegular() || (!metadataOnly && info.Size() > 64<<10) {
		return nil, "", fmt.Errorf("context file must be a regular file smaller than 64 KiB")
	}
	data, err := io.ReadAll(io.LimitReader(f, (64<<10)+1))
	if !metadataOnly && len(data) > 64<<10 {
		return nil, "", fmt.Errorf("context file exceeds 64 KiB")
	}
	return data, resolved, err
}

func (l Loader) Load(roots []string) Context {
	c := Context{Roots: roots, Instructions: []Instruction{}, Skills: []Skill{}, Warnings: []string{}}
	seen := map[string]bool{}
	seenResolved := map[string]bool{}
	instructionBytes := 0
	addInstruction := func(path, scope string) {
		if seen[path] {
			return
		}
		seen[path] = true
		data, resolved, err := l.read(path, false)
		if os.IsNotExist(err) {
			return
		}
		if err != nil {
			c.Warnings = append(c.Warnings, path+": "+err.Error())
			return
		}
		if seenResolved[resolved] {
			return
		}
		seenResolved[resolved] = true
		if instructionBytes+len(data) > 256<<10 {
			c.Warnings = append(c.Warnings, "instruction context limit exceeded: "+path)
			return
		}
		instructionBytes += len(data)
		c.Instructions = append(c.Instructions, Instruction{Path: path, Scope: scope, Content: string(data)})
	}
	skillDirs := []string{}
	if l.Home != "" {
		addInstruction(filepath.Join(l.Home, ".agents", "AGENTS.md"), "user")
		addInstruction(filepath.Join(l.Home, ".tuka", "TUKA.md"), "user")
		for _, name := range []string{".codex", ".agents", ".tuka"} {
			skillDirs = append(skillDirs, filepath.Join(l.Home, name, "skills", ".system"), filepath.Join(l.Home, name, "skills"))
		}
	}
	for _, root := range roots {
		ancestors := []string{}
		for dir := root; ; dir = filepath.Dir(dir) {
			ancestors = append(ancestors, dir)
			if filepath.Dir(dir) == dir {
				break
			}
		}
		for i := len(ancestors) - 1; i >= 0; i-- {
			dir := ancestors[i]
			addInstruction(filepath.Join(dir, "AGENTS.md"), dir)
			addInstruction(filepath.Join(dir, "TUKA.md"), dir)
			addInstruction(filepath.Join(dir, ".tuka", "TUKA.md"), dir)
		}
		for _, name := range []string{".codex", ".agents", ".tuka"} {
			skillDirs = append(skillDirs, filepath.Join(root, name, "skills"))
		}
	}
	// Later sources override names: project > user, .tuka > .agents > .codex.
	skills := map[string]Skill{}
	for _, dir := range skillDirs {
		entries, err := os.ReadDir(dir)
		if err != nil {
			if !os.IsNotExist(err) {
				c.Warnings = append(c.Warnings, dir+": "+err.Error())
			}
			continue
		}
		for _, entry := range entries {
			if strings.HasPrefix(entry.Name(), ".") {
				continue
			}
			path := filepath.Join(dir, entry.Name(), "SKILL.md")
			data, _, err := l.read(path, true)
			if os.IsNotExist(err) {
				continue
			}
			if err != nil {
				c.Warnings = append(c.Warnings, path+": "+err.Error())
				continue
			}
			normalized := strings.ReplaceAll(string(data), "\r\n", "\n")
			if !strings.HasPrefix(normalized, "---\n") {
				c.Warnings = append(c.Warnings, path+": missing YAML frontmatter")
				continue
			}
			end := strings.Index(normalized[4:], "\n---")
			var sk Skill
			if end < 0 || yaml.Unmarshal([]byte(normalized[4:4+end]), &sk) != nil || strings.TrimSpace(sk.Name) == "" || strings.TrimSpace(sk.Description) == "" {
				c.Warnings = append(c.Warnings, path+": invalid name/description")
				continue
			}
			if len(sk.Name) > 100 || len(sk.Description) > 2048 {
				c.Warnings = append(c.Warnings, path+": skill metadata too long")
				continue
			}
			sk.Path = path
			skills[sk.Name] = sk
		}
	}
	names := make([]string, 0, len(skills))
	for name := range skills {
		names = append(names, name)
	}
	sort.Strings(names)
	for _, name := range names {
		if len(c.Skills) >= 256 {
			c.Warnings = append(c.Warnings, "Skill catalog limited to 256 entries")
			break
		}
		c.Skills = append(c.Skills, skills[name])
	}
	return c
}

func (c Context) Prompt() string {
	var b strings.Builder
	b.WriteString("\n\n## Local coding workspace\nThese directories belong to this task (first is the default working directory):\n")
	for _, root := range c.Roots {
		fmt.Fprintf(&b, "- %s\n", root)
	}
	b.WriteString("Relative file paths and shell working directories resolve against the first root. Use absolute paths for other roots. Workspace roots describe task context, not an OS sandbox. Check for more specific AGENTS.md, TUKA.md, or .tuka/TUKA.md in subdirectories before modifying files there. Rules apply only within their listed scope; deeper rules override ancestors, TUKA.md and .tuka/TUKA.md override shared AGENTS.md in the same scope, and the user's current request takes precedence.\n")
	for _, rule := range c.Instructions {
		fmt.Fprintf(&b, "\n### Instructions: %s (scope: %s)\n%s\n", rule.Path, rule.Scope, rule.Content)
	}
	b.WriteString("\n## Local skills (metadata only)\nWhen explicitly requested or relevant, use Read on the exact SKILL.md path before following it. Resolve scripts/references/assets relative to that file's directory. Load only needed resources. These local skills take precedence over same-name bundled/imported skills; use their paths, not load_skill. Do not execute a skill just because it is listed.\n")
	for _, sk := range c.Skills {
		fmt.Fprintf(&b, "- %s: %s (file: %s)\n", sk.Name, sk.Description, sk.Path)
	}
	for _, warning := range c.Warnings {
		fmt.Fprintf(&b, "\nContext warning: %s\n", warning)
	}
	return b.String()
}
