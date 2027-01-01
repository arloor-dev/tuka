package relay

import (
	"context"
	"crypto/mldsa"
	"crypto/sha256"
	"crypto/x509"
	"encoding/hex"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github.com/coder/websocket"
	"github.com/hashicorp/yamux"
)

func TestV3RejectsOldRouteAndMalformedProof(t *testing.T) {
	_, srv, _ := newTestRelay(t, Config{AllowAnonymous: true})
	r, err := http.Get(srv.URL + "/tunnel/v2/connect")
	if err != nil {
		t.Fatal(err)
	}
	r.Body.Close()
	if r.StatusCode != http.StatusNotFound {
		t.Fatal("V2 route still enabled")
	}
	const size = 2 + mldsa.MLDSA65PublicKeySize + mldsa.MLDSA65SignatureSize
	for _, n := range []int{137, size - 1, size, size + 1} {
		ctx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
		ws, _, err := websocket.Dial(ctx, srv.URL+tunnelConnectPath, nil)
		if err != nil {
			t.Fatal(err)
		}
		if _, _, err := ws.Read(ctx); err != nil {
			t.Fatal(err)
		}
		if err := ws.Write(ctx, websocket.MessageBinary, make([]byte, n)); err != nil {
			t.Fatal(err)
		}
		if _, _, err := ws.Read(ctx); err == nil || ctx.Err() != nil {
			t.Fatal("unexpected response to malformed proof")
		}
		ws.CloseNow()
		cancel()
	}
}

func TestPublicProofAndBridge(t *testing.T) {
	_, srv, _ := newTestRelay(t, Config{AllowAnonymous: true})
	ctx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
	defer cancel()
	base := "ws" + strings.TrimPrefix(srv.URL, "http")
	key, err := mldsa.GenerateKey(mldsa.MLDSA65())
	if err != nil {
		t.Fatal(err)
	}
	der, _ := x509.MarshalPKIXPublicKey(key.PublicKey())
	hash := sha256.Sum256(der)
	id := hex.EncodeToString(hash[:])
	ws, _, err := websocket.Dial(ctx, base+"/tunnel/v3/connect", nil)
	if err != nil {
		t.Fatal(err)
	}
	defer ws.CloseNow()
	_, nonce, err := ws.Read(ctx)
	if err != nil {
		t.Fatal(err)
	}
	challenge := append([]byte("tuka-relay-auth-v3\x00"+srv.Listener.Addr().String()+"\x00"), nonce...)
	sig, err := key.Sign(nil, challenge, nil)
	if err != nil {
		t.Fatal(err)
	}
	proof := append(append([]byte{9, 5}, key.PublicKey().Bytes()...), sig...)
	if err := ws.Write(ctx, websocket.MessageBinary, proof); err != nil {
		t.Fatal(err)
	}
	_, ack, err := ws.Read(ctx)
	if err != nil || hex.EncodeToString(ack) != id {
		t.Fatal("registration failed", err)
	}
	ym, err := yamux.Server(websocket.NetConn(ctx, ws, websocket.MessageBinary), nil)
	if err != nil {
		t.Fatal(err)
	}
	defer ym.Close()
	replay, _, err := websocket.Dial(ctx, base+"/tunnel/v3/connect", nil)
	if err != nil {
		t.Fatal(err)
	}
	defer replay.CloseNow()
	replay.Read(ctx)
	replay.Write(ctx, websocket.MessageBinary, proof)
	if _, _, err := replay.Read(ctx); err == nil || ctx.Err() != nil {
		t.Fatal("proof replay not rejected")
	}
	client, _, err := websocket.Dial(ctx, base+"/i/"+id+"/e2e", &websocket.DialOptions{
		HTTPHeader: http.Header{"Origin": {"https://web.example"}},
	})
	if err != nil {
		t.Fatal(err)
	}
	defer client.CloseNow()
	stream, err := ym.Accept()
	if err != nil {
		t.Fatal(err)
	}
	defer stream.Close()
	stream.SetDeadline(time.Now().Add(2 * time.Second))
	client.Write(ctx, websocket.MessageBinary, []byte("abc"))
	buf := make([]byte, 3)
	if _, err := io.ReadFull(stream, buf); err != nil || string(buf) != "abc" {
		t.Fatal(err)
	}
	stream.Write([]byte("def"))
	if _, msg, err := client.Read(ctx); err != nil || string(msg) != "def" {
		t.Fatal(err)
	}
	resp, err := http.Get(srv.URL + "/i/" + id + "/api/chat/models")
	if err != nil {
		t.Fatal(err)
	}
	resp.Body.Close()
	if resp.StatusCode != 404 {
		t.Fatal("v3 routes exposed as plain HTTP")
	}
}

func registerDevice(t *testing.T, srv *httptest.Server, key *mldsa.PrivateKey, token string, denied bool) string {
	t.Helper()
	ctx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
	defer cancel()
	opts := &websocket.DialOptions{HTTPHeader: make(http.Header)}
	if token != "" {
		opts.HTTPHeader.Set("Authorization", "Bearer "+token)
	}
	ws, _, err := websocket.Dial(ctx, srv.URL+tunnelConnectPath, opts)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { ws.CloseNow() })
	_, nonce, err := ws.Read(ctx)
	if err != nil {
		t.Fatal(err)
	}
	challenge := append([]byte("tuka-relay-auth-v3\x00"+srv.Listener.Addr().String()+"\x00"), nonce...)
	sig, err := key.Sign(nil, challenge, nil)
	if err != nil {
		t.Fatal(err)
	}
	proof := append(append([]byte{9, 5}, key.PublicKey().Bytes()...), sig...)
	if err := ws.Write(ctx, websocket.MessageBinary, proof); err != nil {
		t.Fatal(err)
	}
	_, ack, err := ws.Read(ctx)
	if denied {
		if websocket.CloseStatus(err) != websocket.StatusPolicyViolation || len(ack) != 0 {
			t.Fatal("expected denial before ack", err)
		}
		return ""
	}
	if err != nil || len(ack) != 32 {
		t.Fatal("registration failed", err)
	}
	ym, err := yamux.Server(websocket.NetConn(t.Context(), ws, websocket.MessageBinary), nil)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { ym.Close() })
	return hex.EncodeToString(ack)
}

func TestAccessAndStreamLimits(t *testing.T) {
	token := strings.Repeat("x", 20)
	key, _ := mldsa.GenerateKey(mldsa.MLDSA65())
	der, _ := x509.MarshalPKIXPublicKey(key.PublicKey())
	hash := sha256.Sum256(der)
	id := hex.EncodeToString(hash[:])
	for _, anonymous := range []bool{false, true} {
		cfg := Config{AllowAnonymous: anonymous, AccessTokens: map[string]string{"desk": token}, AllowedIDs: map[string]struct{}{id: {}}}
		if !anonymous {
			cfg.RateSourcePerMinute = 1
			cfg.MaxGlobalStreams = 1
		}
		r, srv, logs := newTestRelay(t, cfg)
		if registerDevice(t, srv, key, "", false) != id {
			t.Fatal("wrong fingerprint")
		}
		other, _ := mldsa.GenerateKey(mldsa.MLDSA65())
		registerDevice(t, srv, other, "", !anonymous)
		count := 10
		if anonymous {
			count = 1
		}
		for range count {
			k, _ := mldsa.GenerateKey(mldsa.MLDSA65())
			registerDevice(t, srv, k, token, false)
		}
		for i := 0; i < 17; i++ {
			client, resp, err := websocket.Dial(t.Context(), srv.URL+"/i/"+id+"/e2e", nil)
			if i == 8 && anonymous {
				if err == nil || resp == nil || resp.StatusCode != 503 {
					t.Fatal("missing stream cap")
				}
				break
			}
			if err != nil {
				t.Fatal(err)
			}
			t.Cleanup(func() { client.CloseNow() })
		}
		r.lifecycleMu.Lock()
		quota := r.public[id].quota
		n := len(r.public)
		r.lifecycleMu.Unlock()
		if anonymous {
			if quota == nil {
				t.Fatal("missing budget")
			}
			quota.mu.Lock()
			quota.bytes = 1 << 30
			quota.mu.Unlock()
			if quota.charge(t.Context(), 1) == nil {
				t.Fatal("quota bypass")
			}
			for range 30 {
				r.hsSource.allow("127.0.0.1")
			}
			resp, err := http.Get(srv.URL + tunnelConnectPath)
			if err != nil {
				t.Fatal(err)
			}
			resp.Body.Close()
			if resp.StatusCode != 429 {
				t.Fatal("missing handshake limit")
			}
		} else if quota != nil || r.usage != nil || r.hsSource != nil || n != 11 {
			t.Fatal("authenticated relay still metered or limited")
		}
		log := logs.String()
		if strings.Contains(log, token) || !strings.Contains(log, "token:desk") || !strings.Contains(log, "allowlist") {
			t.Fatal("incorrect auth logging")
		}
	}
}

// A canceled context makes any attempted bandwidth delay fail immediately.
func TestAuthenticatedWritesBypassShaping(t *testing.T) {
	ctx, cancel := context.WithCancel(t.Context())
	cancel()
	global := &budget{bps: 1}
	idle := time.NewTimer(time.Second)
	defer idle.Stop()
	writer := meteredWriter{ctx: ctx, dst: io.Discard, global: global, idle: idle}
	data := make([]byte, 1250000)
	if n, err := writer.Write(data); err != nil || n != len(data) || global.bytes != 0 {
		t.Fatal("unlimited traffic charged")
	}
	writer.quota = &budget{}
	if _, err := writer.Write(data); err != context.Canceled {
		t.Fatal("anonymous device bandwidth cap missing")
	}
	writer.quota = &budget{}
	if _, err := writer.Write(data[:2]); err != context.Canceled {
		t.Fatal("anonymous global bandwidth cap missing")
	}
}
