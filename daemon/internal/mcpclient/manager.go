package mcpclient

import (
	"context"
	"crypto/rand"
	"errors"
	"os"
	"runtime"
	"slices"
	"sync"
	"time"
)

// mu protects published state. A cancellable one-place gate serializes a
// server's network operations, never holding mu during an SDK call.
type Manager struct {
	mu          sync.Mutex
	dir         string
	entries     map[string]*entry
	err         error
	discovering chan struct{}
	slots       chan struct{}
	wg          sync.WaitGroup
}

type entry struct {
	record    Record
	cat       *Catalog
	lastError string
	busy      bool
	gate      chan struct{}
	ctx       context.Context
	cancel    context.CancelFunc
	conns     map[string]*connection
}

func newEntry(r Record) *entry {
	ctx, cancel := context.WithCancel(context.Background())
	return &entry{record: r, gate: make(chan struct{}, 1), ctx: ctx, cancel: cancel, conns: map[string]*connection{}}
}

func New(dir string) *Manager {
	m := &Manager{dir: dir, entries: map[string]*entry{}, discovering: make(chan struct{}, 3), slots: make(chan struct{}, 16)}
	// Never chmod an existing, possibly shared directory supplied via --data-dir.
	if err := os.MkdirAll(dir, 0700); err != nil {
		m.err = ErrStore
		return m
	}
	st, e := os.Lstat(dir)
	if e != nil || !st.IsDir() || runtime.GOOS != "windows" && st.Mode().Perm()&0077 != 0 || m.load() != nil {
		m.err = ErrStore
		m.entries = map[string]*entry{}
	} else {
		m.loadCache()
	}
	return m
}

func (m *Manager) retire(s *entry) {
	s.cancel()
	for key, c := range s.conns {
		delete(s.conns, key)
		m.wg.Go(func() { c.close(); <-m.slots })
	}
}

func (m *Manager) Close(ctx context.Context) {
	m.mu.Lock()
	m.err = ErrMissing
	for _, s := range m.entries {
		m.retire(s)
	}
	clear(m.entries)
	m.mu.Unlock()
	done := make(chan struct{})
	go func() { m.wg.Wait(); close(done) }()
	select {
	case <-done:
	case <-ctx.Done():
	}
}

type Action struct {
	Confirm  bool     `json:"confirm,omitempty"`
	Disabled []string `json:"disabledTools,omitempty"`
}

func (m *Manager) Change(ctx context.Context, id, rev, op string, in Action) (ServerView, error) {
	m.mu.Lock()
	s := m.entries[id]
	if s == nil {
		m.mu.Unlock()
		return ServerView{}, ErrMissing
	}
	r := s.record
	if r.Revision != rev {
		m.mu.Unlock()
		return ServerView{}, ErrConflict
	}
	switch op {
	case "test", "enable":
		if r.Trust == "" && !in.Confirm {
			m.mu.Unlock()
			return ServerView{}, errors.New("请确认执行当前版本的配置")
		}
		if op == "enable" {
			r.Trust = r.Config.binding()
			r.Enabled = true
		}
	case "disable":
		r.Enabled = false
	case "refresh":
		if !r.Enabled {
			m.mu.Unlock()
			return ServerView{}, ErrMissing
		}
	case "delete":
		r = Record{}
	case "disabled-tools":
		if in.Disabled == nil {
			m.mu.Unlock()
			return ServerView{}, ErrInvalid
		}
		r.Config.Disabled = in.Disabled
		if e := r.Config.validate(id); e != nil {
			m.mu.Unlock()
			return ServerView{}, e
		}
	default:
		m.mu.Unlock()
		return ServerView{}, ErrInvalid
	}
	if op != "test" && op != "refresh" {
		if op != "delete" {
			r.Revision = rand.Text()
		}
		if e := m.commit(map[string]Record{id: r}); e != nil {
			m.mu.Unlock()
			return ServerView{}, e
		}
		s = m.entries[id]
		if s == nil {
			m.mu.Unlock()
			return ServerView{}, nil
		}
	}
	if op == "test" || op == "enable" || op == "refresh" {
		m.mu.Unlock()
		_, _ = m.use(ctx, id, s, "", nil)
		m.mu.Lock()
		if m.entries[id] != s {
			m.mu.Unlock()
			return ServerView{}, ErrConflict
		}
	}
	defer m.mu.Unlock()
	return s.view(id), nil
}

func (m *Manager) expire(s *entry, key string, c *connection) {
	m.mu.Lock()
	if s.conns[key] != c {
		m.mu.Unlock()
		return
	}
	delete(s.conns, key)
	m.wg.Add(1)
	m.mu.Unlock()
	defer m.wg.Done()
	c.close()
	<-m.slots
}

// Take a free slot or reclaim the least recently used idle session.
// Connections in use have already been removed from the idle maps.
func (m *Manager) reserve() bool {
	select {
	case m.slots <- struct{}{}:
		return true
	default:
	}
	m.mu.Lock()
	var victim *connection
	var owner *entry
	var key string
	for _, s := range m.entries {
		for k, c := range s.conns {
			if victim == nil || c.lastUse.Before(victim.lastUse) {
				victim, owner, key = c, s, k
			}
		}
	}
	if victim != nil {
		delete(owner.conns, key)
	}
	m.mu.Unlock()
	if victim == nil {
		return false
	}
	victim.close()
	return true
}

// A blank key is a confirmed management probe. It never enters the chat pool.
func (m *Manager) use(parent context.Context, id string, s *entry, key string, call *CallInput) (out map[string]any, err error) {
	select {
	case s.gate <- struct{}{}:
	case <-parent.Done():
		return nil, parent.Err()
	case <-s.ctx.Done():
		return nil, ErrMissing
	}
	defer func() { <-s.gate }()
	m.mu.Lock()
	cfg := s.record.Config
	if m.entries[id] != s || key != "" && !s.record.Enabled || call != nil && slices.Contains(cfg.Disabled, call.Name) {
		m.mu.Unlock()
		return nil, ErrMissing
	}
	m.wg.Add(1)
	defer m.wg.Done()
	conn := s.conns[key]
	delete(s.conns, key)
	if conn != nil {
		conn.timer.Stop()
	}
	s.busy = true
	m.mu.Unlock()
	ctx, cancel := context.WithCancel(parent)
	defer cancel()
	stop := context.AfterFunc(s.ctx, cancel)
	defer stop()
	defer func() {
		m.mu.Lock()
		if m.entries[id] != s {
			// Drop the stale payload, but preserve uncertainty about side effects.
			if call != nil && out != nil {
				out = unknownOutcome()
				err = nil
			} else {
				err = ErrMissing
				out = nil
			}
		} else {
			s.busy = false
			if err != nil && parent.Err() == nil {
				s.lastError = err.Error()
				if s.cat != nil {
					stale := *s.cat
					stale.until = time.Time{}
					s.cat = &stale
				}
			}
			if conn != nil && key != "" && err == nil && !conn.dirty.Load() {
				conn.lastUse = time.Now()
				retained := conn
				conn.timer = time.AfterFunc(10*time.Minute, func() { m.expire(s, key, retained) })
				s.conns[key] = conn
				conn = nil
			}
		}
		m.mu.Unlock()
		if conn != nil {
			conn.close()
			<-m.slots
		}
	}()
	a, e := resolve(cfg)
	if e != nil {
		m.mu.Lock()
		s.cat = nil
		m.mu.Unlock()
		return nil, e
	}
	m.mu.Lock()
	if s.cat != nil && s.cat.scope != a.scope {
		s.cat = nil
	}
	m.mu.Unlock()
	if conn != nil && (conn.auth.scope != a.scope || conn.dirty.Load() || call != nil && !conn.cat.has(call.Name)) {
		// ListTools can be cached by the SDK. Unknown names require a fresh session.
		conn.close()
		<-m.slots
		conn = nil
	}
	if conn == nil || !time.Now().Before(conn.cat.until) {
		startup, done := context.WithTimeout(ctx, seconds(cfg.Startup, 15))
		defer done()
		select {
		case m.discovering <- struct{}{}:
		case <-startup.Done():
			return nil, startup.Err()
		}
		if conn == nil {
			if m.reserve() {
				if startup.Err() != nil || s.ctx.Err() != nil {
					e = ErrMissing
				} else {
					conn, e = connect(startup, m.dir, cfg, a)
				}
				if e != nil {
					<-m.slots
				}
			} else {
				e = errors.New("MCP 活跃连接已达上限")
			}
		}
		if e == nil {
			conn.cat, e = conn.discover(startup, id)
		}
		<-m.discovering
		if startup.Err() != nil {
			return nil, startup.Err()
		}
		if e != nil {
			return nil, e
		}
		m.mu.Lock()
		if m.entries[id] != s {
			m.mu.Unlock()
			return nil, ErrMissing
		}
		changed := s.cat == nil || s.cat.digest != conn.cat.digest
		s.cat = conn.cat
		s.lastError = ""
		if key == "" {
			for _, other := range s.conns {
				other.dirty.Store(true)
			}
		}
		if changed {
			m.saveCache()
		}
		m.mu.Unlock()
	}
	if call == nil {
		return nil, nil
	}
	if ctx.Err() != nil || s.ctx.Err() != nil {
		return nil, ErrMissing
	}
	return conn.invoke(ctx, *call, cfg)
}

func (a *Catalog) has(name string) bool {
	for _, t := range a.Tools {
		if t.Name == name {
			return true
		}
	}
	return false
}
