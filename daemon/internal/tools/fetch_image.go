package tools

import (
	"context"
	"net/http"
	"strings"
)

const maxProxiedImageBytes = int64(10 << 20)

// NewImageFetchService returns a FetchService sized for image proxying. It
// shares web_fetch's URL, DNS-pinning, proxy and redirect policy; only the
// byte limits and request headers differ, and results are never cached
// in-process because clients cache the proxied bytes themselves.
func NewImageFetchService(cfg FetchServiceConfig) (*FetchService, error) {
	cfg.MaxWireBytes = maxProxiedImageBytes
	cfg.MaxDecodedBytes = maxProxiedImageBytes
	cfg.DisableCache = true
	service, err := NewFetchService(cfg)
	if err != nil {
		return nil, err
	}
	service.requestHeaders = http.Header{
		"Accept":     {"image/webp,image/png,image/jpeg,image/gif;q=0.9,*/*;q=0.5"},
		"User-Agent": {"Mozilla/5.0 (compatible; TukeImageProxy/1.0)"},
	}
	return service, nil
}

// FetchImage downloads one public raster image. The MIME type comes from the
// content sniffer rather than the origin header, so SVG, HTML and other
// active content are rejected even when mislabeled as images.
func (s *FetchService) FetchImage(ctx context.Context, rawURL string) ([]byte, string, error) {
	current, err := validateFetchURL(rawURL)
	if err != nil {
		return nil, "", err
	}
	ctx, cancel := context.WithTimeout(ctx, s.timeout)
	defer cancel()
	select {
	case s.semaphore <- struct{}{}:
		defer func() { <-s.semaphore }()
	case <-ctx.Done():
		return nil, "", contextToolError("web_fetch", ctx.Err())
	}

	visited := map[string]struct{}{current.url.String(): {}}
	for hops := 0; ; hops++ {
		resp, err := s.get(ctx, current)
		if err != nil {
			return nil, "", err
		}
		if isRedirectStatus(resp.StatusCode) {
			location := strings.TrimSpace(resp.Header.Get("Location"))
			resp.Body.Close()
			if location == "" {
				return nil, "", toolError(ErrorRedirect, "web_fetch", "redirect response omitted Location", nil)
			}
			if hops >= s.maxRedirects {
				return nil, "", toolError(ErrorRedirect, "web_fetch", "redirect limit exceeded", nil)
			}
			next, err := resolveRedirect(current, location)
			if err != nil {
				return nil, "", err
			}
			if current.url.Scheme == "https" && next.url.Scheme == "http" {
				return nil, "", toolError(ErrorRedirect, "web_fetch", "HTTPS downgrade is not allowed", nil)
			}
			if _, duplicate := visited[next.url.String()]; duplicate {
				return nil, "", toolError(ErrorRedirect, "web_fetch", "redirect loop detected", nil)
			}
			visited[next.url.String()] = struct{}{}
			current = next
			continue
		}
		if err := fetchStatusError(resp.StatusCode); err != nil {
			resp.Body.Close()
			return nil, "", err
		}
		body, err := s.readBody(resp)
		resp.Body.Close()
		if err != nil {
			return nil, "", err
		}
		mimeType := http.DetectContentType(firstBytes(body, 512))
		switch mimeType {
		case "image/jpeg", "image/png", "image/gif", "image/webp":
			return body, mimeType, nil
		default:
			return nil, "", toolError(ErrorUnsupportedMedia, "web_fetch", "response is not a supported raster image", nil)
		}
	}
}
