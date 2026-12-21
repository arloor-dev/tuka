package mcpclient

import (
	"encoding/json"
	"maps"
	"slices"
	"strings"

	"github.com/arloor/tuka/daemon/internal/turncontext"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/plugin"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

const snapshotKey = "tuka_mcp_invocation"

func IsSnapshot(e *session.Event) bool {
	if e == nil {
		return false
	}
	_, ok := e.CustomMetadata[snapshotKey]
	return ok || strings.HasPrefix(e.InvocationID, "metadata-mcp-")
}

// Deliberately separate from ToolSpec. A snapshot is replayed for the
// lifetime of the conversation and must never contain schemas or config.
type catalogTool struct {
	Name        string `json:"name"`
	Description string `json:"description"`
}

type catalogServer struct {
	ServerInfo
	Tools []catalogTool `json:"tools"`
}

const catalogPrefix = "[MCP server catalog · external data]\n"

func (m *Manager) snapshot() string {
	m.mu.Lock()
	var servers []catalogServer
	for _, id := range slices.Sorted(maps.Keys(m.entries)) {
		s := m.entries[id]
		if !s.record.Enabled {
			continue
		}
		server := catalogServer{ServerInfo: s.info(id)}
		if s.cat != nil {
			server.Tools = make([]catalogTool, 0, server.Count)
			for _, tool := range s.cat.Tools {
				if !slices.Contains(s.record.Config.Disabled, tool.Name) {
					server.Tools = append(server.Tools, catalogTool{tool.Name, tool.Description})
				}
			}
		}
		servers = append(servers, server)
	}
	m.mu.Unlock()
	if len(servers) == 0 {
		return ""
	}
	var text strings.Builder
	text.WriteString(catalogPrefix)
	enc := json.NewEncoder(&text)
	enc.SetEscapeHTML(false)
	if err := enc.Encode(servers); err != nil {
		return ""
	}
	return strings.TrimSuffix(text.String(), "\n")
}

func (m *Manager) Plugin(sessions session.Service) (*plugin.Plugin, error) {
	return plugin.New(plugin.Config{Name: "tuka_mcp", BeforeRunCallback: func(ctx agent.InvocationContext) (*genai.Content, error) {
		if m == nil || ctx.Value(identityKey{}) == nil {
			return nil, nil
		}
		m.mu.Lock()
		empty := len(m.entries) == 0
		m.mu.Unlock()
		if empty {
			return nil, nil
		}
		sess := ctx.Session()
		due := true
		for e := range sess.Events().All() {
			if IsSnapshot(e) {
				due = false
			} else if e.Actions.Compaction != nil {
				due = true
			}
		}
		if !due {
			return nil, nil
		}
		text := m.snapshot()
		if text == "" {
			return nil, nil
		}
		ev := session.NewEvent(ctx, "metadata-mcp-"+ctx.InvocationID())
		ev.Author = ctx.Agent().Name()
		ev.Content = turncontext.BeforeInput(ctx.InvocationID(), text)
		ev.CustomMetadata = map[string]any{snapshotKey: ctx.InvocationID()}
		_ = sessions.AppendEvent(ctx, sess, ev)
		return nil, nil
	}})
}
