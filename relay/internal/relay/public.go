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
	"sync"
	"time"

	"github.com/coder/websocket"
	"github.com/hashicorp/yamux"
)

// Keep the rolling costs of an anonymous identity bounded, including reconnects.
type budget struct {
	mu      sync.Mutex
	expires time.Time
	bytes   int64
	bps     int64
	next    time.Time
}

func (b *budget) charge(ctx context.Context, n int) error {
	b.mu.Lock()
	now := time.Now()
	if !now.Before(b.expires) {
		b.expires = now.Add(24 * time.Hour)
		b.bytes = 0
	}
	b.bytes += int64(n)
	if b.bps == 0 && b.bytes > 1<<30 {
		b.mu.Unlock()
		return io.ErrClosedPipe
	}
	// Shared across both directions and all streams. Allow one second of burst.
	if floor := now.Add(-time.Second); b.next.Before(floor) {
		b.next = floor
	}
	rate := b.bps
	if rate == 0 {
		rate = 625000
	}
	b.next = b.next.Add(time.Second * time.Duration(n) / time.Duration(rate))
	delay := b.next.Sub(now)
	b.mu.Unlock()
	if delay > 0 {
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-time.After(delay):
		}
	}
	return nil
}

type meteredWriter struct {
	ctx    context.Context
	dst    io.Writer
	quota  *budget
	global *budget
	idle   *time.Timer
}

func (w meteredWriter) Write(p []byte) (int, error) {
	if err := w.quota.charge(w.ctx, len(p)); err != nil {
		return 0, err
	}
	if err := w.global.charge(w.ctx, len(p)); err != nil {
		return 0, err
	}
	w.idle.Reset(2 * time.Minute)
	return w.dst.Write(p)
}

func (r *Relay) handlePublic(w http.ResponseWriter, req *http.Request, path string) {
	if req.Method != "GET" || req.URL.RawQuery != "" || req.Header.Get("Authorization") != "" {
		http.NotFound(w, req)
		return
	}
	source := handshakeSourceIP(req, r.cfg.TrustProxy)
	if !r.hsSource.allow(source) || !r.hsGlobal.allow("global") {
		http.Error(w, "limited", 429)
		return
	}
	if path == "/tunnel/v2/connect" {
		if req.Header.Get("Origin") != "" || !tryAcquire(r.pending) {
			http.Error(w, "unavailable", 503)
			return
		}
		defer func() { <-r.pending }()
		r.register(w, req, source)
		return
	}
	id := strings.TrimSuffix(strings.TrimPrefix(path, "/i/"), "/e2e")
	if !ValidateSecret(id) {
		http.NotFound(w, req)
		return
	}
	r.lifecycleMu.Lock()
	s := r.public[id]
	if r.clients[source] >= 16 {
		r.lifecycleMu.Unlock()
		http.Error(w, "busy", 503)
		return
	}
	if s != nil {
		r.clients[source]++
	}
	r.lifecycleMu.Unlock()
	if s == nil {
		http.Error(w, "offline", 503)
		return
	}
	defer func() {
		r.lifecycleMu.Lock()
		r.clients[source]--
		if r.clients[source] == 0 {
			delete(r.clients, source)
		}
		r.lifecycleMu.Unlock()
	}()
	if !tryAcquire(r.globalSem) {
		http.Error(w, "busy", 503)
		return
	}
	defer func() { <-r.globalSem }()
	if !tryAcquire(s.instance.sem) {
		http.Error(w, "busy", 503)
		return
	}
	defer func() { <-s.instance.sem }()
	// Browsers may connect from any Tuka origin. No ambient credentials are used.
	ws, err := websocket.Accept(w, req, &websocket.AcceptOptions{InsecureSkipVerify: true, CompressionMode: websocket.CompressionDisabled})
	if err != nil {
		return
	}
	defer ws.CloseNow()
	ctx, cancel := context.WithCancel(s.ctx)
	defer cancel()
	conn := websocket.NetConn(ctx, ws, websocket.MessageBinary)
	ws.SetReadLimit(1 << 20)
	stream, err := s.openStream(ctx)
	if err != nil {
		return
	}
	defer stream.Close()
	// Limit stall time even for a client which never reads the TLS handshake.
	idle := time.AfterFunc(15*time.Second, cancel)
	defer idle.Stop()
	stop := context.AfterFunc(ctx, func() { ws.CloseNow(); stream.Close() })
	defer stop()
	done := make(chan struct{})
	go func() {
		defer close(done)
		io.Copy(meteredWriter{ctx, stream, s.quota, &r.egress, idle}, conn)
		cancel()
	}()
	io.Copy(meteredWriter{ctx, conn, s.quota, &r.egress, idle}, stream)
	cancel()
	<-done
}

func (r *Relay) register(w http.ResponseWriter, req *http.Request, source string) {
	ws, err := websocket.Accept(w, req, nil)
	if err != nil {
		return
	}
	accepted := false
	defer func() {
		if !accepted {
			ws.CloseNow()
		}
	}()
	ctx, cancel := context.WithTimeout(r.ctx, 5*time.Second)
	defer cancel()
	ws.SetReadLimit(256)
	nonce := make([]byte, 32)
	rand.Read(nonce)
	if ws.Write(ctx, websocket.MessageBinary, nonce) != nil {
		return
	}
	typ, proof, err := ws.Read(ctx)
	if err != nil || typ != websocket.MessageBinary || len(proof) <= 65 {
		return
	}
	x, y := elliptic.Unmarshal(elliptic.P256(), proof[:65])
	if x == nil {
		return
	}
	pub := &ecdsa.PublicKey{Curve: elliptic.P256(), X: x, Y: y}
	digest := sha256.Sum256(append([]byte("tuka-relay-auth-v2\x00"+strings.ToLower(req.Host)+"\x00"), nonce...))
	if !ecdsa.VerifyASN1(pub, digest[:], proof[65:]) {
		return
	}
	der, err := x509.MarshalPKIXPublicKey(pub)
	if err != nil {
		return
	}
	hash := sha256.Sum256(der)
	id := hex.EncodeToString(hash[:])
	if !r.hsInstance.allow(id) {
		return
	}

	sessionCtx, release := context.WithCancel(r.ctx)
	defer func() {
		if !accepted {
			release()
		}
	}()
	// Check capacity before acknowledging, then recheck when publishing the session.
	// Never hold the shared lock during I/O.
	r.lifecycleMu.Lock()
	if !r.hasCapacity(id, source) {
		r.lifecycleMu.Unlock()
		return
	}
	quota := r.usage[id]
	if quota == nil {
		if !r.enrollment.allow(source) {
			r.lifecycleMu.Unlock()
			return
		}
		if len(r.usage) >= 8192 {
			for k, b := range r.usage {
				if r.public[k] == nil {
					b.mu.Lock()
					expired := time.Now().After(b.expires)
					b.mu.Unlock()
					if expired {
						delete(r.usage, k)
					}
				}
			}
			if len(r.usage) >= 8192 {
				r.lifecycleMu.Unlock()
				return
			}
		}
		quota = &budget{expires: time.Now().Add(24 * time.Hour)}
		r.usage[id] = quota
	}
	r.lifecycleMu.Unlock()
	if ws.Write(ctx, websocket.MessageBinary, hash[:]) != nil {
		return
	}
	conn := websocket.NetConn(sessionCtx, ws, websocket.MessageBinary)
	ws.SetReadLimit(1 << 20)
	cfg := yamux.DefaultConfig()
	cfg.KeepAliveInterval = r.cfg.KeepAliveInterval
	cfg.MaxStreamWindowSize = r.cfg.StreamWindowSize
	cfg.LogOutput = io.Discard
	ym, err := yamux.Client(conn, cfg)
	if err != nil {
		return
	}
	inst := &instanceState{id: id, sem: make(chan struct{}, min(8, r.cfg.MaxStreamsPerInstance))}
	s := newSession(r, inst, ws, conn, ym, sessionCtx, release)
	s.source = source
	s.quota = quota
	r.lifecycleMu.Lock()
	if !r.hasCapacity(id, source) {
		r.lifecycleMu.Unlock()
		s.close()
		return
	}
	old := r.public[id]
	r.public[id] = s
	r.wg.Add(1)
	accepted = true
	r.lifecycleMu.Unlock()
	if old != nil {
		old.close()
	}
	go r.superviseSession(s)
}

// Caller holds lifecycleMu. A reconnect replaces the previous session.
func (r *Relay) hasCapacity(id, source string) bool {
	if r.shuttingDown.Load() || (r.public[id] == nil && len(r.public) >= 512) {
		return false
	}
	count := 0
	for key, other := range r.public {
		if key != id && other.source == source {
			count++
		}
	}
	return count < 10
}
