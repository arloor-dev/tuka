package tunnel

import (
	"context"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/sha256"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/hex"
	"errors"
	"net/url"
	"strings"
	"time"

	"github.com/arloor/tuka/daemon/internal/localsettings"
	"github.com/coder/websocket"
)

// DeviceIDKey identifies the pinned TLS listener independently of request headers.
type DeviceIDKey struct{}

// A single, fixed-format signature domain. The peer controls only the final
// 32 bytes. Never expose an arbitrary signing operation to the outer relay.
func authenticateDevice(parent context.Context, ws *websocket.Conn, cfg localsettings.TunnelConfig) (*tls.Config, error) {
	key, id, err := cfg.DeviceKey()
	if err != nil {
		return nil, err
	}
	relayURL, err := localsettings.NormalizeTunnelRelayURL(cfg.RelayURL)
	if err != nil {
		return nil, err
	}
	u, err := url.Parse(relayURL)
	if err != nil {
		return nil, err
	}
	ctx, cancel := context.WithTimeout(parent, handshakeTimeout)
	defer cancel()
	ws.SetReadLimit(256)
	typ, nonce, err := ws.Read(ctx)
	if err != nil || typ != websocket.MessageBinary || len(nonce) != 32 {
		return nil, errors.New("invalid relay challenge")
	}
	digest := sha256.Sum256(append([]byte("tuka-relay-auth-v2\x00"+strings.ToLower(u.Host)+"\x00"), nonce...))
	sig, err := ecdsa.SignASN1(rand.Reader, key, digest[:])
	if err != nil {
		return nil, err
	}
	pub := elliptic.Marshal(key.Curve, key.X, key.Y)
	if err = ws.Write(ctx, websocket.MessageBinary, append(pub, sig...)); err != nil {
		return nil, err
	}
	typ, ack, err := ws.Read(ctx)
	if err != nil || typ != websocket.MessageBinary || hex.EncodeToString(ack) != id {
		return nil, errors.New("relay registration rejected")
	}

	now := time.Now()
	leaf := &x509.Certificate{
		Subject:     pkix.Name{CommonName: "tuka.invalid"},
		DNSNames:    []string{"tuka.invalid"},
		NotBefore:   now.Add(-24 * time.Hour),
		NotAfter:    now.AddDate(1, 0, 0),
		KeyUsage:    x509.KeyUsageDigitalSignature,
		ExtKeyUsage: []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth},
	}
	der, err := x509.CreateCertificate(rand.Reader, leaf, leaf, &key.PublicKey, key)
	if err != nil {
		return nil, err
	}
	return &tls.Config{MinVersion: tls.VersionTLS13, Certificates: []tls.Certificate{{Certificate: [][]byte{der}, PrivateKey: key}}}, nil
}
