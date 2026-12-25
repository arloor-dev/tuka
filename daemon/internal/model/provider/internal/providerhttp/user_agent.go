package providerhttp

import (
	"net/http"
	"strings"
)

type userAgentRoundTripper struct {
	base      http.RoundTripper
	userAgent string
}

func (rt *userAgentRoundTripper) RoundTrip(req *http.Request) (*http.Response, error) {
	clone := req.Clone(req.Context())
	clone.Header.Set("User-Agent", rt.userAgent)
	return rt.base.RoundTrip(clone)
}

// WithUserAgent returns a shallow copy of client whose transport always sends
// the specified User-Agent header on outbound requests.
func WithUserAgent(client *http.Client, userAgent string) *http.Client {
	userAgent = strings.TrimSpace(userAgent)
	if userAgent == "" {
		return client
	}
	var cloned http.Client
	if client != nil {
		cloned = *client
	}
	base := cloned.Transport
	if base == nil {
		base = http.DefaultTransport
	}
	cloned.Transport = &userAgentRoundTripper{
		base:      base,
		userAgent: userAgent,
	}
	return &cloned
}
