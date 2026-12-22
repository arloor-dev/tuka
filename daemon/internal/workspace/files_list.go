package workspace

import (
	"context"
	"io/fs"
	"path/filepath"
	"sort"
	"strings"
)

const (
	defaultFileListLimit = 60
	maxFileListLimit     = 200
	maxWalkedEntries     = 6000
)

// WorkspaceFileEntry describes one searchable file inside a workspace root.
type WorkspaceFileEntry struct {
	Root       string `json:"root"`
	RootName   string `json:"rootName"`
	RelPath    string `json:"relPath"`
	FullPath   string `json:"fullPath"`
	Name       string `json:"name"`
	IsMarkdown bool   `json:"isMarkdown"`
}

var skippedWalkDirs = map[string]struct{}{
	".git":         {},
	"node_modules": {},
	"target":       {},
	"dist":         {},
	"build":        {},
	".next":        {},
	".nuxt":        {},
	".turbo":       {},
	".cache":       {},
	"vendor":       {},
	".venv":        {},
	"venv":         {},
	"__pycache__":  {},
	".idea":        {},
	".gradle":      {},
}

func isMarkdownPath(name string) bool {
	lower := strings.ToLower(name)
	return strings.HasSuffix(lower, ".md") || strings.HasSuffix(lower, ".markdown") || strings.HasSuffix(lower, ".mdx")
}

// ListWorkspaceFiles performs a bounded search across workspace roots for quick file
// opening and Markdown preview in the right sidebar.
func ListWorkspaceFiles(ctx context.Context, roots []string, denied []string, query string, markdownOnly bool, limit int) []WorkspaceFileEntry {
	if limit <= 0 {
		limit = defaultFileListLimit
	}
	if limit > maxFileListLimit {
		limit = maxFileListLimit
	}
	needle := strings.ToLower(strings.TrimSpace(query))
	results := make([]WorkspaceFileEntry, 0, min(limit, 32))
	visited := 0

	for _, rawRoot := range roots {
		if ctx.Err() != nil || visited >= maxWalkedEntries {
			break
		}
		root := filepath.Clean(strings.TrimSpace(rawRoot))
		if root == "" {
			continue
		}
		rootName := filepath.Base(root)
		if rootName == "" || rootName == "." || rootName == string(filepath.Separator) {
			rootName = root
		}
		_ = filepath.WalkDir(root, func(path string, d fs.DirEntry, err error) error {
			if err != nil {
				return nil
			}
			if ctx.Err() != nil || visited >= maxWalkedEntries {
				return fs.SkipAll
			}
			if path == root {
				return nil
			}
			visited++
			name := d.Name()
			if d.IsDir() {
				if _, skip := skippedWalkDirs[name]; skip {
					return filepath.SkipDir
				}
				for _, deny := range denied {
					if Within(deny, path) {
						return filepath.SkipDir
					}
				}
				return nil
			}
			if !d.Type().IsRegular() {
				return nil
			}
			md := isMarkdownPath(name)
			if markdownOnly && !md {
				return nil
			}
			rel, relErr := filepath.Rel(root, path)
			if relErr != nil {
				return nil
			}
			relSlash := filepath.ToSlash(rel)
			if needle != "" && !strings.Contains(strings.ToLower(relSlash), needle) && !strings.Contains(strings.ToLower(rootName+"/"+relSlash), needle) {
				return nil
			}
			results = append(results, WorkspaceFileEntry{
				Root:       root,
				RootName:   rootName,
				RelPath:    relSlash,
				FullPath:   path,
				Name:       name,
				IsMarkdown: md,
			})
			return nil
		})
	}

	sort.Slice(results, func(i, j int) bool {
		a, b := results[i], results[j]
		if needle != "" {
			aName := strings.Contains(strings.ToLower(a.Name), needle)
			bName := strings.Contains(strings.ToLower(b.Name), needle)
			if aName != bName {
				return aName
			}
		}
		if a.IsMarkdown != b.IsMarkdown {
			return a.IsMarkdown
		}
		if len(a.RelPath) != len(b.RelPath) {
			return len(a.RelPath) < len(b.RelPath)
		}
		return a.RelPath < b.RelPath
	})
	if len(results) > limit {
		results = results[:limit]
	}
	return results
}
