package main

import (
	"context"
	"crypto/ed25519"
	"crypto/rand"
	"crypto/tls"
	"crypto/x509"
	"encoding/pem"
	"io"
	"log"
	"log/slog"
	"math/big"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/relay/internal/relay"
	"github.com/coder/websocket"
)

func TestRelayTLSRotation(t *testing.T) {
	const name = "relay.example"
	dir := t.TempDir()
	certFile := filepath.Join(dir, "fullchain.cer")
	keyFile := filepath.Join(dir, "key")
	t.Setenv("TUKA_RELAY_TLS_SERVER_NAME", name)
	t.Setenv("TUKA_RELAY_TLS_CERT_FILE", certFile)
	t.Setenv("TUKA_RELAY_TLS_KEY_FILE", keyFile)
	logger := slog.New(slog.DiscardHandler)
	const interval = 10 * time.Millisecond
	if _, err := relayTLS(t.Context(), logger, interval); err == nil {
		t.Fatal("started without a certificate")
	}

	roots := x509.NewCertPool()
	issue := func(serial int64, dns string, expiry time.Time) ([]byte, []byte) {
		t.Helper()
		pub, key, err := ed25519.GenerateKey(rand.Reader)
		if err != nil {
			t.Fatal(err)
		}
		template := &x509.Certificate{
			SerialNumber: big.NewInt(serial), DNSNames: []string{dns},
			NotBefore: time.Now().Add(-time.Hour), NotAfter: expiry,
		}
		der, err := x509.CreateCertificate(rand.Reader, template, template, pub, key)
		if err != nil {
			t.Fatal(err)
		}
		keyDER, err := x509.MarshalPKCS8PrivateKey(key)
		if err != nil {
			t.Fatal(err)
		}
		cert := pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der})
		roots.AppendCertsFromPEM(cert)
		return cert, pem.EncodeToMemory(&pem.Block{Type: "PRIVATE KEY", Bytes: keyDER})
	}
	replace := func(cert, key []byte) {
		t.Helper()
		if err := os.WriteFile(certFile+".new", cert, 0600); err != nil {
			t.Fatal(err)
		}
		if err := os.Rename(certFile+".new", certFile); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(keyFile, key, 0600); err != nil {
			t.Fatal(err)
		}
	}
	expiry := time.Now().Add(time.Hour)
	first, key1 := issue(1, name, expiry)
	second, key2 := issue(2, name, expiry)
	replace(issue(3, "other.example", expiry))
	if _, err := relayTLS(t.Context(), logger, interval); err == nil {
		t.Fatal("accepted wrong hostname")
	}
	replace(issue(4, name, time.Now().Add(-time.Minute)))
	if _, err := relayTLS(t.Context(), logger, interval); err == nil {
		t.Fatal("accepted expired certificate")
	}

	replace(first, key1)
	config, err := relayTLS(t.Context(), logger, interval)
	if err != nil {
		t.Fatal(err)
	}
	secret := strings.Repeat("b", 64)
	r, err := relay.New(t.Context(), relay.Config{Logger: logger, AccessTokens: map[string]string{"desk": secret}})
	if err != nil {
		t.Fatal(err)
	}
	defer r.Shutdown(t.Context())
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	srv := &http.Server{TLSConfig: config, Handler: r.Handler(), ErrorLog: log.New(io.Discard, "", 0)}
	defer srv.Close()
	go srv.ServeTLS(ln, "", "")
	client := &http.Client{Timeout: 3 * time.Second, Transport: &http.Transport{
		TLSClientConfig: &tls.Config{ServerName: name, RootCAs: roots}, DisableKeepAlives: true,
	}}
	addr := ln.Addr().String()
	if c, err := tls.Dial("tcp", addr, &tls.Config{ServerName: name, RootCAs: roots, MaxVersion: tls.VersionTLS12}); err == nil {
		c.Close()
		t.Fatal("legacy TLS accepted")
	}
	resp, err := client.Get("http://" + addr + "/_relay/healthz")
	if err == nil {
		resp.Body.Close()
		if resp.StatusCode != http.StatusBadRequest {
			t.Fatalf("plaintext returned %s", resp.Status)
		}
	}
	serial := func() int64 {
		t.Helper()
		res, err := client.Get("https://" + addr + "/_relay/healthz")
		if err != nil {
			t.Fatal(err)
		}
		defer res.Body.Close()
		if res.StatusCode != http.StatusOK {
			t.Fatal(res.Status)
		}
		return res.TLS.PeerCertificates[0].SerialNumber.Int64()
	}
	if serial() != 1 {
		t.Fatal("wrong initial certificate")
	}
	ctx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
	defer cancel()
	ws, _, err := websocket.Dial(ctx, "wss://"+addr+"/tunnel/v3/connect", &websocket.DialOptions{
		HTTPClient: client,
		HTTPHeader: http.Header{"Authorization": {"Bearer " + secret}},
	})
	if err != nil {
		t.Fatal(err)
	}
	defer ws.CloseNow()
	if _, nonce, err := ws.Read(ctx); err != nil || len(nonce) != 32 {
		t.Fatal("missing challenge", err)
	}
	ws.CloseRead(ctx)
	replace(second, key1)
	time.Sleep(5 * interval)
	if serial() != 1 {
		t.Fatal("bad key displaced working certificate")
	}
	replace(second, key2)
	for serial() != 2 {
		select {
		case <-ctx.Done():
			t.Fatal("new certificate was not loaded")
		case <-time.After(interval):
		}
	}
	if err := ws.Ping(ctx); err != nil {
		t.Fatalf("existing WSS tunnel interrupted by reload: %v", err)
	}
}
