package hostenv

import (
	"fmt"
	"net"
	"net/url"
	"strconv"
	"strings"

	"golang.org/x/net/http/httpproxy"
)

// parseScutilProxyOutput parses `scutil --proxy` output on macOS into an
// httpproxy.Config.
func parseScutilProxyOutput(raw string) httpproxy.Config {
	var (
		httpEnable  bool
		httpHost    string
		httpPort    int
		httpsEnable bool
		httpsHost   string
		httpsPort   int
		socksEnable bool
		socksHost   string
		socksPort   int
		exceptions  []string
		inExcept    bool
	)

	for _, rawLine := range strings.Split(raw, "\n") {
		line := strings.TrimSpace(rawLine)
		if line == "" {
			continue
		}
		if inExcept {
			if line == "}" {
				inExcept = false
				continue
			}
			if idx := strings.Index(line, ":"); idx >= 0 {
				val := strings.TrimSpace(line[idx+1:])
				if val != "" {
					exceptions = append(exceptions, val)
				}
			}
			continue
		}
		if strings.HasPrefix(line, "ExceptionsList") && strings.Contains(line, "{") {
			inExcept = true
			continue
		}
		idx := strings.Index(line, ":")
		if idx < 0 {
			continue
		}
		key := strings.TrimSpace(line[:idx])
		val := strings.TrimSpace(line[idx+1:])
		switch key {
		case "HTTPEnable":
			httpEnable = val == "1"
		case "HTTPProxy":
			httpHost = val
		case "HTTPPort":
			httpPort, _ = strconv.Atoi(val)
		case "HTTPSEnable":
			httpsEnable = val == "1"
		case "HTTPSProxy":
			httpsHost = val
		case "HTTPSPort":
			httpsPort, _ = strconv.Atoi(val)
		case "SOCKSEnable":
			socksEnable = val == "1"
		case "SOCKSProxy":
			socksHost = val
		case "SOCKSPort":
			socksPort, _ = strconv.Atoi(val)
		}
	}

	var cfg httpproxy.Config
	if httpEnable && httpHost != "" {
		cfg.HTTPProxy = formatProxyEndpoint("http", httpHost, httpPort)
	}
	if httpsEnable && httpsHost != "" {
		// macOS HTTPSProxy is an HTTP CONNECT proxy endpoint.
		cfg.HTTPSProxy = formatProxyEndpoint("http", httpsHost, httpsPort)
	}
	if socksEnable && socksHost != "" {
		socksURL := formatProxyEndpoint("socks5", socksHost, socksPort)
		if cfg.HTTPProxy == "" {
			cfg.HTTPProxy = socksURL
		}
		if cfg.HTTPSProxy == "" {
			cfg.HTTPSProxy = socksURL
		}
	}
	if cfg.HTTPProxy != "" || cfg.HTTPSProxy != "" {
		cfg.NoProxy = normalizeNoProxyEntries(exceptions)
	}
	return cfg
}

// parseWindowsInternetSettings parses Windows HKCU Internet Settings values
// (ProxyEnable, ProxyServer, ProxyOverride) into an httpproxy.Config.
func parseWindowsInternetSettings(enabled uint64, proxyServer, proxyOverride string) httpproxy.Config {
	if enabled == 0 {
		return httpproxy.Config{}
	}
	server := strings.TrimSpace(proxyServer)
	if server == "" {
		return httpproxy.Config{}
	}

	var (
		cfg        httpproxy.Config
		socksProxy string
	)

	if strings.Contains(server, "=") {
		parts := strings.FieldsFunc(server, func(r rune) bool {
			return r == ';' || r == ' ' || r == '\t'
		})
		for _, part := range parts {
			eq := strings.IndexByte(part, '=')
			if eq <= 0 {
				continue
			}
			scheme := strings.ToLower(strings.TrimSpace(part[:eq]))
			addr := strings.TrimSpace(part[eq+1:])
			if addr == "" {
				continue
			}
			switch scheme {
			case "http":
				cfg.HTTPProxy = ensureProxyScheme("http", addr)
			case "https":
				cfg.HTTPSProxy = ensureProxyScheme("http", addr)
			case "socks", "socks5", "socks4":
				socksProxy = ensureProxyScheme("socks5", addr)
			}
		}
	} else {
		ep := ensureProxyScheme("http", server)
		cfg.HTTPProxy = ep
		cfg.HTTPSProxy = ep
	}

	if socksProxy != "" {
		if cfg.HTTPProxy == "" {
			cfg.HTTPProxy = socksProxy
		}
		if cfg.HTTPSProxy == "" {
			cfg.HTTPSProxy = socksProxy
		}
	}

	if cfg.HTTPProxy != "" || cfg.HTTPSProxy != "" {
		overrideEntries := strings.FieldsFunc(proxyOverride, func(r rune) bool {
			return r == ';' || r == ','
		})
		cfg.NoProxy = normalizeNoProxyEntries(overrideEntries)
	}
	return cfg
}

// parseGSettingsProxy converts GNOME org.gnome.system.proxy settings into an
// httpproxy.Config.
func parseGSettingsProxy(
	mode string,
	httpHost string, httpPort int,
	httpsHost string, httpsPort int,
	socksHost string, socksPort int,
	ignoreHostsRaw string,
) httpproxy.Config {
	if trimGSettingsString(mode) != "manual" {
		return httpproxy.Config{}
	}
	httpHost = trimGSettingsString(httpHost)
	httpsHost = trimGSettingsString(httpsHost)
	socksHost = trimGSettingsString(socksHost)

	var cfg httpproxy.Config
	if httpHost != "" && httpPort > 0 {
		cfg.HTTPProxy = formatProxyEndpoint("http", httpHost, httpPort)
	}
	if httpsHost != "" && httpsPort > 0 {
		cfg.HTTPSProxy = formatProxyEndpoint("http", httpsHost, httpsPort)
	}
	if socksHost != "" && socksPort > 0 {
		socksURL := formatProxyEndpoint("socks5", socksHost, socksPort)
		if cfg.HTTPProxy == "" {
			cfg.HTTPProxy = socksURL
		}
		if cfg.HTTPSProxy == "" {
			cfg.HTTPSProxy = socksURL
		}
	}
	if cfg.HTTPProxy != "" || cfg.HTTPSProxy != "" {
		cfg.NoProxy = normalizeNoProxyEntries(parseGSettingsStringList(ignoreHostsRaw))
	}
	return cfg
}

// parseKioslavercProxy parses KDE ~/.config/kioslaverc [Proxy Settings] into
// an httpproxy.Config.
func parseKioslavercProxy(content string) httpproxy.Config {
	var (
		inSection  bool
		proxyType  int
		httpProxy  string
		httpsProxy string
		socksProxy string
		noProxyFor string
		reversed   bool
	)
	for _, rawLine := range strings.Split(content, "\n") {
		line := strings.TrimSpace(rawLine)
		if line == "" || strings.HasPrefix(line, "#") || strings.HasPrefix(line, ";") {
			continue
		}
		if strings.HasPrefix(line, "[") && strings.HasSuffix(line, "]") {
			section := strings.TrimSpace(line[1 : len(line)-1])
			inSection = strings.EqualFold(section, "Proxy Settings")
			continue
		}
		if !inSection {
			continue
		}
		eq := strings.IndexByte(line, '=')
		if eq <= 0 {
			continue
		}
		key := strings.TrimSpace(line[:eq])
		val := strings.TrimSpace(line[eq+1:])
		switch key {
		case "ProxyType":
			proxyType, _ = strconv.Atoi(val)
		case "httpProxy":
			httpProxy = parseKDEProxyValue("http", val)
		case "httpsProxy":
			httpsProxy = parseKDEProxyValue("http", val)
		case "socksProxy":
			socksProxy = parseKDEProxyValue("socks5", val)
		case "NoProxyFor":
			noProxyFor = val
		case "ReversedException":
			reversed = strings.EqualFold(val, "true")
		}
	}
	// KDE ProxyType=1 means manually specified proxy configuration.
	if proxyType != 1 {
		return httpproxy.Config{}
	}
	var cfg httpproxy.Config
	cfg.HTTPProxy = httpProxy
	cfg.HTTPSProxy = httpsProxy
	if socksProxy != "" {
		if cfg.HTTPProxy == "" {
			cfg.HTTPProxy = socksProxy
		}
		if cfg.HTTPSProxy == "" {
			cfg.HTTPSProxy = socksProxy
		}
	}
	if (cfg.HTTPProxy != "" || cfg.HTTPSProxy != "") && !reversed && noProxyFor != "" {
		entries := strings.FieldsFunc(noProxyFor, func(r rune) bool {
			return r == ',' || r == ';'
		})
		cfg.NoProxy = normalizeNoProxyEntries(entries)
	}
	return cfg
}

func parseKDEProxyValue(defaultScheme, raw string) string {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return ""
	}
	// KDE often stores "http://127.0.0.1 7890" (host/URL and port separated by a space).
	fields := strings.Fields(trimmed)
	if len(fields) == 2 {
		if port, err := strconv.Atoi(fields[1]); err == nil && port > 0 {
			base := fields[0]
			if strings.Contains(base, "://") {
				if u, parseErr := url.Parse(base); parseErr == nil && u.Hostname() != "" {
					return fmt.Sprintf("%s://%s", u.Scheme, net.JoinHostPort(u.Hostname(), strconv.Itoa(port)))
				}
			}
			return formatProxyEndpoint(defaultScheme, base, port)
		}
	}
	return ensureProxyScheme(defaultScheme, trimmed)
}

func formatProxyEndpoint(defaultScheme, host string, port int) string {
	host = strings.TrimSpace(host)
	if host == "" {
		return ""
	}
	if strings.Contains(host, "://") {
		if u, err := url.Parse(host); err == nil && u.Host != "" {
			if port > 0 && u.Port() == "" {
				u.Host = net.JoinHostPort(u.Hostname(), strconv.Itoa(port))
			}
			return u.String()
		}
		return host
	}
	if port > 0 {
		return fmt.Sprintf("%s://%s", defaultScheme, net.JoinHostPort(strings.Trim(host, "[]"), strconv.Itoa(port)))
	}
	return fmt.Sprintf("%s://%s", defaultScheme, host)
}

func ensureProxyScheme(defaultScheme, raw string) string {
	raw = strings.TrimSpace(raw)
	if raw == "" {
		return ""
	}
	if strings.Contains(raw, "://") {
		return raw
	}
	return defaultScheme + "://" + raw
}

func trimGSettingsString(raw string) string {
	s := strings.TrimSpace(raw)
	if len(s) >= 2 && ((s[0] == '\'' && s[len(s)-1] == '\'') || (s[0] == '"' && s[len(s)-1] == '"')) {
		return strings.TrimSpace(s[1 : len(s)-1])
	}
	return s
}

func parseGSettingsStringList(raw string) []string {
	s := strings.TrimSpace(raw)
	if strings.HasPrefix(s, "@as ") {
		s = strings.TrimSpace(strings.TrimPrefix(s, "@as "))
	}
	s = strings.TrimPrefix(s, "[")
	s = strings.TrimSuffix(s, "]")
	if strings.TrimSpace(s) == "" {
		return nil
	}
	parts := strings.Split(s, ",")
	out := make([]string, 0, len(parts))
	for _, p := range parts {
		if item := trimGSettingsString(p); item != "" {
			out = append(out, item)
		}
	}
	return out
}

func normalizeNoProxyEntries(entries []string) string {
	seen := make(map[string]struct{}, len(entries))
	out := make([]string, 0, len(entries))
	for _, raw := range entries {
		norm := normalizeNoProxyEntry(raw)
		if norm == "" {
			continue
		}
		key := strings.ToLower(norm)
		if _, ok := seen[key]; ok {
			continue
		}
		seen[key] = struct{}{}
		out = append(out, norm)
	}
	return strings.Join(out, ",")
}

func normalizeNoProxyEntry(raw string) string {
	s := strings.TrimSpace(raw)
	if s == "" {
		return ""
	}
	if strings.EqualFold(s, "<local>") {
		return ""
	}
	// Convert common OS wildcard IP patterns into CIDR ranges understood by httpproxy.
	if cidr, ok := wildcardIPToCIDR(s); ok {
		return cidr
	}
	// Convert macOS shorthand CIDR such as "169.254/16" or "10/8".
	if cidr, ok := shortCIDRToFull(s); ok {
		return cidr
	}
	// Convert "*.example.com" -> ".example.com" for httpproxy suffix matching.
	if strings.HasPrefix(s, "*.") {
		s = s[1:]
	}
	if s == "*" {
		return "*"
	}
	// Drop any other unsupported wildcard fragments that httpproxy cannot match.
	if strings.Contains(s, "*") {
		return ""
	}
	return s
}

func wildcardIPToCIDR(s string) (string, bool) {
	if !strings.HasSuffix(s, ".*") {
		return "", false
	}
	prefix := strings.TrimSuffix(s, ".*")
	octets := strings.Split(prefix, ".")
	if len(octets) < 1 || len(octets) > 3 {
		return "", false
	}
	nums := make([]int, 4)
	for i, part := range octets {
		n, err := strconv.Atoi(part)
		if err != nil || n < 0 || n > 255 {
			return "", false
		}
		nums[i] = n
	}
	mask := len(octets) * 8
	return fmt.Sprintf("%d.%d.%d.%d/%d", nums[0], nums[1], nums[2], nums[3], mask), true
}

func shortCIDRToFull(s string) (string, bool) {
	slash := strings.IndexByte(s, '/')
	if slash <= 0 {
		return "", false
	}
	ipPart := s[:slash]
	maskStr := s[slash+1:]
	if _, _, err := net.ParseCIDR(s); err == nil {
		return s, true
	}
	mask, err := strconv.Atoi(maskStr)
	if err != nil || mask < 0 || mask > 32 {
		return "", false
	}
	octets := strings.Split(ipPart, ".")
	if len(octets) < 1 || len(octets) > 3 {
		return "", false
	}
	nums := make([]int, 4)
	for i, part := range octets {
		n, convErr := strconv.Atoi(part)
		if convErr != nil || n < 0 || n > 255 {
			return "", false
		}
		nums[i] = n
	}
	return fmt.Sprintf("%d.%d.%d.%d/%d", nums[0], nums[1], nums[2], nums[3], mask), true
}

func mergeNoProxy(a, b string) string {
	var parts []string
	for _, raw := range []string{a, b} {
		for _, item := range strings.Split(raw, ",") {
			if trimmed := strings.TrimSpace(item); trimmed != "" {
				parts = append(parts, trimmed)
			}
		}
	}
	return normalizeNoProxyEntries(parts)
}
