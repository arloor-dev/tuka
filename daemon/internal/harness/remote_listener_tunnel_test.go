package harness

import (
	"bufio"
	"context"
	"crypto/sha256"
	"crypto/tls"
	"crypto/x509"
	"encoding/hex"
	"encoding/json"
	"encoding/pem"
	"errors"
	"net"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/coder/websocket"
	"google.golang.org/adk/v2/session"

	"github.com/arloor/tuka/daemon/internal/api"
	"github.com/arloor/tuka/daemon/internal/localsettings"
)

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

func newTunnelTestServer(t *testing.T) (*api.Server, *api.EventHub, string, *localsettings.Store) {
	t.Helper()
	hub := api.NewEventHub()
	t.Cleanup(hub.Close)
	localKey := strings.Repeat("a", 64)
	dir := t.TempDir()
	store, err := localsettings.New(t.Context(), dir, filepath.Join(dir, "config.json"), nil)
	if err != nil {
		t.Fatal(err)
	}
	srv, err := api.NewServer(api.Config{
		Settings:       store,
		WorkDataDir:    dir,
		AppName:        "tuka",
		Sessions:       session.InMemoryService(),
		InternalAPIKey: localKey,
		DefaultUserID:  "local",
		Events:         hub,
	})
	if err != nil {
		t.Fatal(err)
	}
	return srv, hub, localKey, store
}

func tunnelConfig(t *testing.T, store *localsettings.Store, relayURL string) localsettings.RemoteAccessConfig {
	t.Helper()
	enabled := true
	_, err := store.Update(t.Context(), localsettings.UpdateRequest{RemoteAccess: &localsettings.RemoteAccessUpdateRequest{
		Tunnel: &localsettings.TunnelUpdateRequest{Enabled: &enabled, RelayURL: &relayURL},
	}})
	if err != nil {
		t.Fatal(err)
	}
	cfg, err := store.RemoteAccess(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	return cfg
}

func TestRemoteListenerTunnelAuthFailureAndStatusEventScope(t *testing.T) {
	srv, hub, localKey, store := newTunnelTestServer(t)
	var attempts atomic.Int32
	relay := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		attempts.Add(1)
		w.WriteHeader(http.StatusUnauthorized)
	}))
	defer relay.Close()
	mgr := newRemoteListenerManager(t.Context(), srv, hub, nil)
	mgr.tunnel.RootCAs = relay.Client().Transport.(*http.Transport).TLSClientConfig.RootCAs
	defer mgr.Close(context.Background())
	cfg := tunnelConfig(t, store, relay.URL)
	cfg.Tunnel.AccessToken = strings.Repeat("d", 32)
	token := cfg.Token
	mgr.Apply(t.Context(), cfg)
	waitForCondition(t, 3*time.Second, func() bool { return strings.Contains(mgr.Status().Tunnel.LastError, "鉴权") }, "missing credential failure")
	time.Sleep(200 * time.Millisecond)
	if attempts.Load() != 1 {
		t.Fatal("credential failure retried too aggressively")
	}

	// Status events are local-admin only and omit the access token.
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
	nextCfg.Tunnel.AccessToken = strings.Repeat("e", 64)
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

	// Ensure the status endpoint never leaks the access token.
	req := httptest.NewRequest(http.MethodGet, "/api/chat/remote/status", nil)
	req.Header.Set("Authorization", "Bearer "+localKey)
	rec := httptest.NewRecorder()
	srv.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("status endpoint status=%d", rec.Code)
	}
	if strings.Contains(rec.Body.String(), nextCfg.Tunnel.AccessToken) {
		t.Fatal("status response leaked access token")
	}
	var payload map[string]any
	if err := json.Unmarshal(rec.Body.Bytes(), &payload); err != nil {
		t.Fatal(err)
	}

}

func TestTunnelInvalidIdentityAndUntrustedRelay(t *testing.T) {
	srv, hub, _, store := newTunnelTestServer(t)
	relay := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { t.Error("unexpected registration") }))
	defer relay.Close()
	mgr := newRemoteListenerManager(t.Context(), srv, hub, nil)
	defer mgr.Close(context.Background())
	cfg := tunnelConfig(t, store, relay.URL)
	cfg.Enabled = true
	cfg.Addr = "127.0.0.1:0"
	invalid := cfg
	invalid.Tunnel.Identity = ""
	invalid.Tunnel.InstanceID = "home-pc"
	st := mgr.Apply(t.Context(), invalid)
	if st.Tunnel.State != "error" || !strings.Contains(st.Tunnel.LastError, "身份") || st.State != "listening" {
		t.Fatal("invalid tunnel affected LAN")
	}
	req, _ := http.NewRequest("GET", "http://"+st.BoundAddr+"/api/chat/capabilities", nil)
	req.Header.Set("Authorization", "Bearer "+cfg.Token)
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	resp.Body.Close()
	if resp.StatusCode != 200 {
		t.Fatal(resp.Status)
	}
	mgr.Apply(t.Context(), cfg)
	waitForCondition(t, 3*time.Second, func() bool { return strings.Contains(mgr.Status().Tunnel.LastError, "TLS 证书校验失败") }, "untrusted relay accepted")
}

func TestBootstrapRelayIdentityBeforeConfiguration(t *testing.T) {
	root := t.TempDir()
	data := filepath.Join(root, "data")
	cfg := Config{
		AppName: "relay-test", DataDir: data, ConfigPath: filepath.Join(data, "config.json"),
		Isolation: IsolationConfig{DatabasePath: filepath.Join(data, "sessions.db"), WorkspaceDir: filepath.Join(root, "workspace")},
		HTTP:      HTTPConfig{InternalAPIKey: strings.Repeat("a", 64)},
		Models:    []ModelConfig{{ID: ProviderDeepSeek, Provider: ProviderDeepSeek, APIKey: "fixture"}},
	}
	var first string
	for _, mode := range []string{"headless", "desktop", "restart"} {
		cfg.Headless = mode == "headless"
		app, err := Bootstrap(t.Context(), cfg)
		if err != nil {
			t.Fatal(err)
		}
		req := httptest.NewRequest("GET", "/api/chat/settings", nil)
		req.Header.Set("Authorization", "Bearer "+cfg.HTTP.InternalAPIKey)
		rec := httptest.NewRecorder()
		app.Handler.ServeHTTP(rec, req)
		app.Close(t.Context())
		var resp struct{ Settings localsettings.PublicView }
		if rec.Code != http.StatusOK || json.Unmarshal(rec.Body.Bytes(), &resp) != nil {
			t.Fatalf("%s: invalid settings response (HTTP %d)", mode, rec.Code)
		}
		file, err := localsettings.LoadFile(cfg.ConfigPath)
		if err != nil {
			t.Fatal(err)
		}
		tun := resp.Settings.RemoteAccess.Tunnel
		if cfg.Headless {
			if tun != nil || file.RemoteAccess.Tunnel.Identity != "" {
				t.Fatal("headless startup exposed or created a tunnel identity")
			}
			continue
		}
		if tun == nil || tun.Enabled || tun.RelayURL != "" || tun.PublicBaseURL != "" || tun.HasAccessToken ||
			resp.Settings.RemoteAccess.Enabled || resp.Settings.RemoteAccess.HasToken {
			t.Fatalf("%s: expected unconfigured remote access", mode)
		}
		_, id, err := file.RemoteAccess.Tunnel.DeviceKey()
		if err != nil || !localsettings.IsValidHex64(id) || tun.InstanceID != id || strings.Contains(rec.Body.String(), file.RemoteAccess.Tunnel.Identity) {
			t.Fatalf("%s: expected only the persisted public fingerprint", mode)
		}
		if first != "" && first != id {
			t.Fatal("startup changed the fingerprint")
		}
		first = id
	}
}

// Exercise the actual relay executable across the Go module boundary, including
// the outer WSS connection and a pinned inner HTTP/2 request.
func TestRelayV2EndToEnd(t *testing.T) {
	dir := t.TempDir()
	bin := filepath.Join(dir, "tuka-relay.exe")
	build := exec.CommandContext(t.Context(), "go", "build", "-gcflags=all=-N -l", "-o", bin, "./cmd/tuka-relay")
	build.Dir = "../../../relay"
	if out, err := build.CombinedOutput(); err != nil {
		t.Fatalf("build relay: %v: %s", err, out)
	}
	fixture := httptest.NewTLSServer(nil)
	fixture.Close()
	cert := fixture.TLS.Certificates[0]
	key, err := x509.MarshalPKCS8PrivateKey(cert.PrivateKey)
	if err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(dir, "relay.pem")
	data := pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: cert.Certificate[0]})
	data = append(data, pem.EncodeToMemory(&pem.Block{Type: "PRIVATE KEY", Bytes: key})...)
	if err := os.WriteFile(path, data, 0600); err != nil {
		t.Fatal(err)
	}
	roots := fixture.Client().Transport.(*http.Transport).TLSClientConfig.RootCAs
	token := strings.Repeat("x", 32)
	for _, mode := range []string{"token", "allowlist"} {
		t.Run(mode, func(t *testing.T) {
			srv, hub, admin, store := newTunnelTestServer(t)
			auth := "TUKA_RELAY_ACCESS_TOKENS=desk=" + token
			if mode == "allowlist" {
				if err := store.InitTunnelIdentity(); err != nil {
					t.Fatal(err)
				}
				view, err := store.Public(t.Context(), "", "")
				if err != nil {
					t.Fatal(err)
				}
				auth = "TUKA_RELAY_ALLOWED_IDS=" + view.RemoteAccess.Tunnel.InstanceID
			}
			cmd := exec.CommandContext(t.Context(), bin)
			cmd.Env = []string{
				auth,
				"TUKA_RELAY_LISTEN=127.0.0.1:0",
				"TUKA_RELAY_TLS_CERT_FILE=" + path,
				"TUKA_RELAY_TLS_KEY_FILE=" + path,
				"TUKA_RELAY_TLS_SERVER_NAME=127.0.0.1",
			}
			stdout, err := cmd.StdoutPipe()
			if err != nil {
				t.Fatal(err)
			}
			if err = cmd.Start(); err != nil {
				t.Fatal(err)
			}
			defer func() { cmd.Process.Kill(); cmd.Wait() }()
			dec := json.NewDecoder(stdout)
			var startup struct{ Addr string }
			for startup.Addr == "" {
				if err = dec.Decode(&startup); err != nil {
					t.Fatal("relay startup failed", err)
				}
			}
			relayURL := "https://" + startup.Addr
			cfg := tunnelConfig(t, store, relayURL)
			id := cfg.Tunnel.InstanceID
			mgr := newRemoteListenerManager(t.Context(), srv, hub, nil)
			srv.SetRemoteController(mgr)
			defer mgr.Close(context.Background())
			mgr.tunnel.RootCAs = roots
			connected := func() bool { return mgr.Status().Tunnel.State == "connected" }
			rejected := func() bool { return strings.Contains(mgr.Status().Tunnel.LastError, "鉴权失败") }
			mgr.Apply(t.Context(), cfg)
			if mode == "token" {
				waitForCondition(t, 3*time.Second, rejected, "missing token was accepted")
				cfg.Tunnel.AccessToken = token
				mgr.Apply(t.Context(), cfg)
				waitForCondition(t, 3*time.Second, connected, "valid token failed")
				cfg.Tunnel.AccessToken = token + "bad"
				mgr.Apply(t.Context(), cfg)
				waitForCondition(t, 5*time.Second, rejected, "changed token did not reconnect")
				// Generating the invitation reapplies the persisted tunnel configuration.
				if _, err := store.Update(t.Context(), localsettings.UpdateRequest{
					RemoteAccess: &localsettings.RemoteAccessUpdateRequest{
						Tunnel: &localsettings.TunnelUpdateRequest{AccessToken: &token},
					},
				}); err != nil {
					t.Fatal(err)
				}
				cfg.Tunnel.AccessToken = token
				mgr.Apply(t.Context(), cfg)
			}
			waitForCondition(t, 5*time.Second, connected, "device not registered")
			// Generate a real invitation using the same identity as the running manager.
			req := httptest.NewRequest("POST", "/api/chat/remote/token/reveal", nil)
			req.Header.Set("Authorization", "Bearer "+admin)
			rec := httptest.NewRecorder()
			srv.ServeHTTP(rec, req)
			var reveal map[string]string
			if rec.Code != 200 || json.Unmarshal(rec.Body.Bytes(), &reveal) != nil {
				t.Fatal("pairing failed")
			}
			link, err := url.Parse(reveal["relayConnectUrl"])
			if err != nil || link.Query().Get("v") != "2" || link.Query().Get("url") != cfg.Tunnel.PublicBaseURL {
				t.Fatal("invalid invitation")
			}
			outer := &http.Client{Transport: &http.Transport{TLSClientConfig: &tls.Config{RootCAs: roots}}}
			tr := &http.Transport{
				ForceAttemptHTTP2: true,
				TLSClientConfig: &tls.Config{
					MinVersion:         tls.VersionTLS13,
					InsecureSkipVerify: true, // The invitation pins the device SPKI.
					VerifyConnection: func(cs tls.ConnectionState) error {
						sum := sha256.Sum256(cs.PeerCertificates[0].RawSubjectPublicKeyInfo)
						if hex.EncodeToString(sum[:]) != id {
							return errors.New("pin mismatch")
						}
						return nil
					},
				},
				DialContext: func(ctx context.Context, _, _ string) (net.Conn, error) {
					ws, _, err := websocket.Dial(ctx, link.Query().Get("url")+"/e2e", &websocket.DialOptions{HTTPClient: outer})
					if err != nil {
						return nil, err
					}
					return websocket.NetConn(t.Context(), ws, websocket.MessageBinary), nil
				},
			}
			defer tr.CloseIdleConnections()
			client := &http.Client{Transport: tr, Timeout: 5 * time.Second}
			request, _ := http.NewRequest("GET", "https://tuka.invalid/api/chat/capabilities", nil)
			request.Header.Set("Authorization", "Bearer t2."+id+"."+link.Query().Get("pair")+"."+strings.Repeat("a", 64))
			resp, err := client.Do(request)
			if err != nil {
				t.Fatal(err)
			}
			var caps struct{ Permissions map[string]bool }
			err = json.NewDecoder(resp.Body).Decode(&caps)
			resp.Body.Close()
			if err != nil || resp.StatusCode != 200 || resp.ProtoMajor != 2 || !caps.Permissions["editSettings"] || !caps.Permissions["manageRemoteAccess"] {
				t.Fatalf("paired capabilities: %s %s, permissions=%v, err=%v", resp.Status, resp.Proto, caps.Permissions, err)
			}
			// Exercise a real conditional settings write over the same pinned relay.
			request.URL.Path = "/api/chat/settings"
			resp, err = client.Do(request)
			if err != nil {
				t.Fatal(err)
			}
			var before struct{ Settings localsettings.PublicView }
			err = json.NewDecoder(resp.Body).Decode(&before)
			resp.Body.Close()
			if err != nil || resp.StatusCode != 200 || before.Settings.Revision == "" {
				t.Fatalf("read settings: %s, err=%v", resp.Status, err)
			}
			want := !before.Settings.Memory.Enabled
			body := `{"memory":{"enabled":` + strconv.FormatBool(want) + `}}`
			put, _ := http.NewRequest(http.MethodPut, request.URL.String(), strings.NewReader(body))
			put.Header = request.Header.Clone()
			put.Header.Set("If-Match", before.Settings.Revision)
			resp, err = client.Do(put)
			if err != nil {
				t.Fatal(err)
			}
			resp.Body.Close()
			after, err := store.Public(t.Context(), "", "")
			if resp.StatusCode != 200 || err != nil || after.Memory.Enabled != want || after.Revision == before.Settings.Revision {
				t.Fatalf("paired settings write: %s, err=%v", resp.Status, err)
			}
		})
	}
}
