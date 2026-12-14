// Package usermemory adapts user-owned Markdown notes to ADK memory.Service.
// Notes are authoritative; the index is derived. Every mutation has a durable
// redo journal so note changes and queue progress recover together after a crash.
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
	"maps"
	"os"
	"path"
	"strings"
	"sync"
	"sync/atomic"
	"time"
	"unicode/utf8"

	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"github.com/google/uuid"
	"google.golang.org/adk/v2/model"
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
	ErrPath                 = errors.New("invalid memory path")
	ErrConflict             = errors.New("memory revision conflict; read the current version and retry")
	ErrLimit                = errors.New("memory limit reached; merge or remove notes first")
	ErrInvalid              = errors.New("invalid memory Markdown")
	ErrIdentity             = errors.New("memory is unavailable for this identity")
	ErrReadOnly             = errors.New("scheduled tasks may only read memory")
	ErrConsolidationRunning = errors.New("memory consolidation is already running")
)

type Config struct {
	Directory, AppName, AgentName string
	Sessions                      session.Service
	SessionLookup                 *sessioncatalog.Store
	ProjectName                   func(ctx context.Context, userID, projectID string) (string, error)
	Model                         model.LLM // The dedicated memory bridge, with ThinkingMedium.
	Logger                        *slog.Logger
	IdleAfter                     time.Duration
	AutoConsolidate               *bool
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

type job struct {
	InvocationID string    `json:"invocationId"`
	SessionID    string    `json:"sessionId"`
	CreatedAt    time.Time `json:"createdAt"`
	Ready        bool      `json:"ready"`
	Attempts     int       `json:"attempts"`
	NextAttempt  time.Time `json:"nextAttempt"`
}

type userState struct {
	UserID              string               `json:"userId"`
	Jobs                map[string]job       `json:"jobs"`
	Completed           map[string]bool      `json:"completed"`
	LastActivity        time.Time            `json:"lastActivity"`
	SessionLastActivity map[string]time.Time `json:"sessionLastActivity,omitempty"`
	ManualBarrier       time.Time            `json:"manualBarrier"` // Legacy global cutoff.
	Generation          uint64               `json:"generation"`
	Deleted             map[string]time.Time `json:"deleted"`
	DeletedSessions     map[string]bool      `json:"deletedSessions"`
	DeletedSessionAt    map[string]time.Time `json:"deletedSessionAt,omitempty"`
	ManualWrites        map[string]time.Time `json:"manualWrites,omitempty"`
	CompletedAt         map[string]time.Time `json:"completedAt,omitempty"`
	RecentDeleted       []deletedNote        `json:"recentDeleted,omitempty"`
	FailedJobs          []failedJob          `json:"failedJobs,omitempty"`
	Consolidation       consolidationState   `json:"consolidation,omitempty"`
}

type consolidationState struct {
	LastRunAt         time.Time `json:"lastRunAt,omitempty"`
	LastAutoAttemptAt time.Time `json:"lastAutoAttemptAt,omitempty"`
	MutationsSinceRun int       `json:"mutationsSinceRun,omitempty"`
	LastRunID         string    `json:"lastRunId,omitempty"`
	LastStatus        string    `json:"lastStatus,omitempty"`
	LastError         string    `json:"lastError,omitempty"`
	LastSummary       string    `json:"lastSummary,omitempty"`
}

type deletedNote struct {
	Path      string    `json:"path"`
	Name      string    `json:"name"`
	Summary   string    `json:"summary"`
	DeletedAt time.Time `json:"deletedAt"`
}

type failedJob struct {
	InvocationID string    `json:"invocationId"`
	SessionID    string    `json:"sessionId"`
	FailedAt     time.Time `json:"failedAt"`
	Attempts     int       `json:"attempts"`
	Reason       string    `json:"reason"`
}

type transaction struct {
	State userState          `json:"state"`
	Files map[string]*string `json:"files"` // nil means delete
}

type userStore struct {
	mu                     sync.Mutex
	root                   *os.Root
	state                  userState
	active                 map[string]string
	working                bool
	consolidating          bool
	consolidateRunID       string
	noteCount              int
	noteCountGen           uint64
	noteCountKnown         bool
	dirty                  bool
	trivialDeferredUntil   time.Time
	trivialBatchIDs        []string
	trivialSessionActivity map[string]time.Time
	trivialIdleAfter       time.Duration
}

func (u *userStore) sessionActive(sessionID string) bool {
	for _, activeSession := range u.active {
		if activeSession == sessionID {
			return true
		}
	}
	return false
}

func (u *userStore) isTrivialDeferred(eligible []job, now time.Time, idleAfter time.Duration) bool {
	if len(eligible) == 0 || len(eligible) != len(u.trivialBatchIDs) || u.trivialIdleAfter != idleAfter || !now.Before(u.trivialDeferredUntil) {
		return false
	}
	for i, j := range eligible {
		if j.InvocationID != u.trivialBatchIDs[i] || !u.trivialSessionActivity[j.SessionID].Equal(sessionLastActivity(u.state, j.SessionID)) {
			return false
		}
	}
	return true
}

type Service struct {
	cfg             Config
	root            *os.Root
	lock            *os.File
	enabledAt       time.Time
	mu              sync.Mutex
	users           map[string]*userStore
	runCtx          context.Context
	runCancel       context.CancelFunc
	cancel          context.CancelFunc
	wg              sync.WaitGroup
	closed          bool
	metrics         metrics
	idleAfter       atomic.Int64
	autoConsolidate atomic.Bool
	wake            chan struct{}
	now             func() time.Time
}

const defaultIdleAfter = 60 * time.Second

func (s *Service) IdleAfter() time.Duration { return time.Duration(s.idleAfter.Load()) }

func (s *Service) ApplyIdleAfter(d time.Duration) {
	if d <= 0 {
		d = defaultIdleAfter
	}
	s.idleAfter.Store(int64(d))
	s.notify()
}

func (s *Service) AutoConsolidate() bool { return s.autoConsolidate.Load() }

func (s *Service) ApplyAutoConsolidate(enabled bool) {
	s.autoConsolidate.Store(enabled)
	s.notify()
}

func (s *Service) currentTime() time.Time {
	if s.now != nil {
		return s.now()
	}
	return time.Now()
}

func (s *Service) notify() {
	select {
	case s.wake <- struct{}{}:
	default:
	}
}

func hash(value string) string { h := sha256.Sum256([]byte(value)); return hex.EncodeToString(h[:]) }

func Eligible(userID string) bool { return userID != "" && !strings.HasPrefix(userID, "feishu:") }

func New(cfg Config) (*Service, error) {
	if cfg.Directory == "" || cfg.AppName == "" || cfg.Sessions == nil || cfg.Model == nil {
		return nil, fmt.Errorf("memory directory, app, sessions and auxiliary model are required")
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
	runCtx, runCancel := context.WithCancel(context.Background())
	s := &Service{
		cfg:       cfg,
		root:      r,
		users:     make(map[string]*userStore),
		runCtx:    runCtx,
		runCancel: runCancel,
		wake:      make(chan struct{}, 1),
	}
	s.ApplyIdleAfter(cfg.IdleAfter)
	s.ApplyAutoConsolidate(cfg.AutoConsolidate == nil || *cfg.AutoConsolidate)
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
	if err := lockDirectory(s.lock); err != nil {
		return nil, fmt.Errorf("memory directory already owned: %w", err)
	}
	var activation struct {
		EnabledAt time.Time `json:"enabledAt"`
	}
	if err := safePath(r, "enabled.json"); err != nil {
		return nil, err
	}
	data, err := r.ReadFile("enabled.json")
	if errors.Is(err, os.ErrNotExist) {
		activation.EnabledAt = time.Now().UTC()
		data, _ = json.Marshal(activation)
		err = atomicWrite(r, "enabled.json", data)
	} else if err == nil {
		err = json.Unmarshal(data, &activation)
	}
	if err != nil || activation.EnabledAt.IsZero() {
		return nil, fmt.Errorf("read memory activation: %v", err)
	}
	s.enabledAt = activation.EnabledAt
	appDir := hash(cfg.AppName)
	if err := safePath(r, appDir); err != nil {
		return nil, err
	}
	if err := r.MkdirAll(appDir, 0o700); err != nil {
		return nil, err
	}
	entries, err := fs.ReadDir(r.FS(), appDir)
	if err != nil {
		return nil, err
	}
	for _, entry := range entries {
		if !entry.IsDir() {
			if isOSMetadataFile(entry.Name()) {
				continue
			}
			return nil, fmt.Errorf("unexpected memory user entry")
		}
		name := appDir + "/" + entry.Name()
		if err := safePath(r, name+"/.state/state.json"); err != nil {
			return nil, err
		}
		data, err := r.ReadFile(name + "/.state/state.json")
		// A crash during initial directory creation precedes the first job/write.
		if errors.Is(err, os.ErrNotExist) {
			continue
		}
		if err != nil {
			return nil, err
		}
		var state userState
		if err := json.Unmarshal(data, &state); err != nil {
			return nil, err
		}
		if hash(state.UserID) != entry.Name() {
			return nil, ErrIdentity
		}
		u, err := s.user(state.UserID)
		if err != nil {
			return nil, err
		}
		// Previous process invocations can no longer be running. The worker
		// still verifies their source events through the session service.
		changed := false
		for id, j := range u.state.Jobs {
			if !j.Ready {
				j.Ready = true
				u.state.Jobs[id] = j
				changed = true
			}
		}
		if changed {
			if err := u.save(); err != nil {
				return nil, err
			}
		}
	}
	cfg.Logger.Info("memory enabled", "enabled_at", s.enabledAt, "users", len(s.users))
	ok = true
	return s, nil
}

func (s *Service) Close() error {
	s.mu.Lock()
	if s.closed {
		s.mu.Unlock()
		return nil
	}
	s.closed = true
	if s.cancel != nil {
		s.cancel()
	}
	if s.runCancel != nil {
		s.runCancel()
	}
	s.mu.Unlock()
	s.wg.Wait()
	var err error
	for _, u := range s.users {
		u.mu.Lock()
		if u.dirty {
			err = errors.Join(err, u.save())
		}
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
	u := &userStore{root: r, active: make(map[string]string), state: userState{UserID: id}}
	ok := false
	defer func() {
		if !ok {
			_ = r.Close()
		}
	}()
	for _, dir := range []string{"notes", ".state", ".state/consolidations"} {
		if err := safePath(r, dir); err != nil {
			return nil, err
		}
		if err := r.MkdirAll(dir, 0o700); err != nil {
			return nil, err
		}
	}
	if err := safePath(r, ".state/state.json"); err != nil {
		return nil, err
	}
	data, err := r.ReadFile(".state/state.json")
	stateMissing := errors.Is(err, os.ErrNotExist)
	if err == nil {
		err = json.Unmarshal(data, &u.state)
	}
	if err != nil && !errors.Is(err, os.ErrNotExist) {
		return nil, err
	}
	if err := u.recover(); err != nil {
		return nil, err
	}
	if u.state.UserID != id {
		return nil, ErrIdentity
	}
	u.state.initMaps()
	pruned := pruneState(&u.state, time.Now().UTC())
	if err := u.reindex(); err != nil {
		return nil, err
	}
	if stateMissing || pruned {
		if err := u.save(); err != nil {
			return nil, err
		}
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
	return atomicWriteFile(r, name, data, true)
}

func atomicWriteFile(r *os.Root, name string, data []byte, durable bool) error {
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
	if err == nil && durable {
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
	if durable {
		return syncDirectory(r, path.Dir(name))
	}
	return nil
}

func (u *userStore) save() error {
	return u.saveState(true)
}

func (u *userStore) saveFast() error {
	return u.saveState(false)
}

func (u *userStore) saveState(durable bool) error {
	u.dirty = true
	data, err := json.Marshal(u.state)
	if err != nil {
		return err
	}
	if err := atomicWriteFile(u.root, ".state/state.json", data, durable); err != nil {
		return err
	}
	u.dirty = !durable
	return nil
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
	var tx transaction
	if err := json.Unmarshal(data, &tx); err != nil {
		return err
	}
	// Persist tombstones/cancellation before unlinking files.
	u.state = tx.State
	u.state.initMaps()
	if err := u.save(); err != nil {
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

func (u *userStore) commit(state userState, files map[string]*string) error {
	pruneState(&state, time.Now().UTC())
	data, err := json.Marshal(transaction{State: state, Files: files})
	if err != nil {
		return err
	}
	if err := atomicWrite(u.root, ".state/transaction.json", data); err != nil {
		return err
	}
	return u.recover()
}

func (u *userStore) cloneState() userState {
	state := u.state
	state.Jobs = maps.Clone(state.Jobs)
	state.SessionLastActivity = maps.Clone(state.SessionLastActivity)
	state.Completed = maps.Clone(state.Completed)
	state.CompletedAt = maps.Clone(state.CompletedAt)
	state.Deleted = maps.Clone(state.Deleted)
	state.DeletedSessions = maps.Clone(state.DeletedSessions)
	state.DeletedSessionAt = maps.Clone(state.DeletedSessionAt)
	state.ManualWrites = maps.Clone(state.ManualWrites)
	state.RecentDeleted = append([]deletedNote(nil), state.RecentDeleted...)
	state.FailedJobs = append([]failedJob(nil), state.FailedJobs...)
	return state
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
	u.noteCount = len(result)
	u.noteCountGen = u.state.Generation
	u.noteCountKnown = true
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
	state := u.cloneState()
	state.ManualWrites[name] = n.UpdatedAt
	state.Consolidation.MutationsSinceRun++
	state.Generation++
	err = u.commit(state, map[string]*string{name: &text})
	return n, err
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
	state := u.cloneState()
	now := time.Now().UTC()
	state.Generation++
	state.Consolidation.MutationsSinceRun++
	state.Deleted[name] = now
	for _, n := range notes {
		if n.Path == name {
			state.RecentDeleted = append(state.RecentDeleted, deletedNote{Path: name, Name: n.Name, Summary: n.Summary, DeletedAt: now})
			break
		}
	}
	return u.commit(state, map[string]*string{name: nil})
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
