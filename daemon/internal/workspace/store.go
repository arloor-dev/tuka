// Package workspace owns local projects and invocation-scoped coding context.
package workspace

import (
	"context"
	"database/sql"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/google/uuid"
	"google.golang.org/adk/v2/session"
)

const ProjectKey = "projectId"
const RootsKey = "workspaceRoots"

type Project struct {
	ID        string   `json:"id"`
	Name      string   `json:"name"`
	Roots     []string `json:"roots"`
	UpdatedAt string   `json:"updatedAt"`
}

type Store struct {
	reader *sql.DB
	db     *sql.DB
	denied []string
}

func NewStore(ctx context.Context, db *sql.DB, denied []string) (*Store, error) {
	return NewStoreWithReader(ctx, db, db, denied)
}

func NewStoreWithReader(ctx context.Context, db, reader *sql.DB, denied []string) (*Store, error) {
	if reader == nil {
		return nil, fmt.Errorf("reader is required")
	}
	_, err := db.ExecContext(ctx, `CREATE TABLE IF NOT EXISTS projects (
 id TEXT PRIMARY KEY, user_id TEXT NOT NULL, name TEXT NOT NULL, roots TEXT NOT NULL, updated_at TEXT NOT NULL)`)
	if err != nil {
		return nil, err
	}
	return &Store{reader: reader, db: db, denied: denied}, nil
}

func NormalizeRoots(roots []string, denied []string) ([]string, error) {
	r, err := normalizeRoots(roots, denied, false)
	return r.Active, err
}

// RuntimeRoots is a transient view. Never replace a project's or session's
// bindings with Active: a moved directory may come back on the next turn.
type RuntimeRoots struct {
	Active  []string
	Missing []string
}

func ResolveRoots(roots, denied []string) (RuntimeRoots, error) {
	return normalizeRoots(roots, denied, true)
}

func (l Loader) sessionRoots(state session.ReadonlyState) (RuntimeRoots, error) {
	roots := SessionRoots(state, l.Fallback)
	if len(roots) == 0 {
		// A standalone skill catalog can have only user skills and no cwd.
		return RuntimeRoots{}, nil
	}
	return ResolveRoots(roots, l.Denied)
}

func normalizeRoots(roots, denied []string, allowMissing bool) (RuntimeRoots, error) {
	if len(roots) == 0 || len(roots) > 32 {
		return RuntimeRoots{}, fmt.Errorf("工作区需要 1 到 32 个文件夹")
	}
	var result RuntimeRoots
	seen := map[string]bool{}
	for _, root := range roots {
		root = strings.TrimSpace(root)
		if !filepath.IsAbs(root) {
			return RuntimeRoots{}, fmt.Errorf("工作区必须使用绝对路径：%s", root)
		}
		resolved, err := filepath.EvalSymlinks(filepath.Clean(root))
		var info os.FileInfo
		if err == nil {
			info, err = os.Stat(resolved)
		}
		if allowMissing && os.IsNotExist(err) {
			result.Missing = append(result.Missing, root)
			continue
		}
		if err != nil {
			return RuntimeRoots{}, fmt.Errorf("工作区不可用 %s: %w", root, err)
		}
		if !info.IsDir() {
			return RuntimeRoots{}, fmt.Errorf("工作区不是文件夹：%s", root)
		}
		for _, dir := range denied {
			if Within(dir, resolved) {
				return RuntimeRoots{}, fmt.Errorf("不能使用应用数据目录作为工作区")
			}
		}
		if !seen[resolved] {
			result.Active = append(result.Active, resolved)
			seen[resolved] = true
		}
	}
	if len(result.Active) == 0 {
		return RuntimeRoots{}, fmt.Errorf("工作区不可用，绑定的目录均不存在：%s", strings.Join(result.Missing, "、"))
	}
	return result, nil
}

func Within(parent, path string) bool {
	// macOS /var and /private/var (and user symlinks) must share one policy.
	if resolved, err := filepath.EvalSymlinks(parent); err == nil {
		parent = resolved
	}
	if resolved, err := filepath.EvalSymlinks(path); err == nil {
		path = resolved
	}
	rel, err := filepath.Rel(parent, path)
	return err == nil && rel != ".." && !strings.HasPrefix(rel, ".."+string(filepath.Separator))
}

func deriveProjectName(root string) string {
	cleaned := filepath.Clean(strings.TrimSpace(root))
	base := filepath.Base(cleaned)
	if base == "" || base == "." || base == string(filepath.Separator) {
		base = cleaned
	}
	runes := []rune(strings.TrimSpace(base))
	if len(runes) == 0 {
		return "workspace"
	}
	if len(runes) > 100 {
		return string(runes[:100])
	}
	return string(runes)
}

func (s *Store) Save(ctx context.Context, user, id, name string, roots []string) (Project, error) {
	normalized, err := NormalizeRoots(roots, s.denied)
	if err != nil {
		return Project{}, err
	}
	name = strings.TrimSpace(name)
	if name == "" {
		name = deriveProjectName(normalized[0])
	}
	if len([]rune(name)) > 100 {
		return Project{}, fmt.Errorf("项目名称不能超过 100 个字符")
	}
	data, _ := json.Marshal(normalized)
	p := Project{ID: id, Name: name, Roots: normalized, UpdatedAt: time.Now().UTC().Format(time.RFC3339Nano)}
	if id == "" {
		p.ID = uuid.NewString()
		_, err = s.db.ExecContext(ctx, `INSERT INTO projects VALUES (?, ?, ?, ?, ?)`, p.ID, user, p.Name, string(data), p.UpdatedAt)
	} else {
		var result sql.Result
		result, err = s.db.ExecContext(ctx, `UPDATE projects SET name=?, roots=?, updated_at=? WHERE id=? AND user_id=?`, p.Name, string(data), p.UpdatedAt, id, user)
		if err == nil {
			n, e := result.RowsAffected()
			err = e
			if n == 0 && err == nil {
				err = sql.ErrNoRows
			}
		}
	}
	return p, err
}

func (s *Store) List(ctx context.Context, user string) ([]Project, error) {
	rows, err := s.reader.QueryContext(ctx, `SELECT id,name,roots,updated_at FROM projects WHERE user_id=? ORDER BY name,id`, user)
	if err != nil {
		return nil, err
	}
	defer func() { _ = rows.Close() }()
	result := []Project{}
	for rows.Next() {
		var p Project
		var roots string
		if err := rows.Scan(&p.ID, &p.Name, &roots, &p.UpdatedAt); err != nil {
			return nil, err
		}
		if err := json.Unmarshal([]byte(roots), &p.Roots); err != nil {
			return nil, err
		}
		result = append(result, p)
	}
	return result, rows.Err()
}

func (s *Store) Get(ctx context.Context, user, id string) (Project, error) {
	var p Project
	var roots string
	err := s.reader.QueryRowContext(ctx, `SELECT id,name,roots,updated_at FROM projects WHERE user_id=? AND id=?`, user, id).Scan(&p.ID, &p.Name, &roots, &p.UpdatedAt)
	if err == nil {
		err = json.Unmarshal([]byte(roots), &p.Roots)
	}
	return p, err
}

func (s *Store) Delete(ctx context.Context, user, id string) error {
	result, err := s.db.ExecContext(ctx, `DELETE FROM projects WHERE id=? AND user_id=?`, id, user)
	if err != nil {
		return err
	}
	n, err := result.RowsAffected()
	if err != nil {
		return err
	}
	if n == 0 {
		return sql.ErrNoRows
	}
	return nil
}

// SessionRoots accepts both in-memory and SQLite JSON-decoded state.
func SessionRoots(state session.ReadonlyState, fallback string) []string {
	var value any
	if state != nil {
		value, _ = state.Get(RootsKey)
	}
	return RootsFromValue(value, fallback)
}

// RootsFromValue applies the same legacy fallback for ADK and catalog reads.
func RootsFromValue(value any, fallback string) []string {
	switch v := value.(type) {
	case []string:
		if len(v) > 0 {
			return append([]string(nil), v...)
		}
	case []any:
		roots := []string{}
		for _, item := range v {
			if p, ok := item.(string); ok && p != "" {
				roots = append(roots, p)
			}
		}
		if len(roots) > 0 {
			return roots
		}
	}
	if fallback != "" {
		return []string{fallback}
	}
	return nil
}

func SessionProject(state session.ReadonlyState) string {
	value, _ := state.Get(ProjectKey)
	id, _ := value.(string)
	return id
}
