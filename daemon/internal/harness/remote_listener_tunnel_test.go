package harness

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"io"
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
	"google.golang.org/adk/v2/session"

	"github.com/arloor/tuka/daemon/internal/api"
	"github.com/arloor/tuka/daemon/internal/localsettings"
)

type fakeRelaySession struct {
	ws     *websocket.Conn
	ymx    *yamux.Session
	secret string
}

type fakeRelay struct {
	t          *testing.T
	ts         *httptest.Server
	instanceID string
	mu         sync.Mutex
	secret     string
	sessions   []*fakeRelaySession
	connCount  atomic.Int32
	authFails  atomic.Int32
	badAuth    atomic.Int32
}

func newFakeRelay(t *testing.T, instanceID, secret string) *fakeRelay {
	t.Helper()
	f := &fakeRelay{t: t, instanceID: instanceID, secret: secret}
	f.ts = httptest.NewTLSServer(http.HandlerFunc(f.handleConnect))
	t.Cleanup(func() {
		f.closeAll()
		f.ts.Close()
	})
	return f
}

func (f *fakeRelay) handleConnect(w http.ResponseWriter, r *http.Request) {
	if r.URL.Path != "/tunnel/v1/connect" {
		http.NotFound(w, r)
		return
	}
	f.mu.Lock()
	expected := f.secret
	f.mu.Unlock()
	parts := strings.Fields(r.Header.Get("Authorization"))
	secret := ""
	if len(parts) == 2 && strings.EqualFold(parts[0], "Bearer") {
		secret = parts[1]
	}
	if r.Header.Get("X-Tuka-Instance-ID") != f.instanceID || secret != expected {
		f.authFails.Add(1)
		w.WriteHeader(http.StatusUnauthorized)
		return
	}
	ws, err := websocket.Accept(w, r, &websocket.AcceptOptions{CompressionMode: websocket.CompressionDisabled})
	if err != nil {
		return
	}
	ctx, cancel := context.WithCancel(context.Background())
	netConn := websocket.NetConn(ctx, ws, websocket.MessageBinary)
	ws.SetReadLimit(1 << 20)
	ycfg := yamux.DefaultConfig()
	ycfg.LogOutput = io.Discard
	ycfg.KeepAliveInterval = 50 * time.Millisecond
	ymx, err := yamux.Client(netConn, ycfg)
	if err != nil {
		cancel()
		_ = ws.Close(websocket.StatusInternalError, "")
		return
	}
	sess := &fakeRelaySession{ws: ws, ymx: ymx, secret: secret}
	f.mu.Lock()
	f.sessions = append(f.sessions, sess)
	f.mu.Unlock()
	f.connCount.Add(1)
	go func() {
		<-ymx.CloseChan()
		cancel()
		_ = ws.Close(websocket.StatusNormalClosure, "")
	}()
}

func (f *fakeRelay) setSecret(secret string) {
	f.mu.Lock()
	f.secret = secret
	f.mu.Unlock()
}

func (f *fakeRelay) snapshotSessions() []*fakeRelaySession {
	f.mu.Lock()
	defer f.mu.Unlock()
	return append([]*fakeRelaySession(nil), f.sessions...)
}

func (f *fakeRelay) closeAll() {
	for _, s := range f.snapshotSessions() {
		_ = s.ymx.Close()
		_ = s.ws.Close(websocket.StatusNormalClosure, "")
	}
}

func (f *fakeRelay) latestSession() *fakeRelaySession {
	sessions := f.snapshotSessions()
	if len(sessions) == 0 {
		return nil
	}
	return sessions[len(sessions)-1]
}

func tunnelHTTPClient(sess *fakeRelaySession) *http.Client {
	tr := &http.Transport{
		Proxy:             nil,
		DisableKeepAlives: true,
		DialContext: func(ctx context.Context, _, _ string) (net.Conn, error) {
			ch := make(chan struct {
				conn net.Conn
				err  error
			}, 1)
			go func() {
				conn, err := sess.ymx.OpenStream()
				ch <- struct {
					conn net.Conn
					err  error
				}{conn, err}
			}()
			select {
			case res := <-ch:
				return res.conn, res.err
			case <-ctx.Done():
				return nil, ctx.Err()
			}
		},
	}
	return &http.Client{Transport: tr}
}

func tunnelRequest(t *testing.T, sess *fakeRelaySession, method, path, token, origin string) (*http.Response, error) {
	t.Helper()
	req, err := http.NewRequest(method, "http://tuka-upstream"+path, nil)
	if err != nil {
		return nil, err
	}
	if token != "" {
		req.Header.Set("Authorization", "Bearer "+token)
	}
	if origin != "" {
		req.Header.Set("Origin", origin)
	}
	client := tunnelHTTPClient(sess)
	return client.Do(req)
}

func waitForCondition(t *testing.T, timeout time.Duration, fn func() bool, msg string) {
	t.Helper()
	deadline := time.Now().Add(timeout)
	for time.Now().Before(deadline) {
		if fn() {
			return
		}
		time.Sleep(10 * time.Millisecond)
	}
	t.Fatal(msg)
}

func newTunnelTestServer(t *testing.T) (*api.Server, *api.EventHub, string) {
	t.Helper()
	hub := api.NewEventHub()
	t.Cleanup(hub.Close)
	localKey := strings.Repeat("a", 64)
	srv, err := api.NewServer(api.Config{
		AppName:        "tuka",
		Sessions:       session.InMemoryService(),
		InternalAPIKey: localKey,
		DefaultUserID:  "local",
		Events:         hub,
	})
	if err != nil {
		t.Fatal(err)
	}
	return srv, hub, localKey
}

func TestRemoteListenerTunnelRejectsUntrustedRelay(t *testing.T) {
	srv, hub, _ := newTunnelTestServer(t)
	secret := strings.Repeat("a", 64)
	relay := newFakeRelay(t, "desk", secret)
	mgr := newRemoteListenerManager(t.Context(), srv, hub, nil)
	defer mgr.Close(context.Background())
	mgr.Apply(t.Context(), localsettings.RemoteAccessConfig{
		Token: strings.Repeat("1", 64), PublicBaseURL: relay.ts.URL,
		Tunnel: localsettings.TunnelConfig{Enabled: true, InstanceID: "desk", RelayURL: relay.ts.URL, Secret: secret},
	})
	waitForCondition(t, 3*time.Second, func() bool {
		return strings.Contains(mgr.Status().Tunnel.LastError, "TLS 证书校验失败")
	}, "untrusted certificate was not rejected")
	if relay.connCount.Load() != 0 || relay.authFails.Load() != 0 {
		t.Fatal("sent handshake credentials to untrusted relay")
	}
}

func TestRemoteListenerTunnelDisconnectAndMessageLimit(t *testing.T) {
	srv, hub, _ := newTunnelTestServer(t)
	secret := strings.Repeat("b", 64)
	relay := newFakeRelay(t, "desk", secret)
	mgr := newRemoteListenerManager(t.Context(), srv, hub, nil)
	mgr.tunnel.RootCAs = relay.ts.Client().Transport.(*http.Transport).TLSClientConfig.RootCAs
	defer mgr.Close(context.Background())
	mgr.Apply(t.Context(), localsettings.RemoteAccessConfig{
		Token: strings.Repeat("1", 64), PublicBaseURL: relay.ts.URL,
		Tunnel: localsettings.TunnelConfig{Enabled: true, InstanceID: "desk", RelayURL: relay.ts.URL, Secret: secret},
	})
	waitForCondition(t, 3*time.Second, func() bool {
		return mgr.Status().Tunnel.State == "connected" && relay.connCount.Load() == 1
	}, "initial tunnel did not connect")

	_ = relay.latestSession().ws.CloseNow()
	waitForCondition(t, 3*time.Second, func() bool {
		return mgr.Status().Tunnel.State == "error"
	}, "relay disconnect not reported")
	if msg := mgr.Status().Tunnel.LastError; msg == "" || msg == "隧道连接已停止" {
		t.Errorf("unexpected disconnect reported as a local stop: %q", msg)
	}
	waitForCondition(t, 5*time.Second, func() bool {
		return mgr.Status().Tunnel.State == "connected" && relay.connCount.Load() == 2
	}, "tunnel did not automatically reconnect")

	// Valid yamux ping ACKs keep the protocol parser happy. Only the size of
	// the single binary message should terminate this session.
	ack := []byte{0, 2, 0, 2, 0, 0, 0, 0, 0, 0, 0, 1}
	msg := bytes.Repeat(ack, (1<<20)/len(ack)+1)
	if err := relay.latestSession().ws.Write(t.Context(), websocket.MessageBinary, msg); err != nil {
		t.Fatal(err)
	}
	waitForCondition(t, 3*time.Second, func() bool {
		return mgr.Status().Tunnel.State == "error"
	}, "daemon accepted a WebSocket message larger than 1 MiB")
	if msg := mgr.Status().Tunnel.LastError; !strings.Contains(msg, "1 MiB") {
		t.Fatalf("unexpected reason for disconnect: %q", msg)
	}
}

func TestRemoteListenerTunnelOnlyHotRefreshAndShutdown(t *testing.T) {
	srv, hub, _ := newTunnelTestServer(t)
	relay := newFakeRelay(t, "home-pc", strings.Repeat("b", 64))
	mgr := newRemoteListenerManager(context.Background(), srv, hub, nil)
	mgr.tunnel.RootCAs = relay.ts.Client().Transport.(*http.Transport).TLSClientConfig.RootCAs
	t.Cleanup(func() { mgr.Close(context.Background()) })

	// Occupy a port to prove tunnel-only mode never calls net.Listen.
	occupied, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer occupied.Close()
	occupiedAddr := occupied.Addr().String()

	token1 := strings.Repeat("1", 64)
	secret := strings.Repeat("b", 64)
	cfg := localsettings.RemoteAccessConfig{
		Enabled:        false,
		Addr:           occupiedAddr,
		Token:          token1,
		PublicBaseURL:  "https://relay.example.com",
		AllowedOrigins: []string{"https://old.example.com"},
		Tunnel: localsettings.TunnelConfig{
			Enabled:    true,
			RelayURL:   relay.ts.URL,
			InstanceID: "home-pc",
			Secret:     secret,
		},
	}
	// Apply with an already-canceled request context: the session must survive.
	reqCtx, reqCancel := context.WithCancel(context.Background())
	reqCancel()
	mgr.Apply(reqCtx, cfg)
	waitForCondition(t, 3*time.Second, func() bool {
		st := mgr.Status()
		return st.State == "disabled" && st.BoundAddr == "" && st.Tunnel.State == "connected"
	}, "tunnel did not connect in tunnel-only mode")

	if relay.connCount.Load() != 1 {
		t.Fatalf("expected 1 relay connection, got %d", relay.connCount.Load())
	}
	sess := relay.latestSession()
	resp, err := tunnelRequest(t, sess, http.MethodGet, "/api/chat/capabilities", token1, "")
	if err != nil {
		t.Fatal(err)
	}
	_ = resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("capabilities via tunnel status=%d", resp.StatusCode)
	}
	resp, err = tunnelRequest(t, sess, http.MethodGet, "/api/chat/capabilities", strings.Repeat("9", 64), "")
	if err != nil {
		t.Fatal(err)
	}
	_ = resp.Body.Close()
	if resp.StatusCode != http.StatusUnauthorized {
		t.Fatalf("wrong token via tunnel status=%d want 401", resp.StatusCode)
	}
	connectedAt1 := mgr.Status().Tunnel.ConnectedAt
	if connectedAt1 == "" {
		t.Fatal("connectedAt missing")
	}

	// Changing token/CORS/public URL must not reconnect the tunnel.
	token2 := strings.Repeat("2", 64)
	cfg.Token = token2
	cfg.AllowedOrigins = []string{"https://new.example.com"}
	cfg.PublicBaseURL = "https://relay.example.com/i/home-pc"
	cfgCtx2, cancel2 := context.WithCancel(context.Background())
	cancel2()
	st2 := mgr.Apply(cfgCtx2, cfg)
	if st2.Tunnel.ConnectedAt != connectedAt1 || st2.Tunnel.State != "connected" {
		t.Fatalf("metadata refresh reconnected tunnel: %+v", st2.Tunnel)
	}
	if relay.connCount.Load() != 1 {
		t.Fatalf("expected no reconnect, connections=%d", relay.connCount.Load())
	}
	resp, err = tunnelRequest(t, sess, http.MethodGet, "/api/chat/capabilities", token1, "")
	if err != nil {
		t.Fatal(err)
	}
	_ = resp.Body.Close()
	if resp.StatusCode != http.StatusUnauthorized {
		t.Fatalf("rotated old token status=%d want 401", resp.StatusCode)
	}
	resp, err = tunnelRequest(t, sess, http.MethodGet, "/api/chat/capabilities", token2, "")
	if err != nil {
		t.Fatal(err)
	}
	_ = resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("rotated new token status=%d want 200", resp.StatusCode)
	}
	// Removed origin is rejected immediately; new origin is accepted.
	resp, err = tunnelRequest(t, sess, http.MethodGet, "/api/chat/capabilities", token2, "https://old.example.com")
	if err != nil {
		t.Fatal(err)
	}
	_ = resp.Body.Close()
	if resp.Header.Get("Access-Control-Allow-Origin") != "" {
		t.Fatalf("removed origin still allowed: %q", resp.Header.Get("Access-Control-Allow-Origin"))
	}
	resp, err = tunnelRequest(t, sess, http.MethodGet, "/api/chat/capabilities", token2, "https://new.example.com")
	if err != nil {
		t.Fatal(err)
	}
	_ = resp.Body.Close()
	if resp.Header.Get("Access-Control-Allow-Origin") != "https://new.example.com" {
		t.Fatalf("new origin not allowed: %v", resp.Header)
	}

	// TCP bind failure must not prevent or reset the tunnel.
	cfgTcpFail := cfg
	cfgTcpFail.Enabled = true
	stFail := mgr.Apply(context.Background(), cfgTcpFail)
	if stFail.State != "error" || stFail.LastError == "" {
		t.Fatalf("expected TCP bind error, got %+v", stFail)
	}
	if stFail.Tunnel.State != "connected" || stFail.Tunnel.ConnectedAt != connectedAt1 {
		t.Fatalf("tunnel affected by TCP bind failure: %+v", stFail.Tunnel)
	}
	cfgBack := cfg
	cfgBack.Enabled = false
	stBack := mgr.Apply(context.Background(), cfgBack)
	if stBack.State != "disabled" || stBack.Tunnel.State != "connected" {
		t.Fatalf("expected disabled TCP with connected tunnel, got %+v", stBack)
	}

	// Active SSE must not block disabling the tunnel beyond the bounded timeout.
	sseCtx, sseCancel := context.WithCancel(context.Background())
	defer sseCancel()
	sseReq, _ := http.NewRequestWithContext(sseCtx, http.MethodGet, "http://tuka-upstream/api/chat/events", nil)
	sseReq.Header.Set("Authorization", "Bearer "+token2)
	sseClient := tunnelHTTPClient(sess)
	sseRespCh := make(chan *http.Response, 1)
	sseErrCh := make(chan error, 1)
	go func() {
		r, err := sseClient.Do(sseReq)
		if err != nil {
			sseErrCh <- err
			return
		}
		sseRespCh <- r
	}()
	go func() {
		time.Sleep(100 * time.Millisecond)
		hub.Publish("warmup", map[string]any{"n": 1})
	}()
	var sseResp *http.Response
	select {
	case sseResp = <-sseRespCh:
	case err := <-sseErrCh:
		t.Fatalf("start SSE through tunnel: %v", err)
	case <-time.After(2 * time.Second):
		t.Fatal("SSE through tunnel did not start")
	}
	if sseResp.StatusCode != http.StatusOK {
		t.Fatalf("SSE status=%d", sseResp.StatusCode)
	}
	defer sseResp.Body.Close()

	disableCfg := cfg
	disableCfg.Tunnel.Enabled = false
	start := time.Now()
	disabled := mgr.Apply(context.Background(), disableCfg)
	elapsed := time.Since(start)
	if elapsed > 4*time.Second {
		t.Fatalf("disabling tunnel with active SSE took %v", elapsed)
	}
	if disabled.Tunnel.State != "disabled" {
		t.Fatalf("tunnel state=%q want disabled", disabled.Tunnel.State)
	}
	// SSE request must terminate when the tunnel closes.
	sseDone := make(chan struct{})
	go func() {
		buf := make([]byte, 256)
		for {
			if _, err := sseResp.Body.Read(buf); err != nil {
				close(sseDone)
				return
			}
		}
	}()
	select {
	case <-sseDone:
	case <-time.After(2 * time.Second):
		t.Fatal("SSE request did not end after tunnel disable")
	}
	if relay.connCount.Load() != 1 {
		t.Fatalf("unexpected reconnect after disable: %d", relay.connCount.Load())
	}

	// Re-enable and rotate tunnel secret; new secret triggers reconnect and old
	// status cannot overwrite the new connection state.
	mgr.Apply(context.Background(), cfgBack)
	// cfgBack enabled tunnel already; wait for second connection.
	waitForCondition(t, 3*time.Second, func() bool {
		st := mgr.Status()
		return st.Tunnel.State == "connected" && relay.connCount.Load() == 2
	}, "tunnel did not reconnect after re-enable")
	connectedAt2 := mgr.Status().Tunnel.ConnectedAt
	if connectedAt2 == connectedAt1 {
		// ConnectedAt may match within same second; ensure non-empty.
		if connectedAt2 == "" {
			t.Fatal("connectedAt missing after reconnect")
		}
	}
	rotatedSecret := strings.Repeat("c", 64)
	relay.setSecret(rotatedSecret)
	rotatedCfg := cfg
	rotatedCfg.Tunnel.Secret = rotatedSecret
	mgr.Apply(context.Background(), rotatedCfg)
	waitForCondition(t, 3*time.Second, func() bool {
		st := mgr.Status()
		return st.Tunnel.State == "connected" && relay.connCount.Load() == 3
	}, "tunnel did not reconnect with rotated secret")
	// Old session must be closed.
	firstTwo := relay.snapshotSessions()
	for _, old := range firstTwo[:len(firstTwo)-1] {
		select {
		case <-old.ymx.CloseChan():
		case <-time.After(2 * time.Second):
			t.Fatal("old tunnel session was not closed after reconnect")
		}
	}
	time.Sleep(150 * time.Millisecond)
	if st := mgr.Status(); st.Tunnel.State != "connected" {
		t.Fatalf("stale status overwrote new connection: %+v", st.Tunnel)
	}

	// Close with active SSE must complete within the bounded shutdown timeout.
	latest := relay.latestSession()
	sseCtx2, sseCancel2 := context.WithCancel(context.Background())
	defer sseCancel2()
	sseReq2, _ := http.NewRequestWithContext(sseCtx2, http.MethodGet, "http://tuka-upstream/api/chat/events", nil)
	sseReq2.Header.Set("Authorization", "Bearer "+token2)
	sseClient2 := tunnelHTTPClient(latest)
	sseResp2Ch := make(chan *http.Response, 1)
	go func() {
		r, err := sseClient2.Do(sseReq2)
		if err == nil {
			sseResp2Ch <- r
		}
	}()
	go func() {
		time.Sleep(100 * time.Millisecond)
		hub.Publish("warmup", map[string]any{"n": 2})
	}()
	select {
	case resp := <-sseResp2Ch:
		defer resp.Body.Close()
	case <-time.After(2 * time.Second):
		t.Fatal("second SSE did not start")
	}
	closeStart := time.Now()
	mgr.Close(context.Background())
	if time.Since(closeStart) > 4*time.Second {
		t.Fatalf("manager close took too long: %v", time.Since(closeStart))
	}
}

func TestRemoteListenerTunnelAuthFailureAndStatusEventScope(t *testing.T) {
	srv, hub, localKey := newTunnelTestServer(t)
	relay := newFakeRelay(t, "home-pc", strings.Repeat("b", 64))
	mgr := newRemoteListenerManager(context.Background(), srv, hub, nil)
	mgr.tunnel.RootCAs = relay.ts.Client().Transport.(*http.Transport).TLSClientConfig.RootCAs
	t.Cleanup(func() { mgr.Close(context.Background()) })

	wrongSecret := strings.Repeat("d", 64)
	token := strings.Repeat("3", 64)
	cfg := localsettings.RemoteAccessConfig{
		Enabled:       false,
		Token:         token,
		PublicBaseURL: "https://relay.example.com",
		Tunnel: localsettings.TunnelConfig{
			Enabled:    true,
			RelayURL:   relay.ts.URL,
			InstanceID: "home-pc",
			Secret:     wrongSecret,
		},
	}
	mgr.Apply(context.Background(), cfg)
	waitForCondition(t, 3*time.Second, func() bool {
		st := mgr.Status()
		return st.Tunnel.State == "error" && strings.Contains(st.Tunnel.LastError, "鉴权")
	}, "auth failure not reflected in status")
	if strings.Contains(mgr.Status().Tunnel.LastError, wrongSecret) {
		t.Fatal("status leaked tunnel secret")
	}
	if relay.connCount.Load() != 0 {
		t.Fatalf("unexpected successful connection: %d", relay.connCount.Load())
	}
	if relay.authFails.Load() < 1 {
		t.Fatal("expected at least one rejected handshake")
	}
	attempts := relay.authFails.Load()
	time.Sleep(200 * time.Millisecond)
	if relay.authFails.Load() != attempts {
		t.Fatalf("credential failure retried too aggressively: %d -> %d", attempts, relay.authFails.Load())
	}

	// Status events are local-admin only and omit the tunnel secret.
	localSrv := httptest.NewServer(srv)
	defer localSrv.Close()
	srv.SetRemoteRuntime(token, nil)
	remoteSrv := httptest.NewServer(srv.RemoteHandler())
	defer remoteSrv.Close()

	// Explicit subscribe with shared warmup flush.
	localCtx, localCancel := context.WithCancel(context.Background())
	remoteCtx, remoteCancel := context.WithCancel(context.Background())
	defer localCancel()
	defer remoteCancel()
	makeReq := func(baseURL, body, tokenVal string, ctx context.Context) (*http.Request, chan *http.Response, chan error) {
		req, _ := http.NewRequestWithContext(ctx, http.MethodGet, baseURL+"/api/chat/events", nil)
		req.Header.Set("Authorization", "Bearer "+tokenVal)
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
		return req, respCh, errCh
	}
	_, localRespCh, localErrCh := makeReq(localSrv.URL, "", localKey, localCtx)
	_, remoteRespCh, remoteErrCh := makeReq(remoteSrv.URL, "", token, remoteCtx)
	time.Sleep(100 * time.Millisecond)
	hub.Publish("warmup", map[string]any{"n": 3})
	waitResp := func(ch chan *http.Response, errCh chan error, name string) *http.Response {
		select {
		case resp := <-ch:
			if resp.StatusCode != http.StatusOK {
				t.Fatalf("%s events status=%d", name, resp.StatusCode)
			}
			t.Cleanup(func() { _ = resp.Body.Close() })
			return resp
		case err := <-errCh:
			t.Fatalf("%s events: %v", name, err)
		case <-time.After(2 * time.Second):
			t.Fatalf("%s events did not start", name)
		}
		return nil
	}
	localResp := waitResp(localRespCh, localErrCh, "local")
	remoteResp := waitResp(remoteRespCh, remoteErrCh, "remote")
	localReader := bufio.NewReader(localResp.Body)
	remoteReader := bufio.NewReader(remoteResp.Body)
	localEvents := make(chan string, 16)
	remoteEvents := make(chan string, 16)
	readRemoteStatus := func(reader *bufio.Reader, out chan string, done chan struct{}) {
		for {
			line, err := reader.ReadString('\n')
			if err != nil {
				close(done)
				return
			}
			if strings.Contains(line, "remote_status") {
				out <- line
			}
		}
	}
	localDone := make(chan struct{})
	remoteDone := make(chan struct{})
	go readRemoteStatus(localReader, localEvents, localDone)
	go readRemoteStatus(remoteReader, remoteEvents, remoteDone)

	nextCfg := cfg
	nextCfg.Tunnel.Secret = strings.Repeat("e", 64)
	mgr.Apply(context.Background(), nextCfg)
	select {
	case evt := <-localEvents:
		if !strings.Contains(evt, "remote_status") {
			t.Fatalf("unexpected local event: %q", evt)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("local admin did not receive remote_status event")
	}
	select {
	case evt := <-remoteEvents:
		t.Fatalf("remote client received local-admin event: %q", evt)
	case <-time.After(200 * time.Millisecond):
	}
	localCancel()
	remoteCancel()

	// Ensure the status endpoint never leaks the tunnel secret.
	req := httptest.NewRequest(http.MethodGet, "/api/chat/remote/status", nil)
	req.Header.Set("Authorization", "Bearer "+localKey)
	rec := httptest.NewRecorder()
	srv.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("status endpoint status=%d", rec.Code)
	}
	if strings.Contains(rec.Body.String(), nextCfg.Tunnel.Secret) {
		t.Fatalf("status response leaked secret: %s", rec.Body.String())
	}
	var payload map[string]any
	if err := json.Unmarshal(rec.Body.Bytes(), &payload); err != nil {
		t.Fatal(err)
	}

}

func TestRemoteListenerTunnelRejectsInvalidRuntimeConfig(t *testing.T) {
	srv, hub, _ := newTunnelTestServer(t)
	relay := newFakeRelay(t, "home-pc", strings.Repeat("b", 64))
	mgr := newRemoteListenerManager(context.Background(), srv, hub, nil)
	mgr.tunnel.RootCAs = relay.ts.Client().Transport.(*http.Transport).TLSClientConfig.RootCAs
	t.Cleanup(func() { mgr.Close(context.Background()) })

	cfg := localsettings.RemoteAccessConfig{
		Enabled:       false,
		Token:         strings.Repeat("4", 64),
		PublicBaseURL: "http://insecure.example.com",
		Tunnel: localsettings.TunnelConfig{
			Enabled:    true,
			RelayURL:   relay.ts.URL,
			InstanceID: "home-pc",
			Secret:     strings.Repeat("b", 64),
		},
	}
	mgr.Apply(context.Background(), cfg)
	waitForCondition(t, 3*time.Second, func() bool {
		st := mgr.Status()
		return st.Tunnel.State == "error" && strings.Contains(st.Tunnel.LastError, "HTTPS")
	}, "invalid publicBaseUrl was not rejected as an error state")
	if relay.connCount.Load() != 0 {
		t.Fatalf("invalid tunnel config dialed relay: %d", relay.connCount.Load())
	}
	if strings.Contains(mgr.Status().Tunnel.LastError, cfg.Tunnel.Secret) {
		t.Fatal("validation error leaked tunnel secret")
	}
	// Fixing the invalid public URL allows the tunnel to connect.
	cfg.PublicBaseURL = "https://relay.example.com"
	mgr.Apply(context.Background(), cfg)
	waitForCondition(t, 3*time.Second, func() bool {
		st := mgr.Status()
		return st.Tunnel.State == "connected" && relay.connCount.Load() == 1
	}, "tunnel did not connect after fixing config")

	// Secret equal to the remote token is also rejected before dialing.
	badSecretCfg := cfg
	badSecretCfg.Tunnel.Secret = cfg.Token
	mgr.Apply(context.Background(), badSecretCfg)
	waitForCondition(t, 3*time.Second, func() bool {
		st := mgr.Status()
		return st.Tunnel.State == "error" && strings.Contains(st.Tunnel.LastError, "Token")
	}, "secret equal to token was not rejected")
	if relay.connCount.Load() != 1 {
		t.Fatalf("invalid secret config dialed relay again: %d", relay.connCount.Load())
	}
}
