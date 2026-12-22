package api

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"image"
	"net/http"
	"net/http/httptest"
	"net/url"
	"testing"

	"github.com/arloor/tuka/daemon/internal/localmedia"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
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
		"/api/chat/image_proxy": http.StatusBadRequest,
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

func TestProxyImageThumbnailAndConditionalRequest(t *testing.T) {
	fetcher := &fakeImageFetcher{data: testPNG(t, 250, 1000)}
	server, _ := testServer(t, func(cfg *Config) { cfg.Images = fetcher })
	path := imageProxyPath("/api/chat/image_proxy", "https://example.com/portrait.png")
	get := func(query, etag string) *httptest.ResponseRecorder {
		request := httptest.NewRequest(http.MethodGet, path+query, nil)
		setTestIdentity(request, "owner@example.com")
		request.Header.Set("If-None-Match", etag)
		response := httptest.NewRecorder()
		server.ServeHTTP(response, request)
		return response
	}
	thumb := get("&w=320", "")
	if thumb.Code != http.StatusOK {
		t.Fatalf("thumbnail status = %d, body = %s", thumb.Code, thumb.Body)
	}
	cfg, _, err := image.DecodeConfig(bytes.NewReader(thumb.Body.Bytes()))
	if err != nil || cfg.Width != 80 || cfg.Height != 320 {
		t.Fatalf("thumbnail size = %dx%d: %v", cfg.Width, cfg.Height, err)
	}
	etag := thumb.Header().Get("ETag")
	if etag == "" || thumb.Header().Get("X-Image-Variant") != "thumbnail" || thumb.Header().Get("X-Image-Width") != "250" || thumb.Header().Get("X-Image-Height") != "1000" {
		t.Fatalf("missing original dimensions/ETag: %v", thumb.Header())
	}
	small := get("&w=1024", "")
	if small.Header().Get("X-Image-Variant") != "original" || !bytes.Equal(small.Body.Bytes(), fetcher.data) {
		t.Fatal("a small proxy image should be returned as an original")
	}
	unchanged := get("&w=320", `"other", W/`+etag)
	if unchanged.Code != http.StatusNotModified || unchanged.Body.Len() != 0 ||
		unchanged.Header().Get("ETag") != etag || unchanged.Header().Get("Content-Security-Policy") == "" ||
		unchanged.Header().Get("Cache-Control") != "private, max-age=604800" {
		t.Fatalf("invalid 304: status %d, headers %v", unchanged.Code, unchanged.Header())
	}
	original := get("&w=invalid", etag)
	if original.Code != http.StatusOK || original.Header().Get("ETag") == etag || !bytes.Equal(original.Body.Bytes(), fetcher.data) {
		t.Fatalf("invalid width should fall back to original: code %d, headers %v", original.Code, original.Header())
	}
}

func TestSessionDetailIncludesOnlyReferencedCachedRemoteImageDimensions(t *testing.T) {
	data := testPNG(t, 1200, 630)
	cache := localmedia.NewRemoteImageCache(newTestLocalMedia(t), func(context.Context, string) ([]byte, string, error) {
		return data, "image/png", nil
	})
	server, sessions := testServer(t, func(cfg *Config) { cfg.Images = cache })
	ctx := context.Background()
	created, err := sessions.Create(ctx, &session.CreateRequest{
		AppName: "tuke", UserID: "test-user", SessionID: "image-dimensions",
	})
	if err != nil {
		t.Fatal(err)
	}
	const tagged = "https://img.example/chart_(day).png?x=1&y=2"
	const thought = "http://img.example/thought.png"
	for _, url := range []string{tagged, thought, "https://img.example/unreferenced.png"} {
		path := imageProxyPath("/api/chat/image_proxy", url) + "&w=320"
		request := httptest.NewRequest(http.MethodGet, path, nil)
		setTestIdentity(request, "test-user")
		response := httptest.NewRecorder()
		server.ServeHTTP(response, request)
		if response.Code != http.StatusOK {
			t.Fatalf("proxy %s: %d", url, response.Code)
		}
	}
	get := func() map[string]localmedia.ImageDimension {
		request := httptest.NewRequest(http.MethodGet, "/api/chat/sessions/image-dimensions", nil)
		setTestIdentity(request, "test-user")
		response := httptest.NewRecorder()
		server.ServeHTTP(response, request)
		if response.Code != http.StatusOK {
			t.Fatalf("session status: %d, body: %s", response.Code, response.Body)
		}
		var detail struct {
			ImageDimensions map[string]localmedia.ImageDimension
		}
		if err := json.Unmarshal(response.Body.Bytes(), &detail); err != nil {
			t.Fatal(err)
		}
		return detail.ImageDimensions
	}
	if dims := get(); dims != nil {
		t.Fatalf("expected imageDimensions to be omitted: %v", dims)
	}
	event := session.NewEvent(ctx, "invocation-image")
	event.Author = "test_agent"
	event.Content = &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
		{Text: fmt.Sprintf(`![chart](<%s> "daily chart") ![duplicate](%s) ![missing](https://img.example/missing.png)`, tagged, tagged)},
		{Text: fmt.Sprintf("![thought](%s)", thought), Thought: true},
	}}
	if err := sessions.AppendEvent(ctx, created.Session, event); err != nil {
		t.Fatal(err)
	}
	want := localmedia.ImageDimension{Width: 1200, Height: 630}
	if dims := get(); len(dims) != 2 || dims[tagged] != want || dims[thought] != want {
		t.Fatalf("unexpected imageDimensions: %v", dims)
	}
}
