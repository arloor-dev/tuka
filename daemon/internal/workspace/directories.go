package workspace

import (
	"context"
	"crypto/sha256"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"sort"
	"strings"
)

// HasSensitivePathSegment reports whether path traverses a known credential or key directory.
func HasSensitivePathSegment(path string) bool {
	for _, part := range strings.Split(filepath.ToSlash(path), "/") {
		switch strings.ToLower(part) {
		case ".ssh", ".gnupg", ".aws", ".azure", ".kube", ".docker", ".password-store", "keychains", ".pki", ".gcloud":
			return true
		}
	}
	return false
}

// BrowseRoot validates typed paths as well as paths supplied by the picker.
func BrowseRoot(path string, denied []string) (string, error) {
	if !filepath.IsAbs(path) || strings.HasPrefix(path, `\\`) || strings.HasPrefix(path, "//") {
		return "", os.ErrPermission
	}
	resolved, err := filepath.EvalSymlinks(filepath.Clean(path))
	if err != nil {
		return "", err
	}
	if strings.HasPrefix(resolved, `\\`) {
		return "", os.ErrPermission
	}
	if HasSensitivePathSegment(resolved) {
		return "", os.ErrPermission
	}
	for _, d := range denied {
		if Within(d, resolved) {
			return "", os.ErrPermission
		}
	}
	info, err := os.Stat(resolved)
	if err != nil {
		return "", err
	}
	if !info.IsDir() {
		return "", os.ErrInvalid
	}
	return resolved, nil
}

type DirectoryEntry struct {
	Name       string `json:"name"`
	Path       string `json:"path"`
	Selectable bool   `json:"selectable"`
}
type DirectoryPage struct {
	Fallback    bool             `json:"fallback"`
	Breadcrumbs []DirectoryEntry `json:"breadcrumbs"`
	Platform    string           `json:"platform"`
	Home        string           `json:"home"`
	Current     string           `json:"current"`
	Parent      string           `json:"parent"`
	Roots       []string         `json:"roots"`
	Entries     []DirectoryEntry `json:"entries"`
	NextCursor  string           `json:"nextCursor"`
}

func (l Loader) Browse(ctx context.Context, path, cursor string, limit int) (DirectoryPage, error) {
	page := DirectoryPage{Platform: runtime.GOOS, Home: l.Home, Entries: []DirectoryEntry{}, Roots: []string{}}
	if path == "" {
		path = l.Home
		if _, err := BrowseRoot(path, l.Denied); err != nil {
			path = l.Fallback
			page.Home = path
			page.Fallback = true
		}
	}
	current, err := BrowseRoot(path, l.Denied)
	if err != nil {
		return page, err
	}
	page.Current = current
	page.Parent = filepath.Dir(current)
	for dir := current; dir != filepath.Dir(dir); dir = filepath.Dir(dir) {
		page.Breadcrumbs = append(page.Breadcrumbs, DirectoryEntry{filepath.Base(dir), dir, true})
	}
	slices.Reverse(page.Breadcrumbs)
	if runtime.GOOS == "windows" {
		for drive := 'A'; drive <= 'Z'; drive++ {
			root := fmt.Sprintf(`%c:\`, drive)
			if _, err := os.Stat(root); err == nil {
				page.Roots = append(page.Roots, root)
			}
		}
	} else {
		page.Roots = []string{"/"}
	}
	dir, err := os.Open(current)
	if err != nil {
		return page, err
	}
	defer dir.Close()
	info, err := dir.Stat()
	if err != nil {
		return page, err
	}
	prefix := fmt.Sprintf("%x-", sha256.Sum256([]byte(fmt.Sprintf("%s:%d", current, info.ModTime().UnixNano()))))
	offset := 0
	if cursor != "" {
		if _, err := fmt.Sscanf(cursor, prefix+"%d", &offset); err != nil || offset < 0 || offset > 1000000 {
			return page, os.ErrInvalid
		}
	}
	if limit <= 0 {
		limit = 100
	}
	limit = min(limit, 200)
	// Bound work even for directories containing hundreds of thousands of files.
	scanned := 0
	for scanned < offset+4096 && len(page.Entries) < limit {
		if err := ctx.Err(); err != nil {
			return page, err
		}
		batch, err := dir.ReadDir(128)
		if err == io.EOF {
			break
		}
		if err != nil {
			return page, err
		}
		for _, e := range batch {
			scanned++
			if scanned <= offset || (!e.IsDir() && e.Type()&os.ModeSymlink == 0) {
				continue
			}
			resolved, err := BrowseRoot(filepath.Join(current, e.Name()), l.Denied)
			if err == nil {
				page.Entries = append(page.Entries, DirectoryEntry{e.Name(), resolved, true})
			}
			if len(page.Entries) == limit {
				break
			}
		}
	}
	if len(page.Entries) == limit || scanned >= offset+4096 {
		page.NextCursor = fmt.Sprintf("%s%d", prefix, scanned)
	}
	sort.Slice(page.Entries, func(i, j int) bool { return page.Entries[i].Name < page.Entries[j].Name })
	return page, nil
}
