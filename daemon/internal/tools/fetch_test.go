package tools

import (
	"bytes"
	"compress/gzip"
	"context"
	"crypto/sha256"
	"crypto/x509"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"net"
	"net/http"
	"net/http/httptest"
	"net/netip"
	"net/url"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"google.golang.org/genai"
)

var testPublicIP = netip.MustParseAddr("93.184.216.34")

// noProxyFunc keeps tests hermetic regardless of the ambient proxy environment.
func noProxyFunc(*url.URL) (*url.URL, error) { return nil, nil }

// staticProxyFunc routes every request through proxyURL.
func staticProxyFunc(proxyURL *url.URL) func(*url.URL) (*url.URL, error) {
	return func(*url.URL) (*url.URL, error) { return proxyURL, nil }
}

type fakeDNSResolver struct {
	mu      sync.Mutex
	answers map[string][]netip.Addr
	errors  map[string]error
	calls   []string
}

func (r *fakeDNSResolver) LookupNetIP(_ context.Context, network, host string) ([]netip.Addr, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.calls = append(r.calls, network+":"+host)
	if err := r.errors[host]; err != nil {
		return nil, err
	}
	return append([]netip.Addr(nil), r.answers[host]...), nil
}

func (r *fakeDNSResolver) callCount() int {
	r.mu.Lock()
	defer r.mu.Unlock()
	return len(r.calls)
}

type dialRecorder struct {
	mu        sync.Mutex
	addresses []string
	target    string
}

func (d *dialRecorder) DialContext(ctx context.Context, network, address string) (net.Conn, error) {
	d.mu.Lock()
	d.addresses = append(d.addresses, address)
	d.mu.Unlock()
	var dialer net.Dialer
	return dialer.DialContext(ctx, network, d.target)
}

func (d *dialRecorder) all() []string {
	d.mu.Lock()
	defer d.mu.Unlock()
	return append([]string(nil), d.addresses...)
}

func TestFetchHTMLRedirectPinnedDNSExtractionAndCache(t *testing.T) {
	var requests int
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		requests++
		if request.Host != "public.example" {
			t.Errorf("Host = %q", request.Host)
		}
		if request.Header.Get("Cookie") != "" || request.Header.Get("Authorization") != "" {
			t.Errorf("unexpected credential headers: %#v", request.Header)
		}
		switch request.URL.Path {
		case "/start":
			http.Redirect(writer, request, "/article", http.StatusFound)
		case "/article":
			writer.Header().Set("Content-Type", "text/html; charset=utf-8")
			_, _ = writer.Write([]byte(`<!doctype html><html><head><title> Example title </title><style>.bad{}</style></head><body>
                  <header>skip header</header><nav>skip nav</nav><main>
                  <h1>Useful heading</h1><p>Hello <strong>world</strong>.</p>
                  <ul><li>First</li><li>Second</li></ul>
                  <p><a href="/source#part">Source</a></p><script>steal()</script></main><footer>skip footer</footer>
                </body></html>`))
		default:
			http.NotFound(writer, request)
		}
	}))
	defer server.Close()
	resolver := &fakeDNSResolver{answers: map[string][]netip.Addr{"public.example": {testPublicIP}}}
	dial := &dialRecorder{target: server.Listener.Addr().String()}
	fixedNow := time.Date(2026, 8, 7, 12, 34, 56, 123, time.UTC)
	service, err := NewFetchService(FetchServiceConfig{
		Resolver:      resolver,
		DialContext:   dial.DialContext,
		Now:           func() time.Time { return fixedNow },
		CacheCapacity: 2,
		ProxyFunc:     noProxyFunc,
	})
	if err != nil {
		t.Fatalf("NewFetchService: %v", err)
	}
	output, err := service.Fetch(context.Background(), WebFetchInput{URL: "http://PUBLIC.example/start#ignored", ExtractMode: "markdown"})
	if err != nil {
		t.Fatalf("Fetch: %v", err)
	}
	if output.RequestedURL != "http://public.example/start" || output.URL != "http://public.example/article" || output.StatusCode != http.StatusOK {
		t.Errorf("URLs/status = %#v", output)
	}
	if output.Title != "Example title" || output.MediaType != "text/html" || output.RetrievedAt != fixedNow.Format(time.RFC3339Nano) {
		t.Errorf("metadata = %#v", output)
	}
	for _, want := range []string{"# Useful heading", "Hello world", "- First", "Source (http://public.example/source)"} {
		if !strings.Contains(output.Content, want) {
			t.Errorf("content missing %q:\n%s", want, output.Content)
		}
	}
	for _, unwanted := range []string{"skip header", "skip nav", "skip footer", "steal"} {
		if strings.Contains(output.Content, unwanted) {
			t.Errorf("content contains skipped text %q:\n%s", unwanted, output.Content)
		}
	}
	if len(output.Redirects) != 1 || output.Redirects[0].Kind != "http" || output.Redirects[0].StatusCode != http.StatusFound {
		t.Errorf("redirects = %#v", output.Redirects)
	}
	wantHash := sha256.Sum256([]byte(output.Content))
	if output.ContentSHA256 != hex.EncodeToString(wantHash[:]) {
		t.Errorf("hash = %q", output.ContentSHA256)
	}
	if resolver.callCount() != 2 {
		t.Errorf("DNS calls = %d, want one per hop", resolver.callCount())
	}
	for _, address := range dial.all() {
		if address != "93.184.216.34:80" {
			t.Errorf("dialed %q, want pinned public IP", address)
		}
	}

	cached, err := service.Fetch(context.Background(), WebFetchInput{URL: "http://public.example/start", ExtractMode: "markdown"})
	if err != nil {
		t.Fatalf("cached Fetch: %v", err)
	}
	if !cached.FromCache || cached.Content != output.Content || requests != 2 || resolver.callCount() != 2 {
		t.Errorf("cache miss/mutation: cached=%#v requests=%d DNS=%d", cached, requests, resolver.callCount())
	}
	// Returned slices are copies rather than aliases into the cache.
	cached.Redirects[0].To = "mutated"
	again, err := service.Fetch(context.Background(), WebFetchInput{URL: "http://public.example/start", ExtractMode: "markdown"})
	if err != nil || again.Redirects[0].To == "mutated" {
		t.Fatalf("cached value was mutable: %#v, %v", again, err)
	}
}

func TestFetchRejectsPrivateAndMixedDNSBeforeDial(t *testing.T) {
	for _, test := range []struct {
		name    string
		answers []netip.Addr
	}{
		{name: "private", answers: []netip.Addr{netip.MustParseAddr("10.0.0.2")}},
		{name: "loopback", answers: []netip.Addr{netip.MustParseAddr("127.0.0.1")}},
		{name: "mixed", answers: []netip.Addr{testPublicIP, netip.MustParseAddr("192.168.1.3")}},
		{name: "documentation", answers: []netip.Addr{netip.MustParseAddr("2001:db8::1")}},
		{name: "local-use NAT64", answers: []netip.Addr{netip.MustParseAddr("64:ff9b:1::c000:201")}},
		{name: "deprecated site-local", answers: []netip.Addr{netip.MustParseAddr("fec0::1")}},
	} {
		t.Run(test.name, func(t *testing.T) {
			resolver := &fakeDNSResolver{answers: map[string][]netip.Addr{"target.example": test.answers}}
			dialed := false
			service, err := NewFetchService(FetchServiceConfig{
				Resolver: resolver,
				DialContext: func(context.Context, string, string) (net.Conn, error) {
					dialed = true
					return nil, errors.New("must not dial")
				},
				DisableCache: true,
				ProxyFunc:    noProxyFunc,
			})
			if err != nil {
				t.Fatal(err)
			}
			_, err = service.Fetch(context.Background(), WebFetchInput{URL: "http://target.example/"})
			if code, ok := ErrorCodeOf(err); !ok || code != ErrorPermissionDenied {
				t.Fatalf("error = %v, code = %q", err, code)
			}
			if dialed {
				t.Fatal("private/mixed DNS answer reached dialer")
			}
		})
	}
}

func TestFetchRedirectRevalidatesDNSAndBlocksPrivateTarget(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		writer.Header().Set("Location", "http://private.example/secret")
		writer.WriteHeader(http.StatusFound)
	}))
	defer server.Close()
	resolver := &fakeDNSResolver{answers: map[string][]netip.Addr{
		"public.example":  {testPublicIP},
		"private.example": {netip.MustParseAddr("169.254.169.254")},
	}}
	dial := &dialRecorder{target: server.Listener.Addr().String()}
	service, err := NewFetchService(FetchServiceConfig{Resolver: resolver, DialContext: dial.DialContext, DisableCache: true, ProxyFunc: noProxyFunc})
	if err != nil {
		t.Fatal(err)
	}
	_, err = service.Fetch(context.Background(), WebFetchInput{URL: "http://public.example/"})
	if code, ok := ErrorCodeOf(err); !ok || code != ErrorPermissionDenied {
		t.Fatalf("error = %v, code = %q", err, code)
	}
	if resolver.callCount() != 2 || len(dial.all()) != 1 {
		t.Fatalf("DNS/dials = %d/%v", resolver.callCount(), dial.all())
	}
}

func TestFetchMetaRefreshUsesSharedRedirectBudget(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		writer.Header().Set("Content-Type", "text/html")
		if request.URL.Path == "/one" {
			_, _ = writer.Write([]byte(`<meta http-equiv="refresh" content="0; url=/two"><p>intermediate</p>`))
			return
		}
		_, _ = writer.Write([]byte(`<title>Final</title><main><p>done</p></main>`))
	}))
	defer server.Close()
	resolver := &fakeDNSResolver{answers: map[string][]netip.Addr{"public.example": {testPublicIP}}}
	dial := &dialRecorder{target: server.Listener.Addr().String()}
	service, err := NewFetchService(FetchServiceConfig{Resolver: resolver, DialContext: dial.DialContext, DisableCache: true, ProxyFunc: noProxyFunc})
	if err != nil {
		t.Fatal(err)
	}
	output, err := service.Fetch(context.Background(), WebFetchInput{URL: "http://public.example/one"})
	if err != nil {
		t.Fatal(err)
	}
	if output.URL != "http://public.example/two" || output.Content != "done" || len(output.Redirects) != 1 || output.Redirects[0].Kind != "meta_refresh" {
		t.Fatalf("output = %#v", output)
	}
}

func TestFetchRejectsHTTPSDowngradeAndPreservesTLSHostname(t *testing.T) {
	tlsServer := httptest.NewTLSServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
		writer.Header().Set("Location", "http://example.com/plain")
		writer.WriteHeader(http.StatusFound)
	}))
	defer tlsServer.Close()
	pool := x509.NewCertPool()
	pool.AddCert(tlsServer.Certificate())
	resolver := &fakeDNSResolver{answers: map[string][]netip.Addr{"example.com": {testPublicIP}}}
	dial := &dialRecorder{target: tlsServer.Listener.Addr().String()}
	service, err := NewFetchService(FetchServiceConfig{
		Resolver:     resolver,
		DialContext:  dial.DialContext,
		TLSRootCAs:   pool,
		DisableCache: true,
		ProxyFunc:    noProxyFunc,
	})
	if err != nil {
		t.Fatal(err)
	}
	_, err = service.Fetch(context.Background(), WebFetchInput{URL: "https://example.com/"})
	if code, ok := ErrorCodeOf(err); !ok || code != ErrorRedirect {
		t.Fatalf("error = %v, code = %q", err, code)
	}
	if got := dial.all(); len(got) != 1 || got[0] != "93.184.216.34:443" {
		t.Fatalf("dial addresses = %v", got)
	}
}

func TestFetchLimitsEncodingMediaAndTruncation(t *testing.T) {
	tests := []struct {
		name            string
		contentType     string
		contentEncoding string
		body            func() []byte
		maxDecoded      int64
		maxChars        *int
		wantCode        ErrorCode
		wantContent     string
		wantTruncated   bool
	}{
		{
			name: "gzip bomb", contentType: "text/plain", contentEncoding: "gzip", maxDecoded: 32,
			body: func() []byte {
				var buffer bytes.Buffer
				writer := gzip.NewWriter(&buffer)
				_, _ = writer.Write([]byte(strings.Repeat("a", 512)))
				_ = writer.Close()
				return buffer.Bytes()
			}, wantCode: ErrorOutputLimit,
		},
		{name: "unknown encoding", contentType: "text/plain", contentEncoding: "br", body: func() []byte { return []byte("text") }, wantCode: ErrorUnsupportedEncoding},
		{name: "unknown charset", contentType: "text/plain; charset=made-up", body: func() []byte { return []byte("text") }, wantCode: ErrorUnsupportedEncoding},
		{name: "image", contentType: "image/png", body: func() []byte { return []byte("\x89PNG\r\n\x1a\n") }, wantCode: ErrorUnsupportedMedia},
		{name: "pdf magic", contentType: "text/plain", body: func() []byte { return []byte("%PDF-1.7") }, wantCode: ErrorUnsupportedMedia},
		{name: "unicode truncation", contentType: "text/plain; charset=utf-8", body: func() []byte { return []byte("甲乙丙丁") }, maxChars: intPointer(3), wantContent: "甲乙丙", wantTruncated: true},
	}
	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
				writer.Header().Set("Content-Type", test.contentType)
				if test.contentEncoding != "" {
					writer.Header().Set("Content-Encoding", test.contentEncoding)
				}
				_, _ = writer.Write(test.body())
			}))
			defer server.Close()
			resolver := &fakeDNSResolver{answers: map[string][]netip.Addr{"public.example": {testPublicIP}}}
			dial := &dialRecorder{target: server.Listener.Addr().String()}
			maxDecoded := test.maxDecoded
			if maxDecoded == 0 {
				maxDecoded = defaultFetchDecodedBytes
			}
			service, err := NewFetchService(FetchServiceConfig{
				Resolver: resolver, DialContext: dial.DialContext, MaxWireBytes: 1024, MaxDecodedBytes: maxDecoded, DisableCache: true,
				ProxyFunc: noProxyFunc,
			})
			if err != nil {
				t.Fatal(err)
			}
			output, err := service.Fetch(context.Background(), WebFetchInput{URL: "http://public.example/", MaxChars: test.maxChars})
			if test.wantCode != "" {
				if code, ok := ErrorCodeOf(err); !ok || code != test.wantCode {
					t.Fatalf("error = %v, code = %q, want %q", err, code, test.wantCode)
				}
				return
			}
			if err != nil {
				t.Fatal(err)
			}
			if output.Content != test.wantContent || output.Truncated != test.wantTruncated || output.TruncationReason != "max_chars" {
				t.Fatalf("output = %#v", output)
			}
		})
	}
}

func TestFetchNoStoreDisablesCache(t *testing.T) {
	var calls int
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
		calls++
		writer.Header().Set("Content-Type", "text/plain")
		writer.Header().Set("Cache-Control", "private, no-store")
		_, _ = writer.Write([]byte("works"))
	}))
	defer server.Close()
	resolver := &fakeDNSResolver{answers: map[string][]netip.Addr{"public.example": {testPublicIP}}}
	dial := &dialRecorder{target: server.Listener.Addr().String()}
	service, err := NewFetchService(FetchServiceConfig{Resolver: resolver, DialContext: dial.DialContext, ProxyFunc: noProxyFunc})
	if err != nil {
		t.Fatal(err)
	}
	for range 2 {
		output, err := service.Fetch(context.Background(), WebFetchInput{URL: "http://public.example/"})
		if err != nil || output.Content != "works" || output.FromCache {
			t.Fatalf("output/error = %#v/%v", output, err)
		}
	}
	if calls != 2 {
		t.Fatalf("calls = %d, want 2", calls)
	}
}

func TestFetchFollowsEnvironmentProxy(t *testing.T) {
	var proxyRequests int
	proxy := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		proxyRequests++
		if !request.URL.IsAbs() || request.URL.Host != "public.example" {
			t.Errorf("proxy request URL = %q, want absolute-form URI for public.example", request.URL)
		}
		writer.Header().Set("Content-Type", "text/plain")
		_, _ = writer.Write([]byte("proxied"))
	}))
	defer proxy.Close()
	t.Setenv("HTTP_PROXY", proxy.URL)
	t.Setenv("HTTPS_PROXY", proxy.URL)
	t.Setenv("NO_PROXY", "")
	resolver := &fakeDNSResolver{answers: map[string][]netip.Addr{"public.example": {testPublicIP}}}
	service, err := NewFetchService(FetchServiceConfig{Resolver: resolver, DisableCache: true})
	if err != nil {
		t.Fatal(err)
	}
	output, err := service.Fetch(context.Background(), WebFetchInput{URL: "http://public.example/"})
	if err != nil {
		t.Fatalf("Fetch via environment proxy: %v", err)
	}
	if output.Content != "proxied" || proxyRequests != 1 {
		t.Fatalf("output = %#v, proxy requests = %d", output, proxyRequests)
	}
	if resolver.callCount() != 0 {
		t.Fatalf("DNS calls = %d, want 0 because the proxy resolves", resolver.callCount())
	}
}

func TestFetchFollowsLateHydratedEnvironmentProxy(t *testing.T) {
	t.Setenv("HTTP_PROXY", "")
	t.Setenv("http_proxy", "")
	t.Setenv("HTTPS_PROXY", "")
	t.Setenv("https_proxy", "")
	t.Setenv("ALL_PROXY", "")
	t.Setenv("all_proxy", "")
	t.Setenv("NO_PROXY", "")
	t.Setenv("no_proxy", "")

	resolver := &fakeDNSResolver{answers: map[string][]netip.Addr{"public.example": {testPublicIP}}}
	// Construct the service BEFORE proxy env vars exist (mirrors async hostenv hydration).
	service, err := NewFetchService(FetchServiceConfig{Resolver: resolver, DisableCache: true})
	if err != nil {
		t.Fatal(err)
	}

	var proxyRequests int
	proxy := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		proxyRequests++
		writer.Header().Set("Content-Type", "text/plain")
		_, _ = writer.Write([]byte("late-proxied"))
	}))
	defer proxy.Close()

	t.Setenv("http_proxy", proxy.URL)
	output, err := service.Fetch(context.Background(), WebFetchInput{URL: "http://public.example/"})
	if err != nil {
		t.Fatalf("Fetch after late proxy env hydration: %v", err)
	}
	if output.Content != "late-proxied" || proxyRequests != 1 {
		t.Fatalf("output = %#v, proxyRequests = %d", output, proxyRequests)
	}
}

func TestFetchHTTPSViaProxyIssuesConnect(t *testing.T) {
	connectHost := ""
	proxy := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		if request.Method != http.MethodConnect {
			t.Errorf("method = %q, want CONNECT", request.Method)
		}
		connectHost = request.Host
		writer.WriteHeader(http.StatusBadGateway)
	}))
	defer proxy.Close()
	proxyURL, err := url.Parse(proxy.URL)
	if err != nil {
		t.Fatal(err)
	}
	service, err := NewFetchService(FetchServiceConfig{ProxyFunc: staticProxyFunc(proxyURL), DisableCache: true})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := service.Fetch(context.Background(), WebFetchInput{URL: "https://public.example/"}); err == nil {
		t.Fatal("want tunnel failure from the refusing proxy")
	}
	if connectHost != "public.example:443" {
		t.Fatalf("CONNECT host = %q, want public.example:443", connectHost)
	}
}

func TestFetchProxySendsProxyAuthorizationFromConfig(t *testing.T) {
	proxy := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		if got := request.Header.Get("Proxy-Authorization"); got != "Basic dXNlcjpwYXNz" {
			t.Errorf("Proxy-Authorization = %q", got)
		}
		writer.Header().Set("Content-Type", "text/plain")
		_, _ = writer.Write([]byte("authenticated"))
	}))
	defer proxy.Close()
	proxyURL, err := url.Parse(proxy.URL)
	if err != nil {
		t.Fatal(err)
	}
	proxyURL.User = url.UserPassword("user", "pass")
	service, err := NewFetchService(FetchServiceConfig{ProxyFunc: staticProxyFunc(proxyURL), DisableCache: true})
	if err != nil {
		t.Fatal(err)
	}
	output, err := service.Fetch(context.Background(), WebFetchInput{URL: "http://public.example/"})
	if err != nil || output.Content != "authenticated" {
		t.Fatalf("output/error = %#v/%v", output, err)
	}
}

func TestFetchProxyStillRejectsPrivateLiteral(t *testing.T) {
	proxyURL, err := url.Parse("http://proxy.invalid:8080")
	if err != nil {
		t.Fatal(err)
	}
	dialed := false
	service, err := NewFetchService(FetchServiceConfig{
		DialContext: func(context.Context, string, string) (net.Conn, error) {
			dialed = true
			return nil, errors.New("must not dial")
		},
		ProxyFunc:    staticProxyFunc(proxyURL),
		DisableCache: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	_, err = service.Fetch(context.Background(), WebFetchInput{URL: "http://192.168.1.1/"})
	if code, ok := ErrorCodeOf(err); !ok || code != ErrorPermissionDenied {
		t.Fatalf("error = %v, code = %q", err, code)
	}
	if dialed {
		t.Fatal("private IP literal reached the dialer under a proxy")
	}
}

func TestFetchValidationAndToolSchema(t *testing.T) {
	for _, test := range []struct {
		name string
		url  string
		code ErrorCode
	}{
		{name: "relative", url: "/relative", code: ErrorInvalidArgument},
		{name: "userinfo", url: "http://user:pass@example.com/", code: ErrorInvalidArgument},
		{name: "localhost", url: "http://localhost/", code: ErrorPermissionDenied},
		{name: "local suffix", url: "http://host.local/", code: ErrorPermissionDenied},
		{name: "port", url: "http://example.com:0/", code: ErrorInvalidArgument},
		{name: "scheme", url: "file:///tmp/x", code: ErrorInvalidArgument},
		{name: "control", url: "http://example.com/\nnext", code: ErrorInvalidArgument},
	} {
		t.Run(test.name, func(t *testing.T) {
			_, err := validateFetchURL(test.url)
			if code, ok := ErrorCodeOf(err); !ok || code != test.code {
				t.Fatalf("error = %v, code = %q", err, code)
			}
		})
	}
	_, err := validateFetchInput(WebFetchInput{URL: "https://example.com", ExtractMode: "html"})
	if code, ok := ErrorCodeOf(err); !ok || code != ErrorInvalidArgument {
		t.Fatalf("mode error = %v", err)
	}
	_, err = validateFetchInput(WebFetchInput{URL: "https://example.com", MaxChars: intPointer(0)})
	if code, ok := ErrorCodeOf(err); !ok || code != ErrorInvalidArgument {
		t.Fatalf("max_chars error = %v", err)
	}

	fetchTool, err := NewFetchTool()
	if err != nil {
		t.Fatal(err)
	}
	if fetchTool.Name() != "web_fetch" {
		t.Fatalf("tool name = %q", fetchTool.Name())
	}
	declarer, ok := fetchTool.(interface {
		Declaration() *genai.FunctionDeclaration
	})
	if !ok {
		t.Fatal("tool does not expose declaration")
	}
	schema, err := json.Marshal(declarer.Declaration().ParametersJsonSchema)
	if err != nil {
		t.Fatal(err)
	}
	for _, forbidden := range []string{"method", "header", "cookie", "authorization", "proxy", "body"} {
		if strings.Contains(strings.ToLower(string(schema)), `"`+forbidden+`"`) {
			t.Errorf("schema contains forbidden property %q: %s", forbidden, schema)
		}
	}
}

func FuzzValidateFetchURL(f *testing.F) {
	f.Add("https://example.com/path?q=1")
	f.Add("http://127.0.0.1/")
	f.Add("file:///etc/passwd")
	f.Fuzz(func(t *testing.T, value string) {
		_, _ = validateFetchURL(value)
	})
}

func FuzzMetaRefresh(f *testing.F) {
	f.Add("0; url=https://example.com/")
	f.Add("5; URL='/later'")
	f.Add("garbage")
	f.Fuzz(func(t *testing.T, value string) {
		_, _ = parseMetaRefresh(value)
	})
}

func TestFetchPublicPortPaginationAndRefresh(t *testing.T) {
	var version atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "text/plain; charset=utf-8")
		if version.Load() == 0 {
			_, _ = fmt.Fprint(w, "甲乙丙丁戊")
		} else {
			_, _ = fmt.Fprint(w, "一二三四五")
		}
	}))
	defer server.Close()
	dial := &dialRecorder{target: server.Listener.Addr().String()}
	service, err := NewFetchService(FetchServiceConfig{Resolver: &fakeDNSResolver{answers: map[string][]netip.Addr{"public.example": {testPublicIP}}}, DialContext: dial.DialContext, ProxyFunc: noProxyFunc})
	if err != nil {
		t.Fatal(err)
	}
	input := WebFetchInput{URL: "http://public.example:9443/", MaxChars: intPointer(2)}
	first, err := service.Fetch(context.Background(), input)
	if err != nil || first.Content != "甲乙" || first.TotalChars != 5 || first.NextOffset == nil || *first.NextOffset != 2 {
		t.Fatalf("first = %+v, %v", first, err)
	}
	input.Offset = *first.NextOffset
	second, err := service.Fetch(context.Background(), input)
	if err != nil || second.Content != "丙丁" || second.Offset != 2 {
		t.Fatalf("second = %+v, %v", second, err)
	}
	version.Store(1)
	cached, err := service.Fetch(context.Background(), input)
	if err != nil || !cached.FromCache || cached.Content != "丙丁" {
		t.Fatalf("cached = %+v, %v", cached, err)
	}
	input.Offset = 0
	input.Refresh = true
	fresh, err := service.Fetch(context.Background(), input)
	if err != nil || fresh.FromCache || fresh.Content != "一二" {
		t.Fatalf("fresh = %+v, %v", fresh, err)
	}
	input.Refresh = false
	input.Offset = 2
	fresh, err = service.Fetch(context.Background(), input)
	if err != nil || fresh.FromCache || fresh.Content != "三四" {
		t.Fatalf("invalidated page = %+v, %v", fresh, err)
	}
	input.Offset = 4
	last, err := service.Fetch(context.Background(), input)
	if err != nil || last.Content != "五" || last.Truncated || last.NextOffset != nil {
		t.Fatalf("last = %+v, %v", last, err)
	}
	input.Offset = 5
	end, err := service.Fetch(context.Background(), input)
	if err != nil || end.Content != "" || end.Truncated {
		t.Fatalf("end = %+v, %v", end, err)
	}
	for _, offset := range []int{-1, 6} {
		input.Offset = offset
		_, err := service.Fetch(context.Background(), input)
		if code, _ := ErrorCodeOf(err); code != ErrorInvalidArgument {
			t.Fatalf("offset %d: %v", offset, err)
		}
	}
	for _, address := range dial.all() {
		if address != net.JoinHostPort(testPublicIP.String(), "9443") {
			t.Fatalf("unpinned address %s", address)
		}
	}
}

func TestFetchExpandedBudgetRedirectsAndMedia(t *testing.T) {
	for _, media := range []string{"text/csv", "text/tab-separated-values", "application/ld+json", "application/rss+xml"} {
		t.Run(media, func(t *testing.T) {
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				hop, _ := strconv.Atoi(strings.TrimPrefix(r.URL.Path, "/"))
				if hop < 10 {
					http.Redirect(w, r, fmt.Sprintf("/%d", hop+1), http.StatusFound)
					return
				}
				w.Header().Set("Content-Type", media+"; charset=utf-8")
				_, _ = fmt.Fprint(w, strings.Repeat("x", 3<<20))
			}))
			defer server.Close()
			dial := &dialRecorder{target: server.Listener.Addr().String()}
			service, err := NewFetchService(FetchServiceConfig{Resolver: &fakeDNSResolver{answers: map[string][]netip.Addr{"public.example": {testPublicIP}}}, DialContext: dial.DialContext, ProxyFunc: noProxyFunc})
			if err != nil {
				t.Fatal(err)
			}
			result, err := service.Fetch(context.Background(), WebFetchInput{URL: "http://public.example/0", MaxChars: intPointer(10)})
			if err != nil || result.Content != "xxxxxxxxxx" || len(result.Redirects) != 10 || result.TotalChars != 3<<20 {
				t.Fatalf("result = %+v, %v", result, err)
			}
			service.maxRedirects = 9
			_, err = service.Fetch(context.Background(), WebFetchInput{URL: "http://public.example/0", Refresh: true})
			if code, _ := ErrorCodeOf(err); code != ErrorRedirect {
				t.Fatalf("redirect error = %v", err)
			}
		})
	}
}

func TestFetchCacheFreshness(t *testing.T) {
	for _, test := range []struct {
		control, age string
		want         time.Duration
	}{
		{"", "", 15 * time.Minute}, {"no-cache", "", 0}, {"no-store", "", 0}, {"private", "", 0},
		{"max-age=60", "", time.Minute}, {"max-age=60", "20", 40 * time.Second},
		{"max-age=60", "60", 0}, {"max-age=0", "", 0}, {"max-age=invalid", "", 0},
		{"max-age=9223372036854775807", "", 15 * time.Minute},
	} {
		t.Run(test.control+test.age, func(t *testing.T) {
			header := http.Header{"Cache-Control": {test.control}, "Age": {test.age}}
			if got := fetchCacheTTL(header, 15*time.Minute); got != test.want {
				t.Fatalf("ttl = %v, want %v", got, test.want)
			}
		})
	}
	now := time.Now()
	cache := newFetchCache(2, 15*time.Minute, func() time.Time { return now })
	cache.put("page", WebFetchOutput{Content: "fresh", NextOffset: intPointer(2)}, time.Minute)
	result, ok := cache.get("page")
	if !ok {
		t.Fatal("cache miss")
	}
	*result.NextOffset = 99
	result, _ = cache.get("page")
	if *result.NextOffset != 2 {
		t.Fatal("cache shares mutable next_offset")
	}
	now = now.Add(time.Minute)
	if _, ok := cache.get("page"); ok {
		t.Fatal("expired page was returned")
	}
}
