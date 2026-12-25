package model

import (
	"errors"
	"net"
	"net/url"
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
