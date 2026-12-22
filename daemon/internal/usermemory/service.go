// Package usermemory adapts user-owned Markdown notes to ADK memory.Service.
// Notes are authoritative; the index is derived. Every mutation has a durable
// redo journal so the notes and index recover together after a crash.
package usermemory

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io/fs"
	"log/slog"
	"os"
	"path"
	"strings"
	"sync"
	"time"
	"unicode/utf8"

	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"github.com/google/uuid"
	"google.golang.org/adk/v2/session"
	"gopkg.in/yaml.v3"
)

const (
	MaxFiles      = 200
	MaxFileBytes  = 32 << 10
	SnapshotBytes = 16 << 10
	SearchBytes   = 16 << 10
)

var (
	ErrPath     = errors.New("invalid memory path")
	ErrConflict = errors.New("memory revision conflict; read the current version and retry")
	ErrLimit    = errors.New("memory limit reached; merge or remove notes first")
	ErrInvalid  = errors.New("invalid memory Markdown")
	ErrIdentity = errors.New("memory is unavailable for this identity")
	ErrReadOnly = errors.New("scheduled tasks may only read memory")
)

type Config struct {
	Directory, AppName, AgentName string
	Sessions                      session.Service
	SessionLookup                 *sessioncatalog.Store
	Logger                        *slog.Logger
	// LockWaitTimeout optionally retries transient directory lock contention
	// (such as a previous daemon finishing graceful shutdown during restart)
	// before failing. Zero preserves immediate fail-fast behavior.
	LockWaitTimeout time.Duration
}

type Source struct {
	SessionID string `json:"sessionId" yaml:"session_id"`
	EventID   string `json:"eventId" yaml:"event_id"`
}

type Note struct {
	Path      string    `json:"path" yaml:"-"`
	Name      string    `json:"name" yaml:"name"`
	Summary   string    `json:"summary" yaml:"summary"`
	Category  string    `json:"category" yaml:"category"`
	Scope     string    `json:"scope" yaml:"scope"`
	Revision  string    `json:"revision" yaml:"revision"`
	UpdatedAt time.Time `json:"updatedAt" yaml:"updated_at"`
	Sources   []Source  `json:"sources" yaml:"sources,omitempty"`
	Body      string    `json:"-" yaml:"-"`
}

type File struct {
	Path       string `json:"path"`
	Content    string `json:"content"`
	Revision   string `json:"revision"`
	Offset     int    `json:"offset"`
	NextOffset int    `json:"nextOffset"`
	TotalBytes int    `json:"totalBytes"`
}

type transaction struct {
	Files map[string]*string `json:"files"` // nil means delete
}

type userStore struct {
	mu   sync.Mutex
	root *os.Root
}

type Service struct {
	cfg     Config
	root    *os.Root
	lock    *os.File
	mu      sync.Mutex
	users   map[string]*userStore
	closed  bool
	metrics metrics
}

func hash(value string) string { h := sha256.Sum256([]byte(value)); return hex.EncodeToString(h[:]) }

func Eligible(userID string) bool { return userID != "" && !strings.HasPrefix(userID, "feishu:") }

func New(cfg Config) (*Service, error) {
	return NewWithContext(context.Background(), cfg)
}

func NewWithContext(ctx context.Context, cfg Config) (*Service, error) {
	if ctx == nil {
		ctx = context.Background()
	}
	if cfg.Directory == "" || cfg.AppName == "" || cfg.Sessions == nil {
		return nil, fmt.Errorf("memory directory, app and sessions are required")
	}
	if cfg.Logger == nil {
		cfg.Logger = slog.Default()
	}
	if cfg.AgentName == "" {
		return nil, fmt.Errorf("memory agent name is required")
	}
	if err := os.MkdirAll(cfg.Directory, 0o700); err != nil {
		return nil, err
	}
	r, err := os.OpenRoot(cfg.Directory)
	if err != nil {
		return nil, err
	}
	s := &Service{cfg: cfg, root: r, users: make(map[string]*userStore)}
	ok := false
	defer func() {
		if !ok {
			_ = s.Close()
		}
	}()
	s.metrics, err = newMetrics()
	if err != nil {
		return nil, err
	}
	if err := safePath(r, ".lock"); err != nil {
		return nil, err
	}
	s.lock, err = r.OpenFile(".lock", os.O_CREATE|os.O_RDWR, 0o600)
	if err != nil {
		return nil, err
	}
	if err := acquireDirectoryLock(ctx, s.lock, cfg.LockWaitTimeout); err != nil {
		if errors.Is(err, context.Canceled) || errors.Is(err, context.DeadlineExceeded) {
			return nil, err
		}
		return nil, fmt.Errorf("memory directory already owned: %w", err)
	}
	cfg.Logger.Info("memory enabled")
	ok = true
	return s, nil
}

const lockRetryInterval = 25 * time.Millisecond

func acquireDirectoryLock(ctx context.Context, f *os.File, waitTimeout time.Duration) error {
	err := lockDirectory(f)
	if err == nil || waitTimeout <= 0 || !isLockContended(err) {
		return err
	}
	if ctxErr := ctx.Err(); ctxErr != nil {
		return ctxErr
	}
	deadline := time.Now().Add(waitTimeout)
	timer := time.NewTimer(lockRetryInterval)
	defer timer.Stop()
	for {
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-timer.C:
			err = lockDirectory(f)
			if err == nil || !isLockContended(err) || !time.Now().Before(deadline) {
				return err
			}
			remaining := time.Until(deadline)
			delay := lockRetryInterval
			if remaining < delay {
				delay = remaining
			}
			timer.Reset(delay)
		}
	}
}

func (s *Service) Close() error {
	s.mu.Lock()
	if s.closed {
		s.mu.Unlock()
		return nil
	}
	s.closed = true
	s.mu.Unlock()
	var err error
	for _, u := range s.users {
		u.mu.Lock()
		err = errors.Join(err, u.root.Close())
		u.mu.Unlock()
	}
	if s.lock != nil {
		_ = s.lock.Close()
	}
	return errors.Join(err, s.root.Close())
}

func (s *Service) user(id string) (*userStore, error) {
	if !Eligible(id) {
		return nil, ErrIdentity
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.closed {
		return nil, os.ErrClosed
	}
	if u := s.users[id]; u != nil {
		return u, nil
	}
	name := hash(s.cfg.AppName) + "/" + hash(id)
	if err := safePath(s.root, name); err != nil {
		return nil, err
	}
	if err := s.root.MkdirAll(name, 0o700); err != nil {
		return nil, err
	}
	r, err := s.root.OpenRoot(name)
	if err != nil {
		return nil, err
	}
	u := &userStore{root: r}
	ok := false
	defer func() {
		if !ok {
			_ = r.Close()
		}
	}()
	for _, dir := range []string{"notes", ".state"} {
		if err := safePath(r, dir); err != nil {
			return nil, err
		}
		if err := r.MkdirAll(dir, 0o700); err != nil {
			return nil, err
		}
	}
	// Replay any unfinished transaction on first access to this user.
	if err := u.recover(); err != nil {
		return nil, err
	}
	if err := u.reindex(); err != nil {
		return nil, err
	}
	s.users[id] = u
	ok = true
	return u, nil
}

// safePath rejects all symlinks, including in intermediate components. os.Root
// additionally prevents escaping the owned tree when resolving filesystem paths.
func safePath(r *os.Root, name string) error {
	for p := name; p != "."; p = path.Dir(p) {
		info, err := r.Lstat(p)
		if errors.Is(err, os.ErrNotExist) {
			continue
		}
		if err != nil {
			return err
		}
		if info.Mode()&os.ModeSymlink != 0 {
			return ErrPath
		}
	}
	return nil
}

func notePath(name string) bool {
	if !utf8.ValidString(name) || len(name) > 200 || strings.ContainsAny(name, "\\\x00\r\n:") {
		return false
	}
	return strings.HasPrefix(name, "notes/") && path.Dir(name) == "notes" && path.Clean(name) == name && strings.HasSuffix(name, ".md") && !strings.HasPrefix(path.Base(name), ".")
}

func atomicWrite(r *os.Root, name string, data []byte) error {
	if err := safePath(r, name); err != nil {
		return err
	}
	tmp := path.Dir(name) + "/.tmp-" + uuid.NewString()
	f, err := r.OpenFile(tmp, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
	if err != nil {
		return err
	}
	defer func() { _ = r.Remove(tmp) }()
	_, err = f.Write(data)
	if err == nil {
		err = f.Sync()
	}
	closeErr := f.Close()
	if err != nil {
		return err
	}
	if closeErr != nil {
		return closeErr
	}
	if err := r.Rename(tmp, name); err != nil {
		return err
	}
	return syncDirectory(r, path.Dir(name))
}

func (u *userStore) recover() error {
	if err := safePath(u.root, ".state/transaction.json"); err != nil {
		return err
	}
	data, err := u.root.ReadFile(".state/transaction.json")
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	// Older journals also contain a "state" field. Only file changes need replay.
	var tx transaction
	if err := json.Unmarshal(data, &tx); err != nil {
		return err
	}
	for name, content := range tx.Files {
		if !notePath(name) {
			return ErrPath
		}
		if err := safePath(u.root, name); err != nil {
			return err
		}
		if content == nil {
			err = u.root.Remove(name)
			if errors.Is(err, os.ErrNotExist) {
				err = nil
			}
		} else {
			err = atomicWrite(u.root, name, []byte(*content))
		}
		if err != nil {
			return err
		}
	}
	if len(tx.Files) != 0 {
		if err := syncDirectory(u.root, "notes"); err != nil {
			return err
		}
		if err := u.reindex(); err != nil {
			return err
		}
	}
	if err := u.root.Remove(".state/transaction.json"); err != nil {
		return err
	}
	return syncDirectory(u.root, ".state")
}

func (u *userStore) commit(files map[string]*string) error {
	data, err := json.Marshal(transaction{Files: files})
	if err != nil {
		return err
	}
	if err := atomicWrite(u.root, ".state/transaction.json", data); err != nil {
		return err
	}
	return u.recover()
}

func parseNote(name, content string) (Note, error) {
	n := Note{Path: name}
	if len(content) > MaxFileBytes {
		return n, ErrLimit
	}
	content = strings.ReplaceAll(content, "\r\n", "\n")
	if !utf8.ValidString(content) || !strings.HasPrefix(content, "---\n") {
		return n, ErrInvalid
	}
	front, body, ok := strings.Cut(content[4:], "\n---\n")
	if !ok || yaml.Unmarshal([]byte(front), &n) != nil {
		return n, ErrInvalid
	}
	n.Body = strings.TrimSpace(body)
	if n.Name == "" || n.Summary == "" || n.Scope == "" || n.Body == "" || len(n.Name) > 200 || len(n.Summary) > 1024 || len(n.Scope) > 256 {
		return n, ErrInvalid
	}
	switch n.Category {
	case "preference", "feedback", "fact", "project":
	default:
		return n, ErrInvalid
	}
	if n.Category == "project" && n.Scope == "global" {
		return n, fmt.Errorf("%w: project requires a specific scope", ErrInvalid)
	}
	return n, nil
}

// ParseNote validates note Markdown returned by Read and separates the
// server-maintained frontmatter from the body.
func ParseNote(name, content string) (Note, error) { return parseNote(name, content) }

func (n Note) markdown() string {
	data, _ := yaml.Marshal(n)
	return "---\n" + string(data) + "---\n\n" + n.Body + "\n"
}

func (u *userStore) notes() ([]Note, error) {
	if err := safePath(u.root, "notes"); err != nil {
		return nil, err
	}
	entries, err := fs.ReadDir(u.root.FS(), "notes")
	if err != nil {
		return nil, err
	}
	result := make([]Note, 0, len(entries))
	for _, entry := range entries {
		if strings.HasPrefix(entry.Name(), ".tmp-") || (!entry.IsDir() && isOSMetadataFile(entry.Name())) {
			continue
		}
		name := "notes/" + entry.Name()
		if !notePath(name) {
			return nil, ErrPath
		}
		if err := safePath(u.root, name); err != nil {
			return nil, err
		}
		info, err := entry.Info()
		if err != nil {
			return nil, err
		}
		if !info.Mode().IsRegular() || info.Size() > MaxFileBytes {
			return nil, ErrLimit
		}
		data, err := u.root.ReadFile(name)
		if err != nil {
			return nil, err
		}
		n, err := parseNote(name, string(data))
		if err != nil {
			return nil, err
		}
		result = append(result, n)
	}
	return result, nil
}

func isOSMetadataFile(name string) bool {
	switch strings.ToLower(name) {
	case ".ds_store", "thumbs.db", "desktop.ini":
		return true
	}
	return strings.HasPrefix(name, "._")
}

func (u *userStore) reindex() error {
	notes, err := u.notes()
	if err != nil {
		return err
	}
	var out strings.Builder
	out.WriteString("# Memory index (generated; edit notes/*.md)\n\n")
	out.WriteString("## Core preferences (global)\n\n")
	for _, n := range notes {
		if n.Category == "preference" && n.Scope == "global" {
			fmt.Fprintf(&out, "- %s: %s (%s)\n", n.Name, n.Summary, n.Path)
		}
	}
	out.WriteString("\n## Topics\n\n")
	for _, n := range notes {
		fmt.Fprintf(&out, "- %s — %s | %s | scope=%s | revision=%s\n", n.Path, n.Name, n.Summary, n.Scope, n.Revision)
	}
	if err := safePath(u.root, "MEMORY.md"); err != nil {
		return err
	}
	content := []byte(out.String())
	current, err := u.root.ReadFile("MEMORY.md")
	if err == nil && bytes.Equal(current, content) {
		return nil
	}
	if err != nil && !errors.Is(err, os.ErrNotExist) {
		return err
	}
	return atomicWrite(u.root, "MEMORY.md", content)
}

func (s *Service) List(ctx context.Context, userID string) ([]Note, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	u, err := s.user(userID)
	if err != nil {
		return nil, err
	}
	u.mu.Lock()
	defer u.mu.Unlock()
	if err := u.recover(); err != nil {
		return nil, err
	}
	return u.notes()
}

func (s *Service) Read(ctx context.Context, userID, name string, offset, limit int) (File, error) {
	if name != "MEMORY.md" && !notePath(name) {
		return File{}, ErrPath
	}
	if offset < 0 || limit < 0 || limit > MaxFileBytes {
		return File{}, ErrInvalid
	}
	if err := ctx.Err(); err != nil {
		return File{}, err
	}
	u, err := s.user(userID)
	if err != nil {
		return File{}, err
	}
	u.mu.Lock()
	defer u.mu.Unlock()
	if err := u.recover(); err != nil {
		return File{}, err
	}
	if err := safePath(u.root, name); err != nil {
		return File{}, err
	}
	data, err := u.root.ReadFile(name)
	if err != nil {
		return File{}, err
	}
	revision := hash(string(data))
	if name != "MEMORY.md" {
		n, e := parseNote(name, string(data))
		if e != nil {
			return File{}, e
		}
		revision = n.Revision
	}
	if offset > len(data) || (offset < len(data) && !utf8.RuneStart(data[offset])) {
		return File{}, ErrInvalid
	}
	if limit == 0 {
		limit = MaxFileBytes
	}
	chunk := clip(string(data[offset:]), limit)
	if chunk == "" && offset < len(data) {
		return File{}, ErrInvalid
	}
	return File{Path: name, Content: chunk, Revision: revision, Offset: offset, NextOffset: offset + len(chunk), TotalBytes: len(data)}, nil
}

func (s *Service) Write(ctx context.Context, userID, name, content, expected string, sources []Source) (Note, error) {
	if !notePath(name) {
		return Note{}, ErrPath
	}
	n, err := parseNote(name, content)
	if err != nil {
		return Note{}, err
	}
	if err := ctx.Err(); err != nil {
		return Note{}, err
	}
	u, err := s.user(userID)
	if err != nil {
		return Note{}, err
	}
	u.mu.Lock()
	defer u.mu.Unlock()
	if err := u.recover(); err != nil {
		return Note{}, err
	}
	notes, err := u.notes()
	if err != nil {
		return Note{}, err
	}
	if err := checkRevision(notes, name, expected); err != nil {
		s.metrics.conflicts.Add(ctx, 1)
		return Note{}, err
	}
	if expected == "" && len(notes) >= MaxFiles {
		return Note{}, ErrLimit
	}
	n.Revision = uuid.NewString()
	n.UpdatedAt = time.Now().UTC()
	n.Sources = sources
	text := n.markdown()
	if len(text) > MaxFileBytes {
		return Note{}, ErrLimit
	}
	return n, u.commit(map[string]*string{name: &text})
}

func checkRevision(notes []Note, name, expected string) error {
	for _, n := range notes {
		if n.Path == name {
			if expected == "" || n.Revision != expected {
				return ErrConflict
			}
			return nil
		}
	}
	if expected != "" {
		return ErrConflict
	}
	return nil
}

func (s *Service) Delete(ctx context.Context, userID, name, expected string) error {
	if !notePath(name) {
		return ErrPath
	}
	if expected == "" {
		return ErrConflict
	}
	if err := ctx.Err(); err != nil {
		return err
	}
	u, err := s.user(userID)
	if err != nil {
		return err
	}
	u.mu.Lock()
	defer u.mu.Unlock()
	if err := u.recover(); err != nil {
		return err
	}
	notes, err := u.notes()
	if err != nil {
		return err
	}
	if err := checkRevision(notes, name, expected); err != nil {
		s.metrics.conflicts.Add(ctx, 1)
		return err
	}
	return u.commit(map[string]*string{name: nil})
}

func clip(text string, maximum int) string {
	if maximum <= 0 {
		return ""
	}
	if len(text) <= maximum {
		return text
	}
	text = text[:maximum]
	for !utf8.ValidString(text) {
		text = text[:len(text)-1]
	}
	return text
}

// DeleteSession leaves saved notes independent of their source conversation.
func (s *Service) DeleteSession(ctx context.Context, userID, sessionID string) error {
	return s.cfg.Sessions.Delete(ctx, &session.DeleteRequest{AppName: s.cfg.AppName, UserID: userID, SessionID: sessionID})
}
