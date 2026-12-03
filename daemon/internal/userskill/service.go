package userskill

import (
	"context"
	"errors"
	"fmt"
	"io/fs"
	"log/slog"
	"os"
	"path"
	"path/filepath"
	"strings"
	"unicode/utf8"

	"google.golang.org/adk/v2/tool/skilltoolset/skill"
)

const (
	// MaxSkillMDBytes bounds the SKILL.md file.
	MaxSkillMDBytes = 1 << 20
	// MaxResourceBytes caps a single auxiliary file inside a skill.
	MaxResourceBytes = 50 << 20
	// MaxResourcesPerSkill bounds the auxiliary file count of one skill.
	MaxResourcesPerSkill = 50
	// MaxSkillsPerUser bounds how many custom skills can be installed locally.
	MaxSkillsPerUser = 50
)

// ValidationError marks user-correctable problems; the API maps it to HTTP 400.
type ValidationError struct{ Message string }

func (e *ValidationError) Error() string { return e.Message }

func validationErrorf(format string, args ...any) error {
	return &ValidationError{Message: fmt.Sprintf(format, args...)}
}

// IsValidationError reports whether err is user-correctable input.
func IsValidationError(err error) bool {
	var validationError *ValidationError
	return errors.As(err, &validationError)
}

// UploadFile is one file of a skill upload addressed by its skill-relative path.
type UploadFile struct {
	Path    string
	Content []byte
}

// Upload is a full parsed skill submission. Updates replace the whole skill.
type Upload struct {
	SkillMD   []byte
	Resources []UploadFile
}

// Service validates and persists local custom skills on disk.
type Service struct {
	store    *Store
	reserved map[string]struct{}
	logger   *slog.Logger
}

// NewService wires the local filesystem store and built-in reserved names.
func NewService(store *Store, reservedNames []string, logger *slog.Logger) *Service {
	reserved := make(map[string]struct{}, len(reservedNames))
	for _, name := range reservedNames {
		reserved[name] = struct{}{}
	}
	if logger == nil {
		logger = slog.Default()
	}
	return &Service{store: store, reserved: reserved, logger: logger}
}

// Root returns the absolute local skills root directory.
func (s *Service) Root() string {
	if s == nil || s.store == nil {
		return ""
	}
	return s.store.Root()
}

// List returns all local custom skills ordered deterministically by name.
func (s *Service) List(ctx context.Context, _ string) ([]Skill, error) {
	return s.store.List(ctx)
}

// Get returns one local custom skill or ErrNotFound.
func (s *Service) Get(ctx context.Context, _, name string) (Skill, error) {
	return s.store.Get(ctx, name)
}

// Create validates and writes a new local custom skill directory.
func (s *Service) Create(ctx context.Context, _ string, upload Upload) (Skill, error) {
	upload.Resources = dropIgnoredResources(upload.Resources)
	frontmatter, _, err := s.validateUpload(upload)
	if err != nil {
		return Skill{}, err
	}
	count, err := s.store.Count(ctx)
	if err != nil {
		return Skill{}, err
	}
	if count >= MaxSkillsPerUser {
		return Skill{}, validationErrorf("最多创建 %d 个自定义技能", MaxSkillsPerUser)
	}
	return s.store.Write(ctx, "", frontmatter.Name, upload.SkillMD, upload.Resources)
}

// Update validates and replaces an existing local skill (allowing rename).
func (s *Service) Update(ctx context.Context, _, name string, upload Upload) (Skill, error) {
	if _, err := s.store.Get(ctx, name); err != nil {
		return Skill{}, err
	}
	upload.Resources = dropIgnoredResources(upload.Resources)
	frontmatter, _, err := s.validateUpload(upload)
	if err != nil {
		return Skill{}, err
	}
	return s.store.Write(ctx, name, frontmatter.Name, upload.SkillMD, upload.Resources)
}

// Delete removes one local skill directory.
func (s *Service) Delete(ctx context.Context, _, name string) error {
	return s.store.Delete(ctx, name)
}

// ImportDirectory imports a local directory containing SKILL.md and optional
// scripts/, references/, assets/ into the managed local skills root.
func (s *Service) ImportDirectory(ctx context.Context, userID, sourceDir string) (Skill, error) {
	sourceDir = strings.TrimSpace(sourceDir)
	if sourceDir == "" {
		return Skill{}, validationErrorf("请选择有效的技能目录")
	}
	absDir, err := filepath.Abs(sourceDir)
	if err != nil {
		return Skill{}, validationErrorf("无法解析技能目录路径：%v", err)
	}
	info, err := os.Stat(absDir)
	if err != nil || !info.IsDir() {
		return Skill{}, validationErrorf("目录 %q 不存在或不是文件夹", sourceDir)
	}
	skillMD, err := os.ReadFile(filepath.Join(absDir, "SKILL.md"))
	if err != nil {
		return Skill{}, validationErrorf("所选目录缺少 SKILL.md 文件")
	}
	var resources []UploadFile
	for _, sub := range []string{"scripts", "references", "assets"} {
		subDir := filepath.Join(absDir, sub)
		if _, statErr := os.Stat(subDir); errors.Is(statErr, os.ErrNotExist) {
			continue
		}
		walkErr := filepath.WalkDir(subDir, func(p string, d fs.DirEntry, wErr error) error {
			if wErr != nil {
				return wErr
			}
			if d.IsDir() {
				if strings.HasPrefix(d.Name(), ".") || d.Name() == "__pycache__" {
					return filepath.SkipDir
				}
				return nil
			}
			rel, err := filepath.Rel(absDir, p)
			if err != nil {
				return err
			}
			slashRel := filepath.ToSlash(rel)
			if shouldIgnoreResourcePath(slashRel) {
				return nil
			}
			data, err := os.ReadFile(p)
			if err != nil {
				return err
			}
			resources = append(resources, UploadFile{Path: slashRel, Content: data})
			return nil
		})
		if walkErr != nil {
			return Skill{}, fmt.Errorf("read import directory: %w", walkErr)
		}
	}
	return s.Create(ctx, userID, Upload{SkillMD: skillMD, Resources: resources})
}

func (s *Service) validateUpload(upload Upload) (*skill.Frontmatter, string, error) {
	if len(upload.SkillMD) == 0 {
		return nil, "", validationErrorf("缺少 SKILL.md 文件")
	}
	if len(upload.SkillMD) > MaxSkillMDBytes {
		return nil, "", validationErrorf("SKILL.md 不能超过 1 MiB")
	}
	if !utf8.Valid(upload.SkillMD) {
		return nil, "", validationErrorf("SKILL.md 必须是有效的 UTF-8 文本")
	}
	frontmatter, instructions, err := skill.ParseBytes(upload.SkillMD)
	if err != nil {
		return nil, "", validationErrorf("SKILL.md 格式无效：%v", err)
	}
	if _, isReserved := s.reserved[frontmatter.Name]; isReserved {
		return nil, "", validationErrorf("技能名 %q 与内置技能冲突", frontmatter.Name)
	}
	if strings.TrimSpace(instructions) == "" {
		return nil, "", validationErrorf("SKILL.md 必须包含 Markdown 指令正文")
	}
	if len(upload.Resources) > MaxResourcesPerSkill {
		return nil, "", validationErrorf("每个技能最多包含 %d 个资源文件", MaxResourcesPerSkill)
	}
	seenPaths := make(map[string]struct{}, len(upload.Resources))
	for _, file := range upload.Resources {
		if err := validateResourcePath(file.Path); err != nil {
			return nil, "", err
		}
		if _, duplicate := seenPaths[file.Path]; duplicate {
			return nil, "", validationErrorf("资源路径 %q 重复", file.Path)
		}
		seenPaths[file.Path] = struct{}{}
		if len(file.Content) > MaxResourceBytes {
			return nil, "", validationErrorf("资源 %q 超过 50 MiB 上限", file.Path)
		}
	}
	return frontmatter, instructions, nil
}

func dropIgnoredResources(files []UploadFile) []UploadFile {
	if len(files) == 0 {
		return files
	}
	kept := make([]UploadFile, 0, len(files))
	for _, file := range files {
		if shouldIgnoreResourcePath(file.Path) {
			continue
		}
		kept = append(kept, file)
	}
	return kept
}

func shouldIgnoreResourcePath(resourcePath string) bool {
	normalized := strings.ToLower(strings.ReplaceAll(resourcePath, "\\", "/"))
	for _, segment := range strings.Split(normalized, "/") {
		if segment == "" {
			continue
		}
		if strings.HasPrefix(segment, ".") && segment != "." && segment != ".." {
			return true
		}
		switch segment {
		case "__pycache__", "__macosx", "node_modules", "thumbs.db", "desktop.ini":
			return true
		}
		switch path.Ext(segment) {
		case ".pyc", ".pyo", ".pyd", ".class", ".so", ".dylib", ".o":
			return true
		}
	}
	return false
}

func validateResourcePath(resourcePath string) error {
	if resourcePath == "" || len(resourcePath) > 255 {
		return validationErrorf("资源路径长度必须在 1 到 255 之间")
	}
	if strings.Contains(resourcePath, "\\") || strings.HasPrefix(resourcePath, "/") {
		return validationErrorf("资源路径 %q 必须是使用 / 分隔的相对路径", resourcePath)
	}
	if path.Clean(resourcePath) != resourcePath {
		return validationErrorf("资源路径 %q 不是规范化路径", resourcePath)
	}
	segments := strings.Split(resourcePath, "/")
	if len(segments) < 2 {
		return validationErrorf("资源路径 %q 必须位于 scripts/、references/ 或 assets/ 目录下", resourcePath)
	}
	switch segments[0] {
	case "scripts", "references", "assets":
	default:
		return validationErrorf("资源路径 %q 必须位于 scripts/、references/ 或 assets/ 目录下", resourcePath)
	}
	for _, segment := range segments {
		if segment == "" || segment == "." || segment == ".." {
			return validationErrorf("资源路径 %q 包含无效的路径段", resourcePath)
		}
	}
	return nil
}
