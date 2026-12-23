package terminal

import (
	"context"
	"errors"
	"log/slog"
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"sync"
	"time"

	"github.com/google/uuid"
)

const (
	MaxLive         = 16
	MaxPerWorkspace = 8
	MaxInput        = 65548
	ShutdownTimeout = 1500 * time.Millisecond
)

var (
	ErrConPTY     = errors.New("missing Windows ConPTY runtime")
	ErrGeneration = errors.New("stale terminal input")
	ErrDisabled   = errors.New("terminal disabled")
	ErrLimit      = errors.New("terminal quota exceeded")
	ErrClosed     = errors.New("terminal closed")
	ErrSequence   = errors.New("invalid terminal sequence")
	ErrInputSize  = errors.New("terminal input too large")
	ErrTimeout    = errors.New("terminal input timeout")
)

type Size struct {
	Cols        uint16 `json:"cols"`
	Rows        uint16 `json:"rows"`
	PixelWidth  uint16 `json:"pixelWidth"`
	PixelHeight uint16 `json:"pixelHeight"`
}

func (s Size) Valid() bool { return s.Cols >= 2 && s.Cols <= 500 && s.Rows >= 1 && s.Rows <= 200 }

type Options struct {
	Logger    *slog.Logger
	OrphanTTL time.Duration
	DetachTTL time.Duration
	// A trusted, profile-free override for embedded callers. Never sourced from HTTP.
	Command []string
}

type Manager struct {
	mu       sync.Mutex
	opts     Options
	disabled bool
	live     map[string]*Session
	// Oldest first. At most MaxLive completed rings (32 MiB), outside live quotas.
	exited []completedSession
}

type completedSession struct {
	session *Session
	cost    uint64
	expiry  *time.Timer
}

func NewManager(opts Options) *Manager {
	if opts.Logger == nil {
		opts.Logger = slog.Default()
	}
	if opts.OrphanTTL <= 0 {
		opts.OrphanTTL = 90 * time.Second
	}
	if opts.DetachTTL <= 0 {
		opts.DetachTTL = 30 * time.Minute
	}
	opts.Command = slices.Clone(opts.Command)
	return &Manager{opts: opts, live: make(map[string]*Session)}
}

func (m *Manager) Enabled() bool {
	m.mu.Lock()
	defer m.mu.Unlock()
	return !m.disabled
}

func (m *Manager) Enable() {
	m.mu.Lock()
	m.disabled = false
	m.mu.Unlock()
}

// Create groups subdirectories by the authorized workspace root, not by cwd.
func (m *Manager) Create(root, cwd, client string, size Size) (*Session, error) {
	if !size.Valid() || !filepath.IsAbs(cwd) {
		return nil, os.ErrInvalid
	}
	dir, err := os.Open(cwd)
	if err != nil {
		return nil, err
	}
	defer dir.Close()
	info, err := dir.Stat()
	if err != nil || !info.IsDir() {
		return nil, os.ErrInvalid
	}
	command := m.opts.Command
	if len(command) == 0 {
		command, err = defaultCommand()
		if err != nil {
			return nil, err
		}
	}
	if !filepath.IsAbs(command[0]) {
		return nil, os.ErrInvalid
	}
	if runtime.GOOS == "windows" {
		root = strings.ToLower(root)
	}

	// Serialize admission and spawn with shutdown so a concurrent disable
	// cannot miss a child that has started but isn't registered yet.
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.disabled {
		return nil, ErrDisabled
	}
	if len(m.live) >= MaxLive {
		return nil, ErrLimit
	}
	count := 0
	for _, s := range m.live {
		if s.root == root {
			count++
		}
	}
	if count >= MaxPerWorkspace {
		return nil, ErrLimit
	}
	resolved, err := filepath.EvalSymlinks(cwd)
	if err != nil || resolved != cwd {
		return nil, os.ErrInvalid
	}
	current, err := os.Stat(cwd)
	if err != nil || !os.SameFile(info, current) {
		return nil, os.ErrInvalid
	}
	p, err := spawn(cwd, command, size)
	if err != nil {
		return nil, err
	}

	id := uuid.NewString()
	s := &Session{
		root:      root,
		proc:      p,
		detachTTL: m.opts.DetachTTL,
		done:      make(chan struct{}),
		writeSlot: make(chan struct{}, 1),
		info: Info{
			ID: id, Cols: size.Cols, Rows: size.Rows, CreatedAt: time.Now().UTC(),
			State: State{
				Status:   "running",
				Shell:    strings.TrimSuffix(filepath.Base(command[0]), ".exe"),
				Cwd:      cwd,
				Platform: runtime.GOOS,
			},
		},
	}
	m.live[id] = s
	log := m.opts.Logger.With("sessionID", id, "cwd", cwd, "client", client)
	log.Info("terminal created")
	s.mu.Lock()
	s.startOrphanTimer(m.opts.OrphanTTL)
	s.mu.Unlock()
	go func() {
		exit := s.run()
		log.Info("terminal exited", "exitCode", exit.ExitCode, "reason", exit.Reason)
		m.mu.Lock()
		delete(m.live, id)
		// A shell may exit while the stream is detached or its last response
		// is in flight. Never retain explicit closes, orphans or shutdowns.
		if !m.disabled && exit.Reason == "exited" {
			cost := min(s.output.endSeq+frameSize-1, bufferSize) / frameSize * frameSize
			total := cost
			for _, entry := range m.exited {
				total += entry.cost
			}
			for len(m.exited) >= MaxLive || total > 32<<20 {
				total -= m.exited[0].cost
				m.exited[0].expiry.Stop()
				m.exited = slices.Delete(m.exited, 0, 1)
			}
			expiry := time.AfterFunc(m.opts.OrphanTTL, func() {
				m.mu.Lock()
				defer m.mu.Unlock()
				m.exited = slices.DeleteFunc(m.exited, func(entry completedSession) bool {
					return entry.session.info.ID == id
				})
			})
			m.exited = append(m.exited, completedSession{s, cost, expiry})
		}
		close(s.done)
		m.mu.Unlock()
	}()
	return s, nil
}

func (m *Manager) Get(id string) *Session {
	m.mu.Lock()
	defer m.mu.Unlock()
	return m.live[id]
}

// Exited is only used for stream replay, never for input, resize or listing.
func (m *Manager) Exited(id string) *Session {
	m.mu.Lock()
	defer m.mu.Unlock()
	for _, entry := range m.exited {
		if entry.session.info.ID == id {
			return entry.session
		}
	}
	return nil
}

func (m *Manager) List() []Info {
	m.mu.Lock()
	defer m.mu.Unlock()
	out := make([]Info, 0, len(m.live))
	for _, s := range m.live {
		out = append(out, s.Info())
	}
	slices.SortFunc(out, func(a, b Info) int { return a.CreatedAt.Compare(b.CreatedAt) })
	return out
}

// CloseAll stops admission until explicitly re-enabled. Signal every process
// before waiting, sharing a single deadline across all workspaces.
func (m *Manager) CloseAll(ctx context.Context) {
	ctx, cancel := context.WithTimeout(ctx, ShutdownTimeout)
	defer cancel()
	m.mu.Lock()
	m.disabled = true
	for _, entry := range m.exited {
		entry.expiry.Stop()
	}
	m.exited = nil
	sessions := make([]*Session, 0, len(m.live))
	for _, s := range m.live {
		sessions = append(sessions, s)
	}
	m.mu.Unlock()
	for _, s := range sessions {
		s.stop("daemon_shutdown", false)
	}
	for _, s := range sessions {
		select {
		case <-s.done:
		case <-ctx.Done():
			for _, pending := range sessions {
				pending.stop("daemon_shutdown", true)
			}
			return
		}
	}
	// Detach runs after the HTTP handler flushes Exit. Do not cancel the
	// listener or tunnel before that flush, or let a slow client hold shutdown.
	for _, s := range sessions {
		s.mu.Lock()
		a := s.attached
		s.mu.Unlock()
		if a != nil {
			select {
			case <-a.detached:
			case <-ctx.Done():
				return
			}
		}
	}
}
