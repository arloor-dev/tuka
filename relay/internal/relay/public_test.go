package relay

import (
	"context"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/sha256"
	"crypto/x509"
	"encoding/hex"
	"io"
	"net/http"
	"strings"
	"testing"
	"time"

	"github.com/coder/websocket"
	"github.com/hashicorp/yamux"
)

func TestPublicProofAndBridge(t *testing.T) {
	if _, err := ConfigFromEnv(func(string) string { return "" }, nil); err != nil {
		t.Fatal(err)
	}
	_, srv, _ := newTestRelay(t, func(cfg *Config) { cfg.Instances = nil })
	ctx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
	defer cancel()
	base := "ws" + strings.TrimPrefix(srv.URL, "http")
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	der, _ := x509.MarshalPKIXPublicKey(&key.PublicKey)
	hash := sha256.Sum256(der)
	id := hex.EncodeToString(hash[:])
	ws, _, err := websocket.Dial(ctx, base+"/tunnel/v2/connect", nil)
	if err != nil {
		t.Fatal(err)
	}
	defer ws.CloseNow()
	_, nonce, err := ws.Read(ctx)
	if err != nil {
		t.Fatal(err)
	}
	digest := sha256.Sum256(append([]byte("tuka-relay-auth-v2\x00"+srv.Listener.Addr().String()+"\x00"), nonce...))
	sig, _ := ecdsa.SignASN1(rand.Reader, key, digest[:])
	proof := append(elliptic.Marshal(key.Curve, key.X, key.Y), sig...)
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
	replay, _, err := websocket.Dial(ctx, base+"/tunnel/v2/connect", nil)
	if err != nil {
		t.Fatal(err)
	}
	defer replay.CloseNow()
	replay.Read(ctx)
	replay.Write(ctx, websocket.MessageBinary, proof)
	if _, _, err := replay.Read(ctx); err == nil || ctx.Err() != nil {
		t.Fatal("proof replay not rejected")
	}
	client, _, err := websocket.Dial(ctx, base+"/i/"+id+"/e2e", nil)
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
		t.Fatal("v2 routes exposed as plain HTTP")
	}
}
func TestPublicBudgetAndPrivateMode(t *testing.T) {
	b := budget{expires: time.Now().Add(time.Hour), bytes: 1 << 30}
	if b.charge(t.Context(), 1) == nil {
		t.Fatal("quota bypass")
	}
	_, srv, _ := newTestRelay(t, nil)
	resp, err := http.Get(srv.URL + "/tunnel/v2/connect")
	if err != nil {
		t.Fatal(err)
	}
	resp.Body.Close()
	if resp.StatusCode != 404 {
		t.Fatal("legacy allowlist became public")
	}
}
