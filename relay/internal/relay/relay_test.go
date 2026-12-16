package relay

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"io"
	"log/slog"
	"net"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/coder/websocket"
	"github.com/hashicorp/yamux"
)

const (
	testInstance = "home-pc"
	testSecret   = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
	otherID      = "laptop"
	otherSecret  = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210"
)

type syncBuffer struct {
	mu  sync.Mutex
	buf bytes.Buffer
}

func (b *syncBuffer) Write(p []byte) (int, error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.buf.Write(p)
}

func (b *syncBuffer) String() string {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.buf.String()
}

func newTestRelay(t *testing.T, mutate func(*Config)) (*Relay, *httptest.Server, *syncBuffer) {
	t.Helper()
	logs := &syncBuffer{}
	cfg := Config{
		Instances: map[string]string{
			testInstance: testSecret,
			otherID:      otherSecret,
		},
		Logger: slog.New(slog.NewJSONHandler(logs, nil)),
	}
	if mutate != nil {
		mutate(&cfg)
	}
	ctx, cancel := context.WithCancel(context.Background())
	t.Cleanup(cancel)
	r, err := New(ctx, cfg)
	if err != nil {
		t.Fatal(err)
	}
	ts := httptest.NewServer(r.Handler())
	t.Cleanup(func() {
		ts.Close()
		shutCtx, shutCancel := context.WithTimeout(context.Background(), 3*time.Second)
		defer shutCancel()
		r.Shutdown(shutCtx)
	})
	return r, ts, logs
}

// testTunnel simulates a daemon instance connecting outbound to the relay.
type testTunnel struct {
	ws     *websocket.Conn
	sess   *yamux.Session
	server *http.Server
	cancel context.CancelFunc
	done   chan struct{}
}

func dialTestTunnel(t *testing.T, ts *httptest.Server, id, secret string, handler http.Handler) *testTunnel {
	t.Helper()
	ctx, cancel := context.WithCancel(context.Background())
	wsURL := "ws" + strings.TrimPrefix(ts.URL, "http") + tunnelConnectPath
	header := http.Header{}
	header.Set("Authorization", "Bearer "+secret)
	header.Set("X-Tuka-Instance-ID", id)
	ws, resp, err := websocket.Dial(ctx, wsURL, &websocket.DialOptions{HTTPHeader: header})
	if err != nil {
		cancel()
		if resp != nil {
			t.Fatalf("dial tunnel: %v (status %d)", err, resp.StatusCode)
		}
		t.Fatalf("dial tunnel: %v", err)
	}
	nc := websocket.NetConn(ctx, ws, websocket.MessageBinary)
	ws.SetReadLimit(1 << 20)
	ycfg := yamux.DefaultConfig()
	ycfg.LogOutput = io.Discard
	ycfg.KeepAliveInterval = 50 * time.Millisecond
	ymx, err := yamux.Server(nc, ycfg)
	if err != nil {
		cancel()
		t.Fatalf("yamux server: %v", err)
	}
	if handler == nil {
		handler = http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"ok":true}`))
		})
	}
	srv := &http.Server{
		Handler:           handler,
		ReadHeaderTimeout: 5 * time.Second,
		BaseContext:       func(net.Listener) context.Context { return ctx },
	}
	done := make(chan struct{})
	go func() {
		_ = srv.Serve(ymx)
		close(done)
	}()
	tun := &testTunnel{ws: ws, sess: ymx, server: srv, cancel: cancel, done: done}
	t.Cleanup(func() { tun.Close() })
	return tun
}

func (t *testTunnel) Close() {
	t.cancel()
	_ = t.ws.Close(websocket.StatusNormalClosure, "")
	_ = t.sess.Close()
	_ = t.server.Close()
	select {
	case <-t.done:
	case <-time.After(2 * time.Second):
	}
}

func waitForStatus(t *testing.T, fn func() bool, msg string) {
	t.Helper()
	deadline := time.Now().Add(3 * time.Second)
	for time.Now().Before(deadline) {
		if fn() {
			return
		}
		time.Sleep(10 * time.Millisecond)
	}
	t.Fatal(msg)
}

func TestParseInstancesAndConfig(t *testing.T) {
	if _, err := ParseInstances(""); err == nil {
		t.Fatal("expected empty instances to fail")
	}
	if _, err := ParseInstances("home-pc=short"); err == nil {
		t.Fatal("expected invalid secret to fail")
	}
	if _, err := ParseInstances("api=" + testSecret); err == nil {
		t.Fatal("expected reserved id to fail")
	}
	if _, err := ParseInstances("healthz=" + testSecret); err == nil {
		t.Fatal("expected reserved id to fail")
	}
	if _, err := ParseInstances("a=" + testSecret + ",b=" + testSecret); err == nil {
		t.Fatal("expected duplicate secret to fail")
	}
	instances, err := ParseInstances("home-pc=" + testSecret + ", laptop=" + otherSecret)
	if err != nil {
		t.Fatal(err)
	}
	if len(instances) != 2 {
		t.Fatalf("unexpected instances: %v", instances)
	}
	getenv := func(key string) string {
		if key == "TUKA_RELAY_INSTANCES" {
			return "home-pc=" + testSecret
		}
		return ""
	}
	cfg, err := ConfigFromEnv(getenv, nil)
	if err != nil {
		t.Fatalf("valid env config rejected: %v", err)
	}
	if len(cfg.Instances) != 1 || cfg.Instances["home-pc"] != testSecret {
		t.Fatalf("unexpected env config: %+v", cfg)
	}
}

func TestHealthzAndRelayErrors(t *testing.T) {
	_, ts, _ := newTestRelay(t, nil)
	resp, err := http.Get(ts.URL + relayHealthPath)
	if err != nil {
		t.Fatal(err)
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("health status=%d", resp.StatusCode)
	}
	resp2, err := http.Post(ts.URL+relayHealthPath, "text/plain", nil)
	if err != nil {
		t.Fatal(err)
	}
	defer resp2.Body.Close()
	if resp2.StatusCode != http.StatusMethodNotAllowed {
		t.Fatalf("health post status=%d", resp2.StatusCode)
	}
	// Unknown instance and unprefixed paths return 404.
	for _, path := range []string{"/unknown", "/healthz", "/api/chat/capabilities", "/i/", "/i/unknown/healthz", "/i/home-pc", "/api/other"} {
		resp, err := http.Get(ts.URL + path)
		if err != nil {
			t.Fatal(err)
		}
		_ = resp.Body.Close()
		if resp.StatusCode != http.StatusNotFound {
			t.Fatalf("path %s status=%d want 404", path, resp.StatusCode)
		}
	}
	// Registered but offline instance returns 503.
	resp3, err := http.Get(ts.URL + "/i/home-pc/healthz")
	if err != nil {
		t.Fatal(err)
	}
	_ = resp3.Body.Close()
	if resp3.StatusCode != http.StatusServiceUnavailable {
		t.Fatalf("offline status=%d want 503", resp3.StatusCode)
	}
}

func TestRootBusinessRoutesAlwaysReturn404(t *testing.T) {
	_, ts, _ := newTestRelay(t, nil)
	dialTestTunnel(t, ts, testInstance, testSecret, nil)
	for _, path := range []string{"/healthz", "/api/chat/capabilities", "/api/chat/events"} {
		resp, err := http.Get(ts.URL + path)
		if err != nil {
			t.Fatal(err)
		}
		_ = resp.Body.Close()
		if resp.StatusCode != http.StatusNotFound {
			t.Fatalf("unprefixed %s status=%d want 404", path, resp.StatusCode)
		}
	}
	resp2, err := http.Get(ts.URL + "/i/home-pc/healthz")
	if err != nil {
		t.Fatal(err)
	}
	_ = resp2.Body.Close()
	if resp2.StatusCode != http.StatusOK {
		t.Fatalf("prefixed status=%d want 200", resp2.StatusCode)
	}
}

func TestHandshakeAuthAndRateLimit(t *testing.T) {
	_, ts, _ := newTestRelay(t, func(c *Config) {
		c.RateGlobalPerMinute = 100
		c.RateInstancePerMinute = 1
	})
	wsURL := "ws" + strings.TrimPrefix(ts.URL, "http") + tunnelConnectPath
	attempt := func(id, secret string) int {
		ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
		defer cancel()
		header := http.Header{}
		if id != "" {
			header.Set("X-Tuka-Instance-ID", id)
		}
		if secret != "" {
			header.Set("Authorization", "Bearer "+secret)
		}
		ws, resp, err := websocket.Dial(ctx, wsURL, &websocket.DialOptions{HTTPHeader: header})
		if ws != nil {
			_ = ws.Close(websocket.StatusNormalClosure, "")
		}
		if err != nil {
			if resp != nil {
				return resp.StatusCode
			}
			return -1
		}
		return resp.StatusCode
	}
	if code := attempt("missing", testSecret); code != http.StatusUnauthorized {
		t.Fatalf("unknown id status=%d want 401", code)
	}
	if code := attempt(testInstance, otherSecret); code != http.StatusUnauthorized {
		t.Fatalf("wrong secret status=%d want 401", code)
	}
	// The previous wrong-secret attempt consumed the per-instance budget.
	if code := attempt(testInstance, testSecret); code != http.StatusTooManyRequests {
		t.Fatalf("rate limited status=%d want 429", code)
	}
}

func TestTunnelMessageLimit(t *testing.T) {
	r, ts, _ := newTestRelay(t, nil)
	tun := dialTestTunnel(t, ts, testInstance, testSecret, nil)
	inst := r.instances[testInstance]
	waitForStatus(t, func() bool { return inst.currentSession() != nil }, "tunnel offline")
	// Bundle valid yamux ping ACKs into a single oversized WebSocket message.
	ack := []byte{0, 2, 0, 2, 0, 0, 0, 0, 0, 0, 0, 1}
	msg := bytes.Repeat(ack, (1<<20)/len(ack)+1)
	if err := tun.ws.Write(t.Context(), websocket.MessageBinary, msg); err != nil {
		t.Fatal(err)
	}
	waitForStatus(t, func() bool { return inst.currentSession() == nil }, "relay accepted a WebSocket message larger than 1 MiB")
}

func TestRoutingPrefixQueryHeadersAndEscapedPath(t *testing.T) {
	type captured struct {
		method  string
		host    string
		path    string
		rawPath string
		query   string
		auth    string
		origin  string
		lastID  string
		ifNone  string
	}
	got := make(chan captured, 8)
	upstream := http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
		got <- captured{
			method:  req.Method,
			host:    req.Host,
			path:    req.URL.Path,
			rawPath: req.URL.EscapedPath(),
			query:   req.URL.RawQuery,
			auth:    req.Header.Get("Authorization"),
			origin:  req.Header.Get("Origin"),
			lastID:  req.Header.Get("Last-Event-ID"),
			ifNone:  req.Header.Get("If-None-Match"),
		}
		w.Header().Set("ETag", `"etag-1"`)
		w.Header().Set("Content-Type", "application/json")
		w.Header().Set("Content-Disposition", `attachment; filename="a b.txt"`)
		w.Header().Set("Access-Control-Allow-Origin", req.Header.Get("Origin"))
		w.WriteHeader(http.StatusOK)
		_, _ = w.Write([]byte(`{"ok":true}`))
	})
	_, ts, _ := newTestRelay(t, nil)
	dialTestTunnel(t, ts, testInstance, testSecret, upstream)
	// wait until relay registered session via health check retry
	waitForStatus(t, func() bool {
		resp, err := http.Get(ts.URL + "/i/" + testInstance + "/healthz")
		if err != nil {
			return false
		}
		_ = resp.Body.Close()
		return resp.StatusCode == http.StatusOK
	}, "tunnel never came online")
	// drain health request
	<-got
	managed, _ := http.NewRequest(http.MethodGet, ts.URL+"/i/"+testInstance+"/api/chat/capabilities", nil)
	managed.Header.Set("Authorization", "Tuka-Instance test")
	res, e := http.DefaultClient.Do(managed)
	if e != nil {
		t.Fatal(e)
	}
	res.Body.Close()
	if (<-got).auth != "Tuka-Instance test" {
		t.Fatal("lost management header")
	}

	rawQuery := "x=1;y=2&token=abc&repeat=1&repeat=2&enc=%2F%20"
	req, _ := http.NewRequest(http.MethodGet, ts.URL+"/i/"+testInstance+"/api/chat/capabilities?"+rawQuery, nil)
	req.Header.Set("Authorization", "Bearer business-token")
	req.Header.Set("Origin", "https://web.example.com")
	req.Header.Set("Last-Event-ID", "evt-9")
	req.Header.Set("If-None-Match", `"etag-0"`)
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("status=%d", resp.StatusCode)
	}
	if resp.Header.Get("ETag") != `"etag-1"` || resp.Header.Get("Content-Disposition") != `attachment; filename="a b.txt"` {
		t.Fatalf("response headers not preserved: %v", resp.Header)
	}
	if resp.Header.Get("Access-Control-Allow-Origin") != "https://web.example.com" {
		t.Fatalf("CORS header not preserved: %v", resp.Header)
	}
	c := <-got
	reqHost := strings.TrimPrefix(ts.URL, "http://")
	if c.method != http.MethodGet || c.path != "/api/chat/capabilities" || c.query != rawQuery {
		t.Fatalf("unexpected upstream request: %+v", c)
	}
	if c.host != reqHost {
		t.Fatalf("host=%q want %q", c.host, reqHost)
	}
	if c.auth != "Bearer business-token" || c.origin != "https://web.example.com" || c.lastID != "evt-9" || c.ifNone != `"etag-0"` {
		t.Fatalf("headers not preserved: %+v", c)
	}

	// Escaped paths are preserved after stripping the instance prefix.
	req2, _ := http.NewRequest(http.MethodGet, ts.URL+"/i/"+testInstance+"/api/chat/media/file%20name.png?ticket=media-ticket", nil)
	resp2, err := http.DefaultClient.Do(req2)
	if err != nil {
		t.Fatal(err)
	}
	_ = resp2.Body.Close()
	c2 := <-got
	if c2.path != "/api/chat/media/file name.png" || c2.rawPath != "/api/chat/media/file%20name.png" || c2.query != "ticket=media-ticket" {
		t.Fatalf("escaped path not preserved: %+v", c2)
	}

	// OPTIONS preflight is forwarded over the /i/<instance> route.
	req3, _ := http.NewRequest(http.MethodOptions, ts.URL+"/i/"+testInstance+"/api/chat/run_sse", nil)
	req3.Header.Set("Origin", "https://web.example.com")
	resp3, err := http.DefaultClient.Do(req3)
	if err != nil {
		t.Fatal(err)
	}
	_ = resp3.Body.Close()
	c3 := <-got
	if c3.method != http.MethodOptions || c3.path != "/api/chat/run_sse" {
		t.Fatalf("preflight not forwarded: %+v", c3)
	}

	// Prefix route preserves escaped paths after stripping the instance prefix.
	req4, _ := http.NewRequest(http.MethodGet, ts.URL+"/i/"+testInstance+"/api/chat/media/abc%20def?ticket=t", nil)
	resp4, err := http.DefaultClient.Do(req4)
	if err != nil {
		t.Fatal(err)
	}
	_ = resp4.Body.Close()
	c4 := <-got
	if c4.path != "/api/chat/media/abc def" || c4.rawPath != "/api/chat/media/abc%20def" {
		t.Fatalf("prefixed escaped path not preserved: %+v", c4)
	}

	// Only business routes may reach upstream, with or without a prefix.
	for _, path := range []string{
		"/i/" + testInstance + "/",
		"/i/" + testInstance + "/other",
		"/i/" + testInstance + "/api/chatty",
		"/i/" + testInstance + relayHealthPath,
		"/i/" + testInstance + tunnelConnectPath,
		"/i/" + testInstance + "/i/" + otherID + "/healthz",
		"/i/" + testInstance + "//api/chat/capabilities",
		"/i/" + testInstance + "/api/chat/../healthz",
		"/i/" + testInstance + "/api%2Fchat/capabilities",
		"/api/chat/../healthz",
		"/api/chat//capabilities",
	} {
		resp, err := http.Get(ts.URL + path)
		if err != nil {
			t.Fatal(err)
		}
		_ = resp.Body.Close()
		if resp.StatusCode != http.StatusNotFound {
			t.Fatalf("invalid route %s status=%d want 404", path, resp.StatusCode)
		}
	}
	select {
	case extra := <-got:
		t.Fatalf("invalid route reached upstream: %+v", extra)
	default:
	}
}

func TestSSEFlushAndClientCancelRelease(t *testing.T) {
	firstChunkSeen := make(chan struct{})
	releaseSecond := make(chan struct{})
	upstreamCanceled := make(chan struct{}, 4)
	upstream := http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
		if req.URL.Path == "/api/chat/events" {
			w.Header().Set("Content-Type", "text/event-stream")
			w.WriteHeader(http.StatusOK)
			flusher := w.(http.Flusher)
			_, _ = w.Write([]byte("data: one\n\n"))
			flusher.Flush()
			close(firstChunkSeen)
			select {
			case <-releaseSecond:
			case <-req.Context().Done():
				upstreamCanceled <- struct{}{}
				return
			}
			_, _ = w.Write([]byte("data: two\n\n"))
			flusher.Flush()
			<-req.Context().Done()
			upstreamCanceled <- struct{}{}
			return
		}
		w.WriteHeader(http.StatusOK)
	})
	_, ts, _ := newTestRelay(t, func(c *Config) {
		c.MaxStreamsPerInstance = 1
		c.UploadTimeout = 100 * time.Millisecond
	})
	dialTestTunnel(t, ts, testInstance, testSecret, upstream)
	waitForStatus(t, func() bool {
		resp, err := http.Get(ts.URL + "/i/" + testInstance + "/healthz")
		if err != nil {
			return false
		}
		_ = resp.Body.Close()
		return resp.StatusCode == http.StatusOK
	}, "tunnel offline")

	ctx, cancel := context.WithCancel(context.Background())
	req, _ := http.NewRequestWithContext(ctx, http.MethodGet, ts.URL+"/i/"+testInstance+"/api/chat/events", nil)
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	if resp.Header.Get("Content-Type") != "text/event-stream" {
		t.Fatalf("unexpected content-type %q", resp.Header.Get("Content-Type"))
	}
	reader := bufio.NewReader(resp.Body)
	readEvent := func() chan string {
		ch := make(chan string, 1)
		go func() {
			for {
				line, err := reader.ReadString('\n')
				if err != nil {
					ch <- line
					return
				}
				if strings.TrimSpace(line) == "" {
					continue
				}
				ch <- line
				return
			}
		}()
		return ch
	}
	lineCh := readEvent()
	select {
	case line := <-lineCh:
		if line != "data: one\n" {
			t.Fatalf("first event=%q", line)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("SSE first chunk was not flushed promptly")
	}
	// Keep the bodyless SSE stream idle longer than UploadTimeout to ensure
	// upload deadlines are not installed on GET/SSE requests.
	time.Sleep(250 * time.Millisecond)
	close(releaseSecond)
	lineCh2 := readEvent()
	select {
	case line := <-lineCh2:
		if line != "data: two\n" {
			t.Fatalf("second event=%q", line)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("SSE subsequent event was not flushed promptly")
	}
	cancel()
	_ = resp.Body.Close()
	select {
	case <-upstreamCanceled:
	case <-time.After(2 * time.Second):
		t.Fatal("upstream did not observe client cancellation")
	}
	// Concurrency slot must be released after cancellation.
	waitForStatus(t, func() bool {
		resp, err := http.Get(ts.URL + "/i/" + testInstance + "/healthz")
		if err != nil {
			return false
		}
		_ = resp.Body.Close()
		return resp.StatusCode == http.StatusOK
	}, "concurrency slot not released after SSE cancel")
}

func TestStreamingAndChunkedUploadsWithLimit(t *testing.T) {
	part1 := make(chan struct{})
	upstream := http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
		if req.URL.Path == "/api/chat/media" {
			buf := make([]byte, 4)
			n, err := io.ReadFull(req.Body, buf)
			if err != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			close(part1)
			rest, _ := io.ReadAll(req.Body)
			_, _ = w.Write(append(buf[:n], rest...))
			return
		}
		w.WriteHeader(http.StatusOK)
	})
	_, ts, _ := newTestRelay(t, func(c *Config) {
		c.MaxBodyBytes = 16
	})
	dialTestTunnel(t, ts, testInstance, testSecret, upstream)
	waitForStatus(t, func() bool {
		resp, err := http.Get(ts.URL + "/i/" + testInstance + "/healthz")
		if err != nil {
			return false
		}
		_ = resp.Body.Close()
		return resp.StatusCode == http.StatusOK
	}, "tunnel offline")

	pr, pw := io.Pipe()
	req, _ := http.NewRequest(http.MethodPost, ts.URL+"/i/"+testInstance+"/api/chat/media", pr)
	req.ContentLength = -1
	respCh := make(chan *http.Response, 1)
	errCh := make(chan error, 1)
	go func() {
		resp, err := http.DefaultClient.Do(req)
		if err != nil {
			errCh <- err
			return
		}
		respCh <- resp
	}()
	if _, err := pw.Write([]byte("abcd")); err != nil {
		t.Fatal(err)
	}
	select {
	case <-part1:
	case <-time.After(2 * time.Second):
		t.Fatal("upload was buffered instead of streamed")
	}
	if _, err := pw.Write([]byte("efgh")); err != nil {
		t.Fatal(err)
	}
	_ = pw.Close()
	select {
	case resp := <-respCh:
		defer resp.Body.Close()
		body, _ := io.ReadAll(resp.Body)
		if resp.StatusCode != http.StatusOK || string(body) != "abcdefgh" {
			t.Fatalf("echo status=%d body=%q", resp.StatusCode, body)
		}
	case err := <-errCh:
		t.Fatal(err)
	case <-time.After(3 * time.Second):
		t.Fatal("upload timed out")
	}

	// Known-length body over limit returns 413 without forwarding.
	req2, _ := http.NewRequest(http.MethodPost, ts.URL+"/i/"+testInstance+"/api/chat/media", strings.NewReader(strings.Repeat("x", 17)))
	resp2, err := http.DefaultClient.Do(req2)
	if err != nil {
		t.Fatal(err)
	}
	_ = resp2.Body.Close()
	if resp2.StatusCode != http.StatusRequestEntityTooLarge {
		t.Fatalf("known length limit status=%d want 413", resp2.StatusCode)
	}

	// Chunked body over limit returns 413.
	pr2, pw2 := io.Pipe()
	req3, _ := http.NewRequest(http.MethodPost, ts.URL+"/i/"+testInstance+"/api/chat/media", pr2)
	req3.ContentLength = -1
	go func() {
		_, _ = pw2.Write([]byte(strings.Repeat("y", 17)))
		_ = pw2.Close()
	}()
	resp3, err := http.DefaultClient.Do(req3)
	if err != nil {
		t.Fatal(err)
	}
	_ = resp3.Body.Close()
	if resp3.StatusCode != http.StatusRequestEntityTooLarge {
		t.Fatalf("chunked limit status=%d want 413", resp3.StatusCode)
	}
}

func TestTimeoutStatusAndConcurrencyLimits(t *testing.T) {
	entered := make(chan string, 4)
	release := make(chan struct{})
	upstream := http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
		if strings.HasPrefix(req.URL.Path, "/api/chat/slow") {
			time.Sleep(300 * time.Millisecond)
			w.WriteHeader(http.StatusOK)
			return
		}
		if strings.HasPrefix(req.URL.Path, "/api/chat/hang") {
			entered <- req.URL.Path
			select {
			case <-release:
			case <-req.Context().Done():
			}
			w.WriteHeader(http.StatusOK)
			return
		}
		w.WriteHeader(http.StatusOK)
	})
	_, ts, _ := newTestRelay(t, func(c *Config) {
		c.ResponseHeaderTimeout = 60 * time.Millisecond
		c.MaxStreamsPerInstance = 1
		c.MaxGlobalStreams = 2
	})
	dialTestTunnel(t, ts, testInstance, testSecret, upstream)
	dialTestTunnel(t, ts, otherID, otherSecret, upstream)
	waitForStatus(t, func() bool {
		for _, id := range []string{testInstance, otherID} {
			resp, err := http.Get(ts.URL + "/i/" + id + "/healthz")
			if err != nil || resp.StatusCode != http.StatusOK {
				if resp != nil {
					_ = resp.Body.Close()
				}
				return false
			}
			_ = resp.Body.Close()
		}
		return true
	}, "tunnels offline")

	resp, err := http.Get(ts.URL + "/i/" + testInstance + "/api/chat/slow")
	if err != nil {
		t.Fatal(err)
	}
	_ = resp.Body.Close()
	if resp.StatusCode != http.StatusGatewayTimeout {
		t.Fatalf("slow header status=%d want 504", resp.StatusCode)
	}

	// Hold one request on each instance to fill global capacity.
	hang := func(path string) (*http.Client, *http.Request) {
		req, _ := http.NewRequest(http.MethodGet, ts.URL+path, nil)
		return http.DefaultClient, req
	}
	c1, r1 := hang("/i/" + testInstance + "/api/chat/hang1")
	go func() {
		resp, _ := c1.Do(r1)
		if resp != nil {
			_ = resp.Body.Close()
		}
	}()
	select {
	case <-entered:
	case <-time.After(2 * time.Second):
		t.Fatal("first hang request not forwarded")
	}
	// Per-instance limit reached on same instance.
	respSame, err := http.Get(ts.URL + "/i/" + testInstance + "/healthz")
	if err != nil {
		t.Fatal(err)
	}
	_ = respSame.Body.Close()
	if respSame.StatusCode != http.StatusServiceUnavailable {
		t.Fatalf("per-instance limit status=%d want 503", respSame.StatusCode)
	}
	c2, r2 := hang("/i/" + otherID + "/api/chat/hang2")
	go func() {
		resp, _ := c2.Do(r2)
		if resp != nil {
			_ = resp.Body.Close()
		}
	}()
	select {
	case <-entered:
	case <-time.After(2 * time.Second):
		t.Fatal("second hang request not forwarded")
	}
	// Global capacity reached now; even an instance with free per-instance
	// capacity (testInstance has 1 busy of 1) -- create third via same? both full.
	// Release first and second, then ensure capacity recovers.
	close(release)
	waitForStatus(t, func() bool {
		resp, err := http.Get(ts.URL + "/i/" + testInstance + "/healthz")
		if err != nil {
			return false
		}
		_ = resp.Body.Close()
		return resp.StatusCode == http.StatusOK
	}, "capacity not released")
}

func TestSessionReplacementAndCleanup(t *testing.T) {
	var hits atomic.Int32
	upstream := http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
		hits.Add(1)
		w.WriteHeader(http.StatusOK)
	})
	_, ts, _ := newTestRelay(t, nil)
	first := dialTestTunnel(t, ts, testInstance, testSecret, upstream)
	waitForStatus(t, func() bool {
		resp, err := http.Get(ts.URL + "/i/" + testInstance + "/healthz")
		if err != nil {
			return false
		}
		_ = resp.Body.Close()
		return resp.StatusCode == http.StatusOK
	}, "first tunnel offline")

	second := dialTestTunnel(t, ts, testInstance, testSecret, upstream)
	select {
	case <-first.sess.CloseChan():
	case <-time.After(2 * time.Second):
		t.Fatal("replaced session was not closed")
	}
	// Wait until new session is registered and old cleanup ran.
	waitForStatus(t, func() bool {
		resp, err := http.Get(ts.URL + "/i/" + testInstance + "/healthz")
		if err != nil {
			return false
		}
		_ = resp.Body.Close()
		return resp.StatusCode == http.StatusOK && hits.Load() > 1
	}, "replacement session not serving")
	_ = second
	// After replacement, requests still succeed.
	resp, err := http.Get(ts.URL + "/i/" + testInstance + "/healthz")
	if err != nil {
		t.Fatal(err)
	}
	_ = resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("status=%d after replacement", resp.StatusCode)
	}
}

func TestLogRedactionAndShutdownClosesSessions(t *testing.T) {
	logs := &syncBuffer{}
	cfg := Config{
		Instances: map[string]string{testInstance: testSecret},
		Logger:    slog.New(slog.NewJSONHandler(logs, nil)),
	}
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	r, err := New(ctx, cfg)
	if err != nil {
		t.Fatal(err)
	}
	ts := httptest.NewServer(r.Handler())
	defer ts.Close()
	tun := dialTestTunnel(t, ts, testInstance, testSecret, nil)
	waitForStatus(t, func() bool {
		resp, err := http.Get(ts.URL + "/i/" + testInstance + "/healthz")
		if err != nil {
			return false
		}
		_ = resp.Body.Close()
		return resp.StatusCode == http.StatusOK
	}, "tunnel offline")

	req, _ := http.NewRequest(http.MethodGet, ts.URL+"/i/"+testInstance+"/api/chat/media/1?token=query-secret-token&ticket=query-ticket", nil)
	req.Header.Set("Authorization", "Bearer business-bearer-token")
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	_ = resp.Body.Close()

	shutCtx, shutCancel := context.WithTimeout(context.Background(), 3*time.Second)
	defer shutCancel()
	r.Shutdown(shutCtx)
	select {
	case <-tun.sess.CloseChan():
	case <-time.After(2 * time.Second):
		t.Fatal("shutdown did not close tunnel session")
	}
	text := logs.String()
	for _, forbidden := range []string{testSecret, "query-secret-token", "query-ticket", "business-bearer-token"} {
		if strings.Contains(text, forbidden) {
			t.Fatalf("logs leaked sensitive value %q: %s", forbidden, text)
		}
	}
	if strings.Contains(text, "?") {
		t.Fatalf("logs included query string: %s", text)
	}
	foundMediaLog := false
	for _, raw := range strings.Split(strings.TrimSpace(text), "\n") {
		if !strings.Contains(raw, "relay request") {
			continue
		}
		var line map[string]any
		if err := json.Unmarshal([]byte(raw), &line); err != nil {
			t.Fatal(err)
		}
		path, _ := line["path"].(string)
		if strings.Contains(path, "?") {
			t.Fatalf("logged path contains query: %v", path)
		}
		if path == "/i/"+testInstance+"/api/chat/media/1" {
			foundMediaLog = true
		}
	}
	if !foundMediaLog {
		t.Fatalf("media request log line missing: %s", text)
	}
}

func TestGlobalLimitExclusive(t *testing.T) {
	entered := make(chan string, 4)
	release := make(chan struct{})
	upstream := http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
		if strings.HasPrefix(req.URL.Path, "/api/chat/hang") {
			entered <- req.URL.Path
			select {
			case <-release:
			case <-req.Context().Done():
			}
			w.WriteHeader(http.StatusOK)
			return
		}
		w.WriteHeader(http.StatusOK)
	})
	_, ts, _ := newTestRelay(t, func(c *Config) {
		c.MaxGlobalStreams = 2
		c.MaxStreamsPerInstance = 3
	})
	dialTestTunnel(t, ts, testInstance, testSecret, upstream)
	dialTestTunnel(t, ts, otherID, otherSecret, upstream)
	waitForStatus(t, func() bool {
		for _, id := range []string{testInstance, otherID} {
			resp, err := http.Get(ts.URL + "/i/" + id + "/healthz")
			if err != nil || resp.StatusCode != http.StatusOK {
				if resp != nil {
					_ = resp.Body.Close()
				}
				return false
			}
			_ = resp.Body.Close()
		}
		return true
	}, "tunnels offline")

	startHang := func(path string) {
		req, _ := http.NewRequest(http.MethodGet, ts.URL+path, nil)
		go func() {
			resp, err := http.DefaultClient.Do(req)
			if err == nil && resp != nil {
				_ = resp.Body.Close()
			}
		}()
	}
	startHang("/i/" + testInstance + "/api/chat/hang1")
	select {
	case <-entered:
	case <-time.After(2 * time.Second):
		t.Fatal("first request not forwarded")
	}
	startHang("/i/" + otherID + "/api/chat/hang2")
	select {
	case <-entered:
	case <-time.After(2 * time.Second):
		t.Fatal("second request not forwarded")
	}
	// Per-instance limit still has room (1 of 3), so this fails only because
	// the global limit of 2 active streams is reached.
	resp, err := http.Get(ts.URL + "/i/" + testInstance + "/api/chat/ping")
	if err != nil {
		t.Fatal(err)
	}
	_ = resp.Body.Close()
	if resp.StatusCode != http.StatusServiceUnavailable {
		t.Fatalf("global limit status=%d want 503", resp.StatusCode)
	}
	close(release)
	waitForStatus(t, func() bool {
		resp, err := http.Get(ts.URL + "/i/" + testInstance + "/api/chat/ping")
		if err != nil {
			return false
		}
		_ = resp.Body.Close()
		return resp.StatusCode == http.StatusOK
	}, "capacity not released after global limit")
}

func TestInformationalResponseForwardedBeforeFinalStatus(t *testing.T) {
	upstream := http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
		if req.URL.Path == "/api/chat/info" {
			w.WriteHeader(http.StatusContinue)
			w.WriteHeader(http.StatusRequestEntityTooLarge)
			return
		}
		w.WriteHeader(http.StatusOK)
	})
	_, ts, _ := newTestRelay(t, nil)
	dialTestTunnel(t, ts, testInstance, testSecret, upstream)
	waitForStatus(t, func() bool {
		resp, err := http.Get(ts.URL + "/i/" + testInstance + "/healthz")
		if err != nil {
			return false
		}
		_ = resp.Body.Close()
		return resp.StatusCode == http.StatusOK
	}, "tunnel offline")

	conn, err := net.Dial("tcp", ts.Listener.Addr().String())
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	_, _ = io.WriteString(conn, "POST /i/"+testInstance+"/api/chat/info HTTP/1.1\r\nHost: relay.test\r\nContent-Length: 0\r\nExpect: 100-continue\r\nConnection: close\r\n\r\n")
	_ = conn.SetReadDeadline(time.Now().Add(3 * time.Second))
	data, _ := io.ReadAll(conn)
	text := string(data)
	if !strings.Contains(text, "HTTP/1.1 100 Continue") {
		t.Fatalf("missing informational 100 response: %q", text)
	}
	if !strings.Contains(text, "HTTP/1.1 413") {
		t.Fatalf("missing final 413 status after informational response: %q", text)
	}
}
