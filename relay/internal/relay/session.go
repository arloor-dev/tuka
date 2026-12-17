package relay

import (
	"context"
	"errors"
	"net"
	"sync"

	"github.com/coder/websocket"
	"github.com/hashicorp/yamux"
)

var (
	errOpenStreamTimeout = errors.New("relay: open stream timeout")
	errOpenStreamLimit   = errors.New("relay: too many pending stream opens")
)

type session struct {
	source  string
	quota   *budget
	relay   *Relay
	id      string
	sem     chan struct{}
	ctx     context.Context
	cancel  context.CancelFunc
	ws      *websocket.Conn
	netConn net.Conn
	ymx     *yamux.Session

	openSem   chan struct{}
	closeOnce sync.Once
}

// openStream opens one yamux stream with bounded waiting and cleans up late
// streams if the wait context expires or the request is canceled. The pending
// open semaphore permit is owned by the worker until OpenStream actually returns.
func (s *session) openStream(ctx context.Context) (net.Conn, error) {
	if s.openSem != nil && !tryAcquire(s.openSem) {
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
		if s.openSem != nil {
			defer func() { <-s.openSem }()
		}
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
	})
}
