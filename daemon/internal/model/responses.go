package model

import (
	"encoding/json"
	"errors"
	"net"
	"net/url"
	"regexp"
	"slices"
	"strings"
	"unicode"
)

const ProviderThirdPartyResponses = "third-party-responses"

// NormalizeThirdPartyHostedTools validates and deduplicates hosted tool types
// enabled on a third-party Responses API connection.
func NormalizeThirdPartyHostedTools(tools []HostedToolType) ([]HostedToolType, bool) {
	if len(tools) == 0 {
		return nil, true
	}
	out := make([]HostedToolType, 0, len(tools))
	for _, raw := range tools {
		tool := HostedToolType(strings.TrimSpace(string(raw)))
		switch tool {
		case HostedToolWebSearch:
		default:
			return nil, false
		}
		if !slices.Contains(out, tool) {
			out = append(out, tool)
		}
	}
	return out, true
}

func IsResponsesConnection(id string) bool {
	suffix, ok := strings.CutPrefix(id, "responses-")
	if !ok || len(suffix) != 32 {
		return false
	}
	for _, c := range suffix {
		if !(c >= '0' && c <= '9' || c >= 'a' && c <= 'f') {
			return false
		}
	}
	return true
}

func ValidResponsesModel(id string) bool {
	return len(id) > 0 && len(id) <= 256 && strings.IndexFunc(id, func(r rune) bool { return unicode.IsControl(r) || unicode.IsSpace(r) }) < 0
}

func ResponsesBaseURL(raw string) (string, error) {
	raw = strings.TrimSpace(raw)
	u, err := url.Parse(raw)
	invalid := errors.New("请输入含版本路径的 HTTPS API 根地址（回环可用 HTTP），不要包含凭据、查询参数、片段、/models 或 /responses")
	if err != nil || len(raw) > 2048 || u.Hostname() == "" || u.User != nil || strings.ContainsAny(raw, "?#\\") {
		return "", invalid
	}
	if u.Scheme != "https" && !(u.Scheme == "http" && (strings.EqualFold(u.Hostname(), "localhost") || net.ParseIP(u.Hostname()).IsLoopback())) {
		return "", invalid
	}
	path := strings.ToLower(strings.TrimRight(u.Path, "/"))
	if strings.HasSuffix(path, "/models") || strings.HasSuffix(path, "/responses") || strings.HasSuffix(path, "/chat/completions") {
		return "", invalid
	}
	u.Host = strings.ToLower(u.Host)
	return strings.TrimRight(u.String(), "/"), nil
}

// ResponsesCatalogURL validates an optional custom model catalog endpoint.
// Unlike ResponsesBaseURL it points to a full endpoint (may end in /models and
// carry query parameters), but must not embed credentials, fragments or backslashes.
func ResponsesCatalogURL(raw string) (string, error) {
	raw = strings.TrimSpace(raw)
	if raw == "" {
		return "", nil
	}
	u, err := url.Parse(raw)
	invalid := errors.New("模型目录 URL 无效：请输入 HTTPS 地址（回环可用 HTTP），不要包含账号信息、片段或反斜杠")
	if err != nil || len(raw) > 2048 || u.Hostname() == "" || u.User != nil || strings.ContainsAny(raw, "#\\") || strings.IndexFunc(raw, unicode.IsControl) >= 0 {
		return "", invalid
	}
	if u.Scheme != "https" && !(u.Scheme == "http" && (strings.EqualFold(u.Hostname(), "localhost") || net.ParseIP(u.Hostname()).IsLoopback())) {
		return "", invalid
	}
	u.Host = strings.ToLower(u.Host)
	if len(u.String()) > 2048 {
		return "", invalid
	}
	return u.String(), nil
}

// CatalogUsesKey compares validated URLs by scheme, host and effective port.
func CatalogUsesKey(base, catalog string, sendCrossOrigin bool) bool {
	if catalog == "" || sendCrossOrigin {
		return true
	}
	a, e1 := url.Parse(base)
	b, e2 := url.Parse(catalog)
	if e1 != nil || e2 != nil || a.Scheme != b.Scheme || a.Hostname() == "" || a.Hostname() != b.Hostname() {
		return false
	}
	port := func(u *url.URL) string {
		if p := u.Port(); p != "" {
			return p
		}
		if u.Scheme == "https" {
			return "443"
		}
		return "80"
	}
	return port(a) == port(b)
}

// CatalogTools takes precedence by type, never disabling connection defaults.
// Preserve provider options (including nested objects and large numbers) without
// projecting them into the provider-neutral options used by built-in profiles.
type CatalogTools []HostedToolDefinition

var catalogToolType = regexp.MustCompile(`^[a-z][a-z0-9_-]{0,63}$`)

func (tools *CatalogTools) UnmarshalJSON(data []byte) error {
	var entries []map[string]json.RawMessage
	if err := json.Unmarshal(data, &entries); err != nil || len(entries) > 32 {
		return errors.New("invalid hosted_tools array")
	}
	if entries == nil {
		*tools = nil
		return nil
	}
	result := make(CatalogTools, 0, len(entries))
	seen := map[string]bool{}
	for _, fields := range entries {
		var name string
		if json.Unmarshal(fields["type"], &name) != nil || !catalogToolType.MatchString(name) || seen[name] {
			return errors.New("invalid or duplicate hosted tool type")
		}
		// Catalogs cannot register executable client tools or remote MCP servers.
		switch name {
		case "function", "custom", "custom_tool", "namespace", "mcp", "remote_mcp", "computer", "computer_use_preview", "apply_patch", "shell", "local_shell", "tool_search":
			return errors.New("unsupported client or MCP tool in hosted_tools")
		}
		for k := range fields {
			if k != "type" && strings.EqualFold(k, "type") {
				return errors.New("ambiguous hosted tool type")
			}
		}
		seen[name] = true
		raw, err := json.Marshal(fields)
		if err != nil || len(raw) > 16384 {
			return errors.New("invalid hosted tool options")
		}
		result = append(result, HostedToolDefinition{Type: HostedToolType(name), catalogJSON: string(raw)})
	}
	*tools = result
	return nil
}

// Merge keeps catalog order, then appends only missing connection defaults.
// Both inputs belong to shared snapshots and must remain immutable.
func (tools CatalogTools) Merge(defaults []HostedToolDefinition) []HostedToolDefinition {
	if len(tools) == 0 {
		return defaults
	}
	merged := slices.Clip(tools)
	for _, d := range defaults {
		if !slices.ContainsFunc(merged, func(t HostedToolDefinition) bool { return t.Type == d.Type }) {
			merged = append(merged, d)
		}
	}
	return merged
}

func (t HostedToolDefinition) CatalogJSON() string { return t.catalogJSON }

func (t HostedToolDefinition) MarshalJSON() ([]byte, error) {
	if t.catalogJSON != "" {
		return []byte(t.catalogJSON), nil
	}
	type plain HostedToolDefinition
	return json.Marshal(plain(t))
}
