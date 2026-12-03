package tools

import (
	"bytes"
	"context"
	"net/http"
	"net/http/httptest"
	"net/netip"
	"testing"
)

var testPNG = []byte("\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89")

func TestFetchImageFollowsRedirectAndSniffsType(t *testing.T) {
	var userAgent string
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		if request.URL.Path == "/old.png" {
			writer.Header().Set("Location", "/new.png")
			writer.WriteHeader(http.StatusFound)
			return
		}
		userAgent = request.Header.Get("User-Agent")
		writer.Header().Set("Content-Type", "application/octet-stream")
		_, _ = writer.Write(testPNG)
	}))
	defer server.Close()
	resolver := &fakeDNSResolver{answers: map[string][]netip.Addr{"img.example": {testPublicIP}}}
	dial := &dialRecorder{target: server.Listener.Addr().String()}
	service, err := NewImageFetchService(FetchServiceConfig{Resolver: resolver, DialContext: dial.DialContext, ProxyFunc: noProxyFunc})
	if err != nil {
		t.Fatal(err)
	}
	data, mimeType, err := service.FetchImage(context.Background(), "http://img.example/old.png")
	if err != nil {
		t.Fatal(err)
	}
	if mimeType != "image/png" || !bytes.Equal(data, testPNG) {
		t.Fatalf("mime = %q, data = %q", mimeType, data)
	}
	if userAgent == "" || userAgent == "Go-http-client/1.1" {
		t.Fatalf("user agent = %q", userAgent)
	}
}

func TestFetchImageRejectsActiveContentLabeledAsImage(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
		writer.Header().Set("Content-Type", "image/svg+xml")
		_, _ = writer.Write([]byte(`<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>`))
	}))
	defer server.Close()
	resolver := &fakeDNSResolver{answers: map[string][]netip.Addr{"img.example": {testPublicIP}}}
	dial := &dialRecorder{target: server.Listener.Addr().String()}
	service, err := NewImageFetchService(FetchServiceConfig{Resolver: resolver, DialContext: dial.DialContext, ProxyFunc: noProxyFunc})
	if err != nil {
		t.Fatal(err)
	}
	_, _, err = service.FetchImage(context.Background(), "http://img.example/a.svg")
	if code, ok := ErrorCodeOf(err); !ok || code != ErrorUnsupportedMedia {
		t.Fatalf("error = %v, code = %q", err, code)
	}
}

func TestFetchImageRejectsPrivateTargets(t *testing.T) {
	resolver := &fakeDNSResolver{answers: map[string][]netip.Addr{"metadata.example": {netip.MustParseAddr("169.254.169.254")}}}
	service, err := NewImageFetchService(FetchServiceConfig{Resolver: resolver, ProxyFunc: noProxyFunc})
	if err != nil {
		t.Fatal(err)
	}
	for _, target := range []string{"http://metadata.example/a.png", "http://127.0.0.1/a.png", "http://localhost/a.png", "file:///etc/passwd"} {
		if _, _, err := service.FetchImage(context.Background(), target); err == nil {
			t.Fatalf("%s: expected rejection", target)
		}
	}
}
