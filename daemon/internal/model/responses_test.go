package model

import (
	"strings"
	"testing"
)

func TestResponsesCatalogURL(t *testing.T) {
	for _, tc := range []struct {
		name, in, want string
		ok             bool
	}{
		{"empty", "", "", true},
		{"spaces trimmed and host lowercased", "  https://ARK.cn-beijing.volces.com/api/v3/models?foo=1  ", "https://ark.cn-beijing.volces.com/api/v3/models?foo=1", true},
		{"https full endpoint", "https://example.com/catalog/custom.json", "https://example.com/catalog/custom.json", true},
		{"loopback ipv4 http", "http://127.0.0.1:18080/models", "http://127.0.0.1:18080/models", true},
		{"loopback localhost http", "http://LOCALHOST:18080/models", "http://localhost:18080/models", true},
		{"loopback ipv6 http", "http://[::1]:18080/models", "http://[::1]:18080/models", true},
		{"non-loopback http", "http://example.com/models", "", false},
		{"private ip http is not loopback", "http://192.168.1.10/models", "", false},
		{"userinfo", "https://user:pass@example.com/models", "", false},
		{"fragment", "https://example.com/models#frag", "", false},
		{"empty fragment marker", "https://example.com/models#", "", false},
		{"backslash", `https://example.com/a\b`, "", false},
		{"ftp scheme", "ftp://example.com/models", "", false},
		{"scheme relative", "//example.com/models", "", false},
		{"relative path", "/relative/models", "", false},
		{"embedded control char", "https://example.com/mod\nels", "", false},
		{"too long", strings.Repeat("https://example.com/", 200), "", false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			got, err := ResponsesCatalogURL(tc.in)
			if tc.ok {
				if err != nil || got != tc.want {
					t.Fatalf("ResponsesCatalogURL(%q) = (%q, %v), want %q", tc.in, got, err, tc.want)
				}
			} else if err == nil || got != "" {
				t.Fatalf("ResponsesCatalogURL(%q) = (%q, %v), want error", tc.in, got, err)
			}
		})
	}
}

func TestCatalogUsesKey(t *testing.T) {
	const base = "https://gateway.example.com/v1"
	for _, endpoint := range []string{"", "https://gateway.example.com:443/list?q=1", "https://gateway.example.com/models"} {
		if !CatalogUsesKey(base, endpoint, false) {
			t.Errorf("missing same-origin auth for %s", endpoint)
		}
	}
	for _, endpoint := range []string{"https://cdn.example.com/models", "https://gateway.example.com:8443/list", "http://gateway.example.com:443/list"} {
		if CatalogUsesKey(base, endpoint, false) || !CatalogUsesKey(base, endpoint, true) {
			t.Errorf("cross-origin policy for %s", endpoint)
		}
	}
}
