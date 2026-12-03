package api

import (
	"bytes"
	"context"
	"errors"
	"net/http"
	"net/http/httptest"
	"net/url"
	"testing"
)

type fakeImageFetcher struct {
	data []byte
	err  error
	urls []string
}

func (f *fakeImageFetcher) FetchImage(_ context.Context, rawURL string) ([]byte, string, error) {
	f.urls = append(f.urls, rawURL)
	if f.err != nil {
		return nil, "", f.err
	}
	return f.data, "image/png", nil
}

func imageProxyPath(prefix, target string) string {
	return prefix + "?url=" + url.QueryEscape(target)
}

func TestProxyImageServesSniffedBytesToAuthenticatedUser(t *testing.T) {
	fetcher := &fakeImageFetcher{data: testPNG(t, 2, 2)}
	server, _ := testServer(t, func(cfg *Config) { cfg.Images = fetcher })
	target := "https://img.example/a b.png?x=1&y=2"

	request := httptest.NewRequest(http.MethodGet, imageProxyPath("/api/chat/image_proxy", target), nil)
	setTestIdentity(request, "owner@example.com")
	recorder := httptest.NewRecorder()
	server.ServeHTTP(recorder, request)
	if recorder.Code != http.StatusOK {
		t.Fatalf("status = %d, body = %s", recorder.Code, recorder.Body.String())
	}
	if recorder.Header().Get("Content-Type") != "image/png" || !bytes.Equal(recorder.Body.Bytes(), fetcher.data) {
		t.Fatalf("headers = %v", recorder.Header())
	}
	if recorder.Header().Get("Content-Security-Policy") == "" || recorder.Header().Get("X-Content-Type-Options") != "nosniff" {
		t.Fatalf("missing hardening headers: %v", recorder.Header())
	}
	if len(fetcher.urls) != 1 || fetcher.urls[0] != target {
		t.Fatalf("fetched = %v", fetcher.urls)
	}

	anonymous := httptest.NewRequest(http.MethodGet, imageProxyPath("/api/chat/image_proxy", target), nil)
	anonymous.Header.Set("Authorization", "Bearer "+testInternalAPIKey)
	anonymousRecorder := httptest.NewRecorder()
	server.ServeHTTP(anonymousRecorder, anonymous)
	if anonymousRecorder.Code != http.StatusUnauthorized {
		t.Fatalf("anonymous status = %d", anonymousRecorder.Code)
	}
}

func TestProxyImageReportsFetchFailureAndMissingURL(t *testing.T) {
	fetcher := &fakeImageFetcher{err: errors.New("target address is not public")}
	server, _ := testServer(t, func(cfg *Config) { cfg.Images = fetcher })
	for path, want := range map[string]int{
		imageProxyPath("/api/chat/image_proxy", "http://169.254.169.254/"): http.StatusBadGateway,
		"/api/chat/image_proxy":                                            http.StatusBadRequest,
	} {
		request := httptest.NewRequest(http.MethodGet, path, nil)
		setTestIdentity(request, "owner@example.com")
		recorder := httptest.NewRecorder()
		server.ServeHTTP(recorder, request)
		if recorder.Code != want {
			t.Fatalf("%s: status = %d, want %d", path, recorder.Code, want)
		}
	}
}
