package feishu

import (
	"context"
	"errors"
	"sync/atomic"
	"testing"
	"time"

	channeltypes "github.com/larksuite/oapi-sdk-go/v3/channel/types"
)

// blockingStartChannel mimics larkws.Client.Start, which blocks forever in
// `select {}` after connecting even when Stop closes the underlying socket.
type blockingStartChannel struct {
	channeltypes.Channel
	started   chan struct{}
	release   chan struct{}
	stopCalls atomic.Int32
}

func (c *blockingStartChannel) Start(_ context.Context) error {
	close(c.started)
	<-c.release
	return nil
}

func (c *blockingStartChannel) Stop(_ context.Context) error {
	c.stopCalls.Add(1)
	return nil
}

func TestPluginStopUnblocksBlockingSDKStartAndCancelsRuns(t *testing.T) {
	ch := &blockingStartChannel{
		started: make(chan struct{}),
		release: make(chan struct{}),
	}
	defer close(ch.release)

	runCanceled := make(chan struct{}, 1)
	p := &Plugin{
		channel: ch,
		runs: map[string]*activeRun{
			"user-1": {
				cancel: func() {
					select {
					case runCanceled <- struct{}{}:
					default:
					}
				},
			},
		},
	}

	startErr := make(chan error, 1)
	go func() {
		startErr <- p.Start(context.Background())
	}()

	select {
	case <-ch.started:
	case <-time.After(time.Second):
		t.Fatal("mock channel Start was not entered")
	}

	stopStart := time.Now()
	if err := p.Stop(context.Background()); err != nil {
		t.Fatalf("Stop returned error: %v", err)
	}

	select {
	case err := <-startErr:
		if err != nil {
			t.Fatalf("Start returned unexpected error after Stop: %v", err)
		}
	case <-time.After(500 * time.Millisecond):
		t.Fatal("Start stayed blocked after Stop despite closing channel")
	}

	if elapsed := time.Since(stopStart); elapsed > 500*time.Millisecond {
		t.Fatalf("Stop + Start exit took too long: %v", elapsed)
	}
	if got := ch.stopCalls.Load(); got != 1 {
		t.Fatalf("expected underlying channel Stop to run once, got %d", got)
	}
	select {
	case <-runCanceled:
	default:
		t.Fatal("expected Stop to cancel active Feishu runs")
	}
	if state, _ := p.Status(); state != "disconnected" {
		t.Fatalf("expected disconnected status, got %q", state)
	}

	// Second Stop must be idempotent and not call underlying channel Stop again.
	if err := p.Stop(context.Background()); err != nil {
		t.Fatalf("second Stop returned error: %v", err)
	}
	if got := ch.stopCalls.Load(); got != 1 {
		t.Fatalf("expected idempotent Stop, got %d underlying calls", got)
	}
}

func TestPluginContextCancelUnblocksBlockingSDKStart(t *testing.T) {
	ch := &blockingStartChannel{
		started: make(chan struct{}),
		release: make(chan struct{}),
	}
	defer close(ch.release)

	p := &Plugin{channel: ch}
	ctx, cancel := context.WithCancel(context.Background())
	startErr := make(chan error, 1)
	go func() {
		startErr <- p.Start(ctx)
	}()

	select {
	case <-ch.started:
	case <-time.After(time.Second):
		t.Fatal("mock channel Start was not entered")
	}

	cancel()
	select {
	case err := <-startErr:
		if !errors.Is(err, context.Canceled) {
			t.Fatalf("expected context.Canceled, got %v", err)
		}
	case <-time.After(500 * time.Millisecond):
		t.Fatal("Start stayed blocked after context cancellation")
	}
	if got := ch.stopCalls.Load(); got != 1 {
		t.Fatalf("expected underlying channel Stop to be invoked once on cancel, got %d", got)
	}
}
