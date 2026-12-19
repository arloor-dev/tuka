package mcpclient

import (
	"crypto/rand"
	"encoding/json"
	"errors"
	"io"
	"maps"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"time"
)

type Record struct {
	Config   ServerConfig `json:"config"`
	Revision string       `json:"revision"`
	Trust    string       `json:"trust,omitempty"`
	Enabled  bool         `json:"enabled"`
}

type store struct {
	Version int               `json:"schemaVersion"`
	Records map[string]Record `json:"servers"`
}

type ServerInfo struct {
	ID           string `json:"id"`
	Title        string `json:"title"`
	Version      string `json:"version,omitempty"`
	Description  string `json:"description,omitempty"`
	Instructions string `json:"instructions,omitempty"`
	Count        int    `json:"toolCount"`
}

type ServerView struct {
	ServerInfo
	// Existing desktop clients require this field even when it is empty.
	Summary string `json:"summary"`
	Draft
	Revision   string   `json:"revision"`
	Trusted    bool     `json:"trusted"`
	State      string   `json:"state"`
	Error      string   `json:"lastError,omitempty"`
	Source     string   `json:"descriptionSource,omitempty"`
	Date       string   `json:"lastDiscoveredAt,omitempty"`
	References []string `json:"references,omitempty"`
	ArgPreview []string `json:"argPreview,omitempty"`
	ArgCount   int      `json:"argCount"`
}

func readFile(path string, dst any) error {
	st, e := os.Lstat(path)
	if errors.Is(e, os.ErrNotExist) {
		return os.ErrNotExist
	}
	if e != nil || !st.Mode().IsRegular() || st.Size() > 8<<20 {
		return ErrStore
	}
	f, e := os.Open(path)
	if e != nil {
		return ErrStore
	}
	defer f.Close()
	actual, e := f.Stat()
	if e != nil || !os.SameFile(st, actual) {
		return ErrStore
	}
	b, e := io.ReadAll(io.LimitReader(f, 8<<20))
	if e != nil || Decode(b, dst) != nil {
		return ErrStore
	}
	return nil
}

func save(path string, v any) error {
	b, e := json.Marshal(v)
	if e != nil || len(b) > 8<<20 {
		return ErrStore
	}
	if st, e := os.Lstat(path); e == nil && !st.Mode().IsRegular() || e != nil && !errors.Is(e, os.ErrNotExist) {
		return ErrStore
	}
	f, e := createPrivateStoreTemp(filepath.Dir(path))
	if e != nil {
		return ErrStore
	}
	defer os.Remove(f.Name())
	_, e = f.Write(b)
	if e == nil {
		e = f.Sync()
	}
	if f.Close() != nil || e != nil || os.Rename(f.Name(), path) != nil {
		return ErrStore
	}
	return nil
}

func (m *Manager) load() error {
	var st store
	e := readFile(filepath.Join(m.dir, "mcp.json"), &st)
	if errors.Is(e, os.ErrNotExist) {
		return nil
	}
	if e != nil || st.Version != 1 || st.Records == nil {
		return ErrStore
	}
	for id, r := range st.Records {
		if r.Revision == "" || r.Config.validate(id) != nil || r.Trust != "" && r.Trust != r.Config.binding() || r.Enabled && r.Trust == "" {
			return ErrStore
		}
		m.entries[id] = newEntry(r)
	}
	return nil
}

func (m *Manager) commit(changes map[string]Record) error {
	if m.err != nil {
		return m.err
	}
	records := map[string]Record{}
	for id, s := range m.entries {
		records[id] = s.record
	}
	for id, r := range changes {
		if r.Revision == "" {
			delete(records, id)
		} else {
			records[id] = r
		}
	}
	seen := map[string]bool{}
	for id := range records {
		k := strings.ToLower(id)
		if seen[k] {
			return ErrConflict
		}
		seen[k] = true
	}
	if e := save(filepath.Join(m.dir, "mcp.json"), store{1, records}); e != nil {
		return e
	}
	for id, r := range changes {
		old := m.entries[id]
		if old != nil {
			m.retire(old)
			delete(m.entries, id)
		}
		if r.Revision != "" {
			s := newEntry(r)
			if old != nil && old.cat != nil && old.record.Config.binding() == r.Config.binding() {
				s.cat = old.cat
			}
			m.entries[id] = s
		}
	}
	m.saveCache()
	return nil
}

func (m *Manager) Import(in Import) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	if len(in.Servers) == 0 {
		return ErrInvalid
	}
	changes := map[string]Record{}
	for id, d := range in.Servers {
		var prev Record
		if s := m.entries[id]; s != nil {
			prev = s.record
		}
		if prev.Revision != in.Expected[id] {
			return ErrConflict
		}
		if e := d.merge(prev.Config); e != nil {
			return e
		}
		if e := d.validate(id); e != nil {
			return e
		}
		r := Record{Config: d.ServerConfig, Revision: rand.Text()}
		if r.Config.binding() == prev.Trust {
			r.Trust = prev.Trust
		}
		changes[id] = r
	}
	return m.commit(changes)
}

func (m *Manager) List() ([]ServerView, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	out := []ServerView{}
	for _, id := range slices.Sorted(maps.Keys(m.entries)) {
		out = append(out, m.entries[id].view(id))
	}
	return out, m.err
}

func (s *entry) info(id string) ServerInfo {
	v := ServerInfo{ID: id, Title: id}
	if a := s.cat; a != nil {
		v.Title, v.Version = a.Title, a.Version
		v.Description, v.Instructions = a.Description, a.Instructions
		for _, t := range a.Tools {
			if !slices.Contains(s.record.Config.Disabled, t.Name) {
				v.Count++
			}
		}
	}
	return v
}

func (s *entry) view(id string) ServerView {
	c := s.record.Config
	v := ServerView{ServerInfo: s.info(id), Revision: s.record.Revision, Trusted: s.record.Trust != "", State: "untrusted", Error: s.lastError, ArgCount: len(c.Args)}
	v.Enabled = s.record.Enabled
	// Only known switches are safe to repeat in a confirmation view.
	for _, arg := range c.Args[:min(12, len(c.Args))] {
		switch arg {
		case "-y", "--yes", "--stdio", "stdio", "--no-install", "--quiet", "mcp":
			v.ArgPreview = append(v.ArgPreview, arg)
		default:
			v.ArgPreview = append(v.ArgPreview, "•••")
		}
	}
	v.KeepArgs = len(c.Args) > 0
	v.KeepEnv = slices.Sorted(maps.Keys(c.Env))
	v.KeepHeaders = slices.Sorted(maps.Keys(c.Headers))
	for _, values := range []map[string]string{c.Env, c.Headers} {
		for k, val := range values {
			if ref.MatchString(val) {
				v.References = append(v.References, k)
			}
		}
	}
	c.Args = nil
	c.Env = nil
	c.Headers = nil
	c.Disabled = slices.Clone(c.Disabled)
	v.ServerConfig = c
	if v.Trusted {
		v.State = "disabled"
	}
	if v.Enabled {
		v.State = "idle"
		if len(s.conns) > 0 {
			v.State = "connected"
		}
	}
	if s.lastError != "" {
		v.State = "failed"
	}
	if s.busy {
		v.State = "discovering"
	}
	if a := s.cat; a != nil {
		v.Date = a.Date.Format(time.RFC3339)
		v.Summary = a.Description
		if v.Summary != "" {
			v.Source = "description"
		}
	}
	return v
}
