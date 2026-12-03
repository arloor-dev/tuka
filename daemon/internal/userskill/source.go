package userskill

import (
	"bytes"
	"context"
	"fmt"
	"io"
	"log/slog"
	"path"
	"strings"

	"google.golang.org/adk/v2/tool/skilltoolset/skill"
)

// Source adapts the local filesystem skill store to ADK's skill.Source.
// Skills are merged after built-in skills and listed in deterministic name
// order to preserve provider prompt-cache stability.
type Source struct {
	store    *Store
	reserved map[string]struct{}
	logger   *slog.Logger
}

// NewSource builds an ADK skill.Source backed directly by the local skills folder.
func NewSource(store *Store, reservedNames []string, logger *slog.Logger) *Source {
	reserved := make(map[string]struct{}, len(reservedNames))
	for _, name := range reservedNames {
		reserved[name] = struct{}{}
	}
	if logger == nil {
		logger = slog.Default()
	}
	return &Source{store: store, reserved: reserved, logger: logger}
}

var _ skill.Source = (*Source)(nil)

// ListFrontmatters returns all local custom skills ordered by name.
func (s *Source) ListFrontmatters(ctx context.Context) ([]*skill.Frontmatter, error) {
	if s == nil || s.store == nil {
		return nil, nil
	}
	records, err := s.store.List(ctx)
	if err != nil {
		s.logger.Warn("local user skill listing degraded to empty", "error", err)
		return nil, nil
	}
	frontmatters := make([]*skill.Frontmatter, 0, len(records))
	for _, record := range records {
		if _, isReserved := s.reserved[record.Frontmatter.Name]; isReserved {
			continue
		}
		fm := record.Frontmatter
		frontmatters = append(frontmatters, &fm)
	}
	return frontmatters, nil
}

// ListResources lists resource paths of one skill filtered by subpath.
func (s *Source) ListResources(ctx context.Context, name, subpath string) ([]string, error) {
	record, err := s.get(ctx, name)
	if err != nil {
		return nil, err
	}
	prefix := strings.Trim(path.Clean("/"+subpath), "/")
	var paths []string
	for _, resource := range record.Resources {
		if prefix == "" || resource.Path == prefix || strings.HasPrefix(resource.Path, prefix+"/") {
			paths = append(paths, resource.Path)
		}
	}
	return paths, nil
}

// LoadFrontmatter returns one skill's frontmatter.
func (s *Source) LoadFrontmatter(ctx context.Context, name string) (*skill.Frontmatter, error) {
	record, err := s.get(ctx, name)
	if err != nil {
		return nil, err
	}
	fm := record.Frontmatter
	return &fm, nil
}

// LoadInstructions returns the skill's Markdown body, appending the local
// skill directory when scripts or assets exist so shell can run them directly.
func (s *Source) LoadInstructions(ctx context.Context, name string) (string, error) {
	record, err := s.get(ctx, name)
	if err != nil {
		return "", err
	}
	if len(record.Resources) == 0 {
		return record.Instructions, nil
	}
	return strings.TrimRight(record.Instructions, "\n") +
		"\n\n---\nLocal skill directory (accessible via shell): `" + record.Directory + "`\n", nil
}

// LoadResource opens a skill's auxiliary resource directly from disk.
func (s *Source) LoadResource(ctx context.Context, name, resourcePath string) (io.ReadCloser, error) {
	if _, err := s.get(ctx, name); err != nil {
		return nil, err
	}
	data, err := s.store.ReadResource(ctx, name, resourcePath)
	if err != nil {
		return nil, err
	}
	return io.NopCloser(bytes.NewReader(data)), nil
}

func (s *Source) get(ctx context.Context, name string) (Skill, error) {
	if s == nil || s.store == nil {
		return Skill{}, fmt.Errorf("%w: %s", ErrNotFound, name)
	}
	if _, isReserved := s.reserved[name]; isReserved {
		return Skill{}, fmt.Errorf("%w: %s", ErrNotFound, name)
	}
	return s.store.Get(ctx, name)
}
