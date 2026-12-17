package relay

import (
	"context"
	"crypto/sha256"
	"errors"
	"io"
	"log"
	"net"
	"net/http"
	"net/http/httputil"
	"strings"
	"sync"
	"time"

	"github.com/coder/websocket"
	"github.com/hashicorp/yamux"
)

var (
	errOpenStreamTimeout = errors.New("relay: open stream timeout")
	errOpenStreamLimit   = errors.New("relay: too many pending stream opens")
	errBodyTooLarge      = errors.New("relay: request body too large")
	errBodyTimeout       = errors.New("relay: request body read timeout")
)

type session struct {
	source   string
	quota    *budget
	relay    *Relay
	instance *instanceState
	ctx      context.Context
	cancel   context.CancelFunc
	ws       *websocket.Conn
	netConn  net.Conn
	ymx      *yamux.Session

	openSem   chan struct{}
	normalTr  *http.Transport
	longTr    *http.Transport
	proxy     *httputil.ReverseProxy
	closeOnce sync.Once
	closed    chan struct{}
}

func newSession(r *Relay, inst *instanceState, ws *websocket.Conn, netConn net.Conn, ymx *yamux.Session, ctx context.Context, cancel context.CancelFunc) *session {
	s := &session{
		relay:    r,
		instance: inst,
		ctx:      ctx,
		cancel:   cancel,
		ws:       ws,
		netConn:  netConn,
		ymx:      ymx,
		openSem:  make(chan struct{}, r.cfg.MaxOpenWait),
		closed:   make(chan struct{}),
	}
	dial := func(ctx context.Context, _, _ string) (net.Conn, error) {
		return s.openStream(ctx)
	}
	s.normalTr = &http.Transport{
		Proxy:                  nil,
		DialContext:            dial,
		DisableKeepAlives:      true,
		DisableCompression:     true,
		ResponseHeaderTimeout:  r.cfg.ResponseHeaderTimeout,
		ForceAttemptHTTP2:      false,
		ExpectContinueTimeout:  time.Second,
		MaxResponseHeaderBytes: 1 << 20,
		IdleConnTimeout:        0,
	}
	s.longTr = s.normalTr.Clone()
	s.longTr.ResponseHeaderTimeout = r.cfg.LongResponseHeaderTimeout

	rp := &httputil.ReverseProxy{
		Rewrite: func(pr *httputil.ProxyRequest) {
			pr.Out.URL.Scheme = "http"
			pr.Out.URL.Host = "tuka-upstream"
			pr.Out.Host = pr.In.Host
			// ReverseProxy sanitizes certain query forms before Rewrite; restore
			// the inbound raw query byte-for-byte.
			pr.Out.URL.RawQuery = pr.In.URL.RawQuery
		},
		Transport: &routingTransport{
			normal: s.normalTr,
			long:   s.longTr,
		},
		FlushInterval: -1,
		ErrorHandler:  r.handleProxyError,
		ErrorLog:      log.New(io.Discard, "", 0),
	}
	s.proxy = rp
	return s
}

// openStream opens one yamux stream with bounded waiting and cleans up late
// streams if the wait context expires or the request is canceled. The pending
// open semaphore permit is owned by the worker until OpenStream actually returns.
func (s *session) openStream(ctx context.Context) (net.Conn, error) {
	select {
	case s.openSem <- struct{}{}:
	default:
		return nil, errOpenStreamLimit
	}

	timeout := s.relay.cfg.OpenStreamTimeout
	waitCtx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()

	type result struct {
		conn net.Conn
		err  error
	}
	ch := make(chan result)
	go func() {
		defer func() { <-s.openSem }()
		conn, err := s.ymx.OpenStream()
		if err != nil {
			select {
			case ch <- result{err: err}:
			case <-waitCtx.Done():
			}
			return
		}
		select {
		case ch <- result{conn: conn}:
		case <-waitCtx.Done():
			_ = conn.Close()
		}
	}()

	select {
	case res := <-ch:
		if waitCtx.Err() != nil {
			if res.conn != nil {
				_ = res.conn.Close()
			}
			if errors.Is(waitCtx.Err(), context.DeadlineExceeded) {
				return nil, errOpenStreamTimeout
			}
			return nil, waitCtx.Err()
		}
		return res.conn, res.err
	case <-waitCtx.Done():
		if errors.Is(waitCtx.Err(), context.DeadlineExceeded) {
			return nil, errOpenStreamTimeout
		}
		return nil, waitCtx.Err()
	}
}

func (s *session) close() {
	s.closeOnce.Do(func() {
		close(s.closed)
		if s.cancel != nil {
			s.cancel()
		}
		// Close the WebSocket immediately before closing yamux/netConn so a
		// graceful close handshake cannot block teardown beyond the budget.
		if s.ws != nil {
			_ = s.ws.CloseNow()
		}
		if s.ymx != nil {
			_ = s.ymx.Close()
		}
		if s.netConn != nil {
			_ = s.netConn.Close()
		}
		if s.normalTr != nil {
			s.normalTr.CloseIdleConnections()
		}
		if s.longTr != nil {
			s.longTr.CloseIdleConnections()
		}
	})
}

type routingTransport struct {
	normal http.RoundTripper
	long   http.RoundTripper
}

func (rt *routingTransport) RoundTrip(req *http.Request) (*http.Response, error) {
	if isLongRequest(req) {
		return rt.long.RoundTrip(req)
	}
	return rt.normal.RoundTrip(req)
}

// isLongRequest selects the 5-minute response-header timeout for uploads and
// long-running operations while keeping ordinary requests on 60 seconds.
func isLongRequest(req *http.Request) bool {
	switch req.Method {
	case http.MethodGet, http.MethodHead, http.MethodOptions:
		return strings.HasSuffix(req.URL.Path, "/export")
	default:
		return true
	}
}

func secretHash(secret string) [sha256.Size]byte {
	return sha256.Sum256([]byte(secret))
}
