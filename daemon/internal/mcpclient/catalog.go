package mcpclient

import (
	"context"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"path/filepath"
	"slices"
	"strings"
	"time"
	"unicode"

	"github.com/modelcontextprotocol/go-sdk/mcp"
)

type ToolSpec struct {
	keywords    string
	Server      string          `json:"server"`
	Name        string          `json:"name"`
	Description string          `json:"description"`
	Schema      json.RawMessage `json:"inputSchema,omitempty"`
	Disabled    bool            `json:"disabled,omitempty"`
}

type Catalog struct {
	Title, Version, Description, Instructions string
	Date                                      time.Time
	Tools                                     []ToolSpec
	until                                     time.Time
	scope, digest                             [32]byte
}

// Keep short UI labels on one line. Descriptions and instructions never
// pass through this function, including when read from the cache.
func brief(s string, n int) string {
	s = strings.Map(func(r rune) rune {
		if unicode.IsControl(r) || unicode.In(r, unicode.Cf) || strings.ContainsRune("<>`", r) {
			return ' '
		}
		return r
	}, s)
	s = strings.Join(strings.Fields(s), " ")
	runes := []rune(s)
	return string(runes[:min(len(runes), n)])
}

func (c *connection) discover(ctx context.Context, id string) (*Catalog, error) {
	r := c.cs.InitializeResult()
	if r == nil {
		return nil, errConnect
	}
	now := time.Now()
	a := &Catalog{Title: id, Date: now, until: now.Add(5 * time.Minute), scope: c.auth.scope}
	if info := r.ServerInfo; info != nil {
		for _, v := range []string{info.Title, info.Name} {
			if title := brief(c.auth.clean(v), 80); title != "" {
				a.Title = title
				break
			}
		}
		a.Version = brief(c.auth.clean(info.Version), 40)
		a.Description = c.auth.clean(info.Description)
	}
	a.Instructions = c.auth.clean(r.Instructions)
	size := len(a.Description) + len(a.Instructions)
	if size > 8<<20 {
		return nil, errors.New("服务描述和指导超过 8 MiB")
	}
	if r.Capabilities != nil && r.Capabilities.Tools != nil {
		cursor := ""
		seen := map[string]bool{}
		names := map[string]bool{}
		for {
			if seen[cursor] || len(seen) >= 100 {
				return nil, errors.New("工具分页重复或超过 100 页")
			}
			seen[cursor] = true
			page, e := c.cs.ListTools(ctx, &mcp.ListToolsParams{Cursor: cursor})
			if e != nil || page == nil || len(page.Tools) == 0 && page.NextCursor != "" {
				return nil, errors.New("无法获取完整工具列表")
			}
			if r.ProtocolVersion >= "2026-07-28" || page.TTLMs > 0 {
				a.until = minTime(a.until, now.Add(time.Duration(max(0, min(page.TTLMs, 300000)))*time.Millisecond))
			}
			for _, t := range page.Tools {
				if t == nil || t.Name == "" || len(t.Name) > 256 || names[t.Name] || c.auth.clean(t.Name) != t.Name {
					return nil, errors.New("工具名重复或无效")
				}
				names[t.Name] = true
				schema, e := json.Marshal(t.InputSchema)
				if e != nil {
					return nil, errConnect
				}
				size += len(schema) + len(t.Description) + len(t.Name)
				if size > 8<<20 || len(names) > 1000 {
					return nil, errors.New("目录超过 8 MiB 或 1000 个工具")
				}
				if !safeSchema(t.InputSchema, c.auth) {
					schema = nil
				}
				description := c.auth.clean(t.Description)
				fields := []string{description}
				if obj, ok := t.InputSchema.(map[string]any); ok && schema != nil {
					if props, ok := obj["properties"].(map[string]any); ok {
						for k := range props {
							fields = append(fields, k)
						}
					}
				}
				a.Tools = append(a.Tools, ToolSpec{Server: id, Name: t.Name, Description: description, Schema: schema, keywords: strings.ToLower(strings.Join(fields, " "))})
			}
			cursor = page.NextCursor
			if cursor == "" {
				break
			}
		}
	}
	slices.SortFunc(a.Tools, func(x, y ToolSpec) int { return strings.Compare(x.Name, y.Name) })
	a.digest = a.fingerprint()
	return a, nil
}

// A metadata-only change must also invalidate cursors and update the
// persisted catalog. Discovery time and TTL are not part of its identity.
func (c *Catalog) fingerprint() [32]byte {
	b, _ := json.Marshal([]any{c.Title, c.Version, c.Description, c.Instructions, c.Tools})
	return sha256.Sum256(b)
}

func minTime(a, b time.Time) time.Time {
	if a.Before(b) {
		return a
	}
	return b
}

// Inspect decoded strings, including credentials that encoding/json
// escapes. Never modify an executable schema to mask one of its constraints.
func safeSchema(v any, auth credentials) bool {
	switch x := v.(type) {
	case map[string]any:
		for key, child := range x {
			if auth.clean(key) != key || !safeSchema(child, auth) {
				return false
			}
		}
	case []any:
		for _, child := range x {
			if !safeSchema(child, auth) {
				return false
			}
		}
	case string:
		return auth.clean(x) == x
	}
	return true
}

// Earlier caches contained permanently truncated descriptions. Never use
// them as the original server metadata.
const catalogFormat = 2

type cached struct {
	Format   int
	Revision string
	Data     Catalog
}

func (m *Manager) saveCache() {
	cache := map[string]cached{}
	for id, s := range m.entries {
		if s.cat == nil || !s.record.Enabled || len(s.view(id).References) > 0 {
			continue
		}
		a := *s.cat
		a.Tools = append([]ToolSpec{}, a.Tools...)
		for i := range a.Tools {
			a.Tools[i].Schema = nil
		}
		cache[id] = cached{Format: catalogFormat, Revision: s.record.Revision, Data: a}
	}
	_ = save(filepath.Join(m.dir, "mcp-catalog.json"), cache)
}

func (m *Manager) loadCache() {
	var cache map[string]json.RawMessage
	if readFile(filepath.Join(m.dir, "mcp-catalog.json"), &cache) != nil {
		return
	}
	for id, raw := range cache {
		var c cached
		if Decode(raw, &c) != nil || c.Format != catalogFormat || len(c.Data.Tools) > 1000 {
			continue
		}
		if s := m.entries[id]; s != nil && s.record.Enabled && s.record.Revision == c.Revision && len(s.view(id).References) == 0 {
			auth, e := resolve(s.record.Config)
			if e != nil {
				continue
			}
			c.Data.scope = auth.scope
			c.Data.Title = brief(auth.clean(c.Data.Title), 80)
			c.Data.Version = brief(auth.clean(c.Data.Version), 40)
			c.Data.Description = auth.clean(c.Data.Description)
			c.Data.Instructions = auth.clean(c.Data.Instructions)
			for i := range c.Data.Tools {
				t := &c.Data.Tools[i]
				t.Schema = nil
				t.Server = id
				t.Description = auth.clean(t.Description)
				t.keywords = strings.ToLower(t.Description)
			}
			if slices.ContainsFunc(c.Data.Tools, func(t ToolSpec) bool {
				return t.Name == "" || len(t.Name) > 256 || auth.clean(t.Name) != t.Name
			}) {
				continue
			}
			c.Data.digest = c.Data.fingerprint()
			s.cat = &c.Data
		}
	}
}

func (m *Manager) ToolsPage(id string, offset int) ([]ToolSpec, int, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	s := m.entries[id]
	if s == nil {
		return nil, 0, ErrMissing
	}
	if s.cat == nil {
		return []ToolSpec{}, 0, nil
	}
	list := s.cat.Tools
	if offset < 0 || offset > len(list) {
		return nil, 0, fmt.Errorf("分页起点无效")
	}
	page := append([]ToolSpec{}, list[offset:min(len(list), offset+25)]...)
	for i := range page {
		page[i].Disabled = slices.Contains(s.record.Config.Disabled, page[i].Name)
	}
	return page, len(list), nil
}
