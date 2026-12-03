package tools

import (
	"context"
	"fmt"
	"net"
	"net/netip"
	"net/url"
	"strconv"
	"strings"
	"unicode"
	"unicode/utf8"

	"golang.org/x/net/idna"
)

const maxURLBytes = 4096

// DNSResolver is the deliberately small resolver surface used by web_fetch.
// It is exported so tests can model split-horizon and rebinding answers.
type DNSResolver interface {
	LookupNetIP(ctx context.Context, network, host string) ([]netip.Addr, error)
}

type defaultResolver struct{ resolver *net.Resolver }

func (r defaultResolver) LookupNetIP(ctx context.Context, network, host string) ([]netip.Addr, error) {
	return r.resolver.LookupNetIP(ctx, network, host)
}

type validatedURL struct {
	url      *url.URL
	hostname string
	port     string
}

func validateFetchURL(raw string) (validatedURL, error) {
	raw = strings.TrimSpace(raw)
	if raw == "" || len(raw) > maxURLBytes || !utf8.ValidString(raw) {
		return validatedURL{}, toolError(ErrorInvalidArgument, "web_fetch", "url must contain 1 to 4096 bytes", nil)
	}
	if hasUnsafeURLRune(raw) {
		return validatedURL{}, toolError(ErrorInvalidArgument, "web_fetch", "url contains control characters", nil)
	}
	u, err := url.Parse(raw)
	if err != nil || !u.IsAbs() || u.Opaque != "" {
		return validatedURL{}, toolError(ErrorInvalidArgument, "web_fetch", "url must be an absolute HTTP(S) URL", nil)
	}
	u.Scheme = strings.ToLower(u.Scheme)
	if u.Scheme != "http" && u.Scheme != "https" {
		return validatedURL{}, toolError(ErrorInvalidArgument, "web_fetch", "only HTTP(S) URLs are supported", nil)
	}
	if u.User != nil {
		return validatedURL{}, toolError(ErrorInvalidArgument, "web_fetch", "userinfo is not allowed in URLs", nil)
	}
	host, err := canonicalHostname(u.Hostname())
	if err != nil {
		return validatedURL{}, toolError(ErrorInvalidArgument, "web_fetch", "url has an invalid hostname", nil)
	}
	if isLocalHostname(host) {
		return validatedURL{}, toolError(ErrorPermissionDenied, "web_fetch", "local hostnames are not allowed", nil)
	}
	port := u.Port()
	if port == "" {
		if u.Scheme == "https" {
			port = "443"
		} else {
			port = "80"
		}
	}
	if number, err := strconv.ParseUint(port, 10, 16); err != nil || number == 0 {
		return validatedURL{}, toolError(ErrorInvalidArgument, "web_fetch", "url has an invalid port", nil)
	}
	u.Fragment = ""
	u.Host = hostForURL(host, u.Port())
	return validatedURL{url: u, hostname: host, port: port}, nil
}

// canonicalCandidateURL performs the structural checks required for search
// results. It intentionally does not resolve candidate hosts; web_fetch applies
// the network policy if the candidate is subsequently read.
func canonicalCandidateURL(raw string) (string, error) {
	raw = strings.TrimSpace(raw)
	if raw == "" || len(raw) > maxURLBytes || !utf8.ValidString(raw) || hasUnsafeURLRune(raw) {
		return "", fmt.Errorf("invalid candidate URL")
	}
	u, err := url.Parse(raw)
	if err != nil || !u.IsAbs() || u.Opaque != "" || u.User != nil {
		return "", fmt.Errorf("invalid candidate URL")
	}
	u.Scheme = strings.ToLower(u.Scheme)
	if u.Scheme != "http" && u.Scheme != "https" {
		return "", fmt.Errorf("invalid candidate URL")
	}
	host, err := canonicalHostname(u.Hostname())
	if err != nil {
		return "", fmt.Errorf("invalid candidate URL")
	}
	port := u.Port()
	if (u.Scheme == "http" && port == "80") || (u.Scheme == "https" && port == "443") {
		port = ""
	}
	u.Host = hostForURL(host, port)
	u.Fragment = ""
	return u.String(), nil
}

func canonicalHostname(host string) (string, error) {
	host = strings.TrimSuffix(strings.ToLower(strings.TrimSpace(host)), ".")
	if host == "" || strings.Contains(host, "%") {
		return "", fmt.Errorf("empty or zoned host")
	}
	if ip, err := netip.ParseAddr(host); err == nil {
		return ip.Unmap().String(), nil
	}
	ascii, err := idna.Lookup.ToASCII(host)
	if err != nil || ascii == "" || len(ascii) > 253 {
		return "", fmt.Errorf("invalid IDNA hostname")
	}
	for _, label := range strings.Split(ascii, ".") {
		if label == "" || len(label) > 63 || label[0] == '-' || label[len(label)-1] == '-' {
			return "", fmt.Errorf("invalid DNS label")
		}
	}
	return strings.ToLower(ascii), nil
}

func hostForURL(host, port string) string {
	if port != "" {
		return net.JoinHostPort(host, port)
	}
	if strings.Contains(host, ":") {
		return "[" + host + "]"
	}
	return host
}

func hasUnsafeURLRune(value string) bool {
	for _, r := range value {
		if unicode.IsControl(r) || unicode.IsSpace(r) && r != ' ' {
			return true
		}
	}
	return false
}

func isLocalHostname(host string) bool {
	if host == "localhost" {
		return true
	}
	for _, suffix := range []string{".localhost", ".local", ".localdomain", ".internal", ".home", ".lan"} {
		if strings.HasSuffix(host, suffix) {
			return true
		}
	}
	return false
}

var deniedIPPfx = mustPrefixes(
	"0.0.0.0/8",
	"10.0.0.0/8",
	"100.64.0.0/10",
	"127.0.0.0/8",
	"169.254.0.0/16",
	"172.16.0.0/12",
	"192.0.0.0/24",
	"192.0.2.0/24",
	"192.31.196.0/24",
	"192.52.193.0/24",
	"192.88.99.0/24",
	"192.168.0.0/16",
	"192.175.48.0/24",
	"198.18.0.0/15",
	"198.51.100.0/24",
	"203.0.113.0/24",
	"224.0.0.0/4",
	"240.0.0.0/4",
	"::/128",
	"::1/128",
	"::ffff:0:0/96",
	"64:ff9b::/96",
	"64:ff9b:1::/48",
	"100::/64",
	"2001::/23",
	"2001:db8::/32",
	"2002::/16",
	"3fff::/20",
	"5f00::/16",
	"fc00::/7",
	"fec0::/10",
	"fe80::/10",
	"ff00::/8",
)

func mustPrefixes(values ...string) []netip.Prefix {
	result := make([]netip.Prefix, 0, len(values))
	for _, value := range values {
		result = append(result, netip.MustParsePrefix(value))
	}
	return result
}

func isPublicIP(ip netip.Addr) bool {
	if !ip.IsValid() {
		return false
	}
	ip = ip.Unmap()
	if !ip.IsGlobalUnicast() || ip.IsPrivate() || ip.IsLoopback() || ip.IsUnspecified() || ip.IsMulticast() || ip.IsLinkLocalUnicast() || ip.IsLinkLocalMulticast() {
		return false
	}
	for _, prefix := range deniedIPPfx {
		if prefix.Contains(ip) {
			return false
		}
	}
	return true
}

func resolvePublicIPs(ctx context.Context, resolver DNSResolver, host string) ([]netip.Addr, error) {
	if literal, err := netip.ParseAddr(host); err == nil {
		literal = literal.Unmap()
		if !isPublicIP(literal) {
			return nil, toolError(ErrorPermissionDenied, "web_fetch", "target address is not public", nil)
		}
		return []netip.Addr{literal}, nil
	}
	answers, err := resolver.LookupNetIP(ctx, "ip", host)
	if err != nil {
		return nil, contextToolError("web_fetch", err)
	}
	if len(answers) == 0 {
		return nil, retryableToolError(ErrorUnavailable, "web_fetch", "DNS returned no addresses", 0, nil)
	}
	seen := make(map[netip.Addr]struct{}, len(answers))
	public := make([]netip.Addr, 0, len(answers))
	for _, answer := range answers {
		answer = answer.Unmap()
		// Reject the complete answer set when even one record is non-public.
		if !isPublicIP(answer) {
			return nil, toolError(ErrorPermissionDenied, "web_fetch", "DNS answer contains a non-public address", nil)
		}
		if _, ok := seen[answer]; !ok {
			seen[answer] = struct{}{}
			public = append(public, answer)
		}
	}
	return public, nil
}
