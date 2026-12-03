// Package userskill implements local filesystem-backed custom agent skills:
// each skill lives directly at <root>/<skill-name>/SKILL.md alongside its
// optional scripts/, references/, and assets/ subdirectories.
package userskill

import (
	"context"
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io/fs"
	"net/http"
	"os"
	"path"
	"path/filepath"
	"sort"
	"strings"
	"sync"
	"time"

	"google.golang.org/adk/v2/tool/skilltoolset/skill"
)

var (
	// ErrNotFound reports that the requested skill does not exist.
	ErrNotFound = errors.New("user skill not found")
	// ErrAlreadyExists reports a name collision on create or rename.
	ErrAlreadyExists = errors.New("user skill already exists")
)

// Resource describes one auxiliary file inside a local skill directory.
type Resource struct {
	Path        string `json:"path"`
	SHA256      string `json:"sha256"`
	Size        int64  `json:"size"`
	ContentType string `json:"contentType"`
	LocalPath   string `json:"localPath,omitempty"`
}

// Skill is one local custom skill loaded from disk.
type Skill struct {
	UserID       string
	Directory    string
	Frontmatter  skill.Frontmatter
	Instructions string
	RawSkillMD   string
	Resources    []Resource
	CreatedAt    time.Time
	UpdatedAt    time.Time
}

// Store manages local skill directories under a single root path.
type Store struct {
	root string
	mu   sync.RWMutex
}

// NewStore creates or opens the local user skills directory.
func NewStore(root string) (*Store, error) {
	root = strings.TrimSpace(root)
	if root == "" {
		return nil, fmt.Errorf("user skills directory is required")
	}
	absRoot, err := filepath.Abs(root)
	if err != nil {
		return nil, fmt.Errorf("resolve user skills directory: %w", err)
	}
	if err := os.MkdirAll(absRoot, 0o700); err != nil {
		return nil, fmt.Errorf("create user skills directory: %w", err)
	}
	return &Store{root: absRoot}, nil
}

// Root returns the absolute root directory containing user skills.
func (s *Store) Root() string {
	if s == nil {
		return ""
	}
	return s.root
}

// SkillDir returns the absolute directory for one skill name.
func (s *Store) SkillDir(name string) string {
	return filepath.Join(s.root, name)
}

// List scans all valid skills under root ordered deterministically by name.
func (s *Store) List(_ context.Context) ([]Skill, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()

	entries, err := os.ReadDir(s.root)
	if errors.Is(err, os.ErrNotExist) {
		return nil, nil
	}
	if err != nil {
		return nil, fmt.Errorf("read user skills directory: %w", err)
	}
	var skills []Skill
	for _, entry := range entries {
		name := entry.Name()
		if !entry.IsDir() || strings.HasPrefix(name, ".") {
			continue
		}
		record, loadErr := s.loadSkillLocked(name)
		if loadErr != nil {
			continue
		}
		skills = append(skills, record)
	}
	sort.Slice(skills, func(i, j int) bool {
		return skills[i].Frontmatter.Name < skills[j].Frontmatter.Name
	})
	return skills, nil
}

// Get loads one skill by name or returns ErrNotFound.
func (s *Store) Get(_ context.Context, name string) (Skill, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	if !isSafeDirName(name) {
		return Skill{}, ErrNotFound
	}
	return s.loadSkillLocked(name)
}

// Count returns how many skills currently exist.
func (s *Store) Count(ctx context.Context) (int, error) {
	skills, err := s.List(ctx)
	if err != nil {
		return 0, err
	}
	return len(skills), nil
}

// ReadResource reads the raw bytes of a resource file belonging to a skill.
func (s *Store) ReadResource(_ context.Context, skillName, resourcePath string) ([]byte, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	if !isSafeDirName(skillName) {
		return nil, ErrNotFound
	}
	if err := validateResourcePath(resourcePath); err != nil {
		return nil, err
	}
	target := filepath.Join(s.root, skillName, filepath.FromSlash(resourcePath))
	data, err := os.ReadFile(target)
	if errors.Is(err, os.ErrNotExist) {
		return nil, ErrNotFound
	}
	if err != nil {
		return nil, fmt.Errorf("read skill resource %q: %w", resourcePath, err)
	}
	return data, nil
}

// Write atomically writes a new or updated skill directory, supporting rename.
func (s *Store) Write(_ context.Context, existingName, newName string, skillMD []byte, resources []UploadFile) (Skill, error) {
	s.mu.Lock()
	defer s.mu.Unlock()

	if !isSafeDirName(newName) {
		return Skill{}, validationErrorf("技能名 %q 无效", newName)
	}
	targetDir := filepath.Join(s.root, newName)
	if existingName == "" {
		if _, err := os.Stat(targetDir); err == nil {
			return Skill{}, ErrAlreadyExists
		}
	} else {
		if !isSafeDirName(existingName) {
			return Skill{}, ErrNotFound
		}
		existingDir := filepath.Join(s.root, existingName)
		if _, err := os.Stat(existingDir); errors.Is(err, os.ErrNotExist) {
			return Skill{}, ErrNotFound
		}
		if existingName != newName {
			if _, err := os.Stat(targetDir); err == nil {
				return Skill{}, ErrAlreadyExists
			}
		}
	}

	stagingDir := filepath.Join(s.root, ".staging-"+randomHex(8))
	if err := os.MkdirAll(stagingDir, 0o700); err != nil {
		return Skill{}, fmt.Errorf("create skill staging directory: %w", err)
	}
	cleanupStaging := true
	defer func() {
		if cleanupStaging {
			_ = os.RemoveAll(stagingDir)
		}
	}()

	if err := os.WriteFile(filepath.Join(stagingDir, "SKILL.md"), skillMD, 0o600); err != nil {
		return Skill{}, fmt.Errorf("write SKILL.md: %w", err)
	}
	for _, file := range resources {
		dest := filepath.Join(stagingDir, filepath.FromSlash(file.Path))
		if err := os.MkdirAll(filepath.Dir(dest), 0o700); err != nil {
			return Skill{}, fmt.Errorf("create resource directory for %q: %w", file.Path, err)
		}
		mode := fs.FileMode(0o600)
		if strings.HasPrefix(file.Path, "scripts/") {
			mode = 0o700
		}
		if err := os.WriteFile(dest, file.Content, mode); err != nil {
			return Skill{}, fmt.Errorf("write resource %q: %w", file.Path, err)
		}
	}

	if existingName != "" {
		oldDir := filepath.Join(s.root, existingName)
		backupDir := filepath.Join(s.root, ".backup-"+randomHex(8))
		if err := os.Rename(oldDir, backupDir); err != nil {
			return Skill{}, fmt.Errorf("prepare skill replacement: %w", err)
		}
		if err := os.Rename(stagingDir, targetDir); err != nil {
			_ = os.Rename(backupDir, oldDir)
			return Skill{}, fmt.Errorf("commit skill replacement: %w", err)
		}
		cleanupStaging = false
		_ = os.RemoveAll(backupDir)
	} else {
		if err := os.Rename(stagingDir, targetDir); err != nil {
			return Skill{}, fmt.Errorf("commit new skill: %w", err)
		}
		cleanupStaging = false
	}

	return s.loadSkillLocked(newName)
}

// Delete removes a skill directory from disk.
func (s *Store) Delete(_ context.Context, name string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if !isSafeDirName(name) {
		return ErrNotFound
	}
	targetDir := filepath.Join(s.root, name)
	if _, err := os.Stat(targetDir); errors.Is(err, os.ErrNotExist) {
		return ErrNotFound
	}
	if err := os.RemoveAll(targetDir); err != nil {
		return fmt.Errorf("delete skill directory: %w", err)
	}
	return nil
}

func (s *Store) loadSkillLocked(dirName string) (Skill, error) {
	skillDir := filepath.Join(s.root, dirName)
	skillMDPath := filepath.Join(skillDir, "SKILL.md")
	raw, err := os.ReadFile(skillMDPath)
	if errors.Is(err, os.ErrNotExist) {
		return Skill{}, ErrNotFound
	}
	if err != nil {
		return Skill{}, fmt.Errorf("read SKILL.md for %q: %w", dirName, err)
	}
	info, err := os.Stat(skillMDPath)
	if err != nil {
		return Skill{}, fmt.Errorf("stat SKILL.md for %q: %w", dirName, err)
	}
	fm, instructions, err := skill.ParseBytes(raw)
	if err != nil {
		return Skill{}, fmt.Errorf("parse SKILL.md for %q: %w", dirName, err)
	}
	resources, err := scanResources(skillDir)
	if err != nil {
		return Skill{}, err
	}
	modTime := info.ModTime().UTC()
	return Skill{
		Directory:    skillDir,
		Frontmatter:  *fm,
		Instructions: instructions,
		RawSkillMD:   string(raw),
		Resources:    resources,
		CreatedAt:    modTime,
		UpdatedAt:    modTime,
	}, nil
}

func scanResources(skillDir string) ([]Resource, error) {
	resources := make([]Resource, 0)
	for _, topDir := range []string{"scripts", "references", "assets"} {
		subRoot := filepath.Join(skillDir, topDir)
		if _, err := os.Stat(subRoot); errors.Is(err, os.ErrNotExist) {
			continue
		}
		err := filepath.WalkDir(subRoot, func(fullPath string, d fs.DirEntry, walkErr error) error {
			if walkErr != nil {
				return walkErr
			}
			if d.IsDir() {
				if strings.HasPrefix(d.Name(), ".") || d.Name() == "__pycache__" {
					return filepath.SkipDir
				}
				return nil
			}
			rel, relErr := filepath.Rel(skillDir, fullPath)
			if relErr != nil {
				return relErr
			}
			slashRel := filepath.ToSlash(rel)
			if shouldIgnoreResourcePath(slashRel) {
				return nil
			}
			content, readErr := os.ReadFile(fullPath)
			if readErr != nil {
				return readErr
			}
			sum := sha256.Sum256(content)
			ct := detectResourceContentType(slashRel, content)
			resources = append(resources, Resource{
				Path:        slashRel,
				SHA256:      hex.EncodeToString(sum[:]),
				Size:        int64(len(content)),
				ContentType: ct,
				LocalPath:   fullPath,
			})
			return nil
		})
		if err != nil {
			return nil, fmt.Errorf("scan skill resources in %q: %w", skillDir, err)
		}
	}
	sort.Slice(resources, func(i, j int) bool { return resources[i].Path < resources[j].Path })
	return resources, nil
}

func detectResourceContentType(resourcePath string, content []byte) string {
	switch strings.ToLower(path.Ext(resourcePath)) {
	case ".md", ".markdown":
		return "text/markdown; charset=utf-8"
	case ".py":
		return "text/x-python; charset=utf-8"
	case ".sh", ".bash":
		return "text/x-shellscript; charset=utf-8"
	case ".json":
		return "application/json; charset=utf-8"
	case ".yaml", ".yml":
		return "application/yaml; charset=utf-8"
	case ".txt":
		return "text/plain; charset=utf-8"
	}
	if len(content) == 0 {
		return "application/octet-stream"
	}
	sample := content
	if len(sample) > 512 {
		sample = sample[:512]
	}
	return http.DetectContentType(sample)
}

func isSafeDirName(name string) bool {
	if name == "" || name == "." || name == ".." {
		return false
	}
	if strings.ContainsAny(name, `/\`) || strings.HasPrefix(name, ".") {
		return false
	}
	return true
}

func randomHex(n int) string {
	b := make([]byte, n)
	_, _ = rand.Read(b)
	return hex.EncodeToString(b)
}
