package harness

import (
	"context"
	"fmt"
	"io"
	"os"
	"sort"
	"strings"

	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/skilltoolset"
	"google.golang.org/adk/v2/tool/skilltoolset/skill"
)

func loadBuiltinSkills(ctx context.Context, skillsDir string, required []string) (skill.Source, []string, error) {
	return loadBuiltinSkillsFiltered(ctx, skillsDir, required, nil)
}

func loadBuiltinSkillsFiltered(ctx context.Context, skillsDir string, required []string, excluded []string) (skill.Source, []string, error) {
	source := skill.NewFileSystemSource(os.DirFS(skillsDir))
	preloaded, _, err := skill.WithCompletePreloadSource(ctx, source)
	if err != nil {
		return nil, nil, fmt.Errorf("preload skills from %q: %w", skillsDir, err)
	}
	var effective skill.Source = preloaded
	if len(excluded) > 0 {
		excludeSet := make(map[string]struct{}, len(excluded))
		for _, name := range excluded {
			if cleaned := strings.TrimSpace(name); cleaned != "" {
				excludeSet[cleaned] = struct{}{}
			}
		}
		if len(excludeSet) > 0 {
			effective = &filteredSkillSource{inner: preloaded, excluded: excludeSet}
		}
	}
	for _, name := range required {
		if _, err := effective.LoadFrontmatter(ctx, name); err != nil {
			return nil, nil, fmt.Errorf("load required %s skill: %w", name, err)
		}
	}
	frontmatters, err := effective.ListFrontmatters(ctx)
	if err != nil {
		return nil, nil, fmt.Errorf("list built-in skills: %w", err)
	}
	names := make([]string, 0, len(frontmatters))
	for _, frontmatter := range frontmatters {
		names = append(names, frontmatter.Name)
	}
	sort.Strings(names)
	if len(names) == 0 {
		return nil, nil, nil
	}
	return effective, names, nil
}

type filteredSkillSource struct {
	inner    skill.Source
	excluded map[string]struct{}
}

func (s *filteredSkillSource) isExcluded(name string) bool {
	_, ok := s.excluded[strings.TrimSpace(name)]
	return ok
}

func (s *filteredSkillSource) ListFrontmatters(ctx context.Context) ([]*skill.Frontmatter, error) {
	all, err := s.inner.ListFrontmatters(ctx)
	if err != nil {
		return nil, err
	}
	filtered := make([]*skill.Frontmatter, 0, len(all))
	for _, fm := range all {
		if fm == nil || s.isExcluded(fm.Name) {
			continue
		}
		filtered = append(filtered, fm)
	}
	return filtered, nil
}

func (s *filteredSkillSource) LoadFrontmatter(ctx context.Context, name string) (*skill.Frontmatter, error) {
	if s.isExcluded(name) {
		return nil, skill.ErrSkillNotFound
	}
	return s.inner.LoadFrontmatter(ctx, name)
}

func (s *filteredSkillSource) LoadInstructions(ctx context.Context, name string) (string, error) {
	if s.isExcluded(name) {
		return "", skill.ErrSkillNotFound
	}
	return s.inner.LoadInstructions(ctx, name)
}

func (s *filteredSkillSource) ListResources(ctx context.Context, name, subDir string) ([]string, error) {
	if s.isExcluded(name) {
		return nil, skill.ErrSkillNotFound
	}
	return s.inner.ListResources(ctx, name, subDir)
}

func (s *filteredSkillSource) LoadResource(ctx context.Context, name, relPath string) (io.ReadCloser, error) {
	if s.isExcluded(name) {
		return nil, skill.ErrSkillNotFound
	}
	return s.inner.LoadResource(ctx, name, relPath)
}

const skillSystemInstruction = `技能按需渐进加载：仅当任务确实适用或用户指定时，先调用 load_skill(name="<SKILL_NAME>") 读取完整说明并简短告知用户，再按需用 load_skill_resource 读取 references/assets/scripts。勿把技能列表当成必做任务。`

func newSkillToolset(ctx context.Context, source skill.Source) (tool.Toolset, error) {
	result, err := skilltoolset.New(ctx, skilltoolset.Config{
		Source:            source,
		SystemInstruction: skillSystemInstruction,
	})
	if err != nil {
		return nil, fmt.Errorf("create skill toolset: %w", err)
	}
	return result, nil
}
