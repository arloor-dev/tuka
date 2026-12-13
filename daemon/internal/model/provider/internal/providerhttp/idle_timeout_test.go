package providerhttp

import (
	"context"
	"errors"
	"io"
	"strings"
	"sync"
	"testing"
	"testing/synctest"
	"time"
)

func TestIdleContextExtendsDeadlineOnReads(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		const timeout = time.Second
		started := time.Now()
		ctx, touch, stop := NewIdleContext(t.Context(), timeout)
		defer stop()
		child, cancel := context.WithCancel(ctx)
		defer cancel()
		if deadline, ok := ctx.Deadline(); !ok || !deadline.Equal(started.Add(timeout)) {
			t.Fatalf("initial deadline = %v, %v", deadline, ok)
		}
		body := WrapActivityReadCloser(io.NopCloser(strings.NewReader("ab")), touch)
		defer func() { _ = body.Close() }()
		for range 2 {
			time.Sleep(750 * time.Millisecond)
			if _, err := body.Read(make([]byte, 1)); err != nil {
				t.Fatal(err)
			}
			if deadline, _ := ctx.Deadline(); !deadline.Equal(time.Now().Add(timeout)) || ctx.Err() != nil {
				t.Fatalf("deadline = %v, error = %v", deadline, ctx.Err())
			}
		}
		time.Sleep(750 * time.Millisecond)
		if _, err := body.Read(make([]byte, 1)); !errors.Is(err, io.EOF) {
			t.Fatalf("read error = %v", err)
		}
		<-ctx.Done()
		if ctx.Err() != context.DeadlineExceeded || context.Cause(ctx) != context.DeadlineExceeded {
			t.Fatalf("error = %v, cause = %v", ctx.Err(), context.Cause(ctx))
		}
		<-child.Done()
		if child.Err() != context.DeadlineExceeded {
			t.Fatalf("child error = %v", child.Err())
		}
		if elapsed := time.Since(started); elapsed != 2500*time.Millisecond {
			t.Fatalf("expired after %v", elapsed)
		}
	})
}

func TestIdleContextParentCancellationAndStop(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		parent, cancel := context.WithCancelCause(t.Context())
		ctx, _, stop := NewIdleContext(parent, time.Minute)
		defer stop()
		cause := errors.New("parent stopped")
		cancel(cause)
		<-ctx.Done()
		if ctx.Err() != context.Canceled || context.Cause(ctx) != cause {
			t.Fatalf("error = %v, cause = %v", ctx.Err(), context.Cause(ctx))
		}
		ctx, _, stop = NewIdleContext(parent, time.Minute)
		defer stop()
		if ctx.Err() != context.Canceled {
			t.Fatalf("already cancelled parent: error = %v", ctx.Err())
		}

		parent, cancelDeadline := context.WithTimeout(t.Context(), time.Second)
		defer cancelDeadline()
		parentDeadline, _ := parent.Deadline()
		deadlineCtx, _, stopDeadline := NewIdleContext(parent, time.Minute)
		defer stopDeadline()
		if got, ok := deadlineCtx.Deadline(); !ok || !got.Equal(parentDeadline) {
			t.Fatalf("clamped deadline = %v (%v), want %v", got, ok, parentDeadline)
		}
		<-deadlineCtx.Done()
		if deadlineCtx.Err() != context.DeadlineExceeded {
			t.Fatalf("parent deadline: error = %v", deadlineCtx.Err())
		}

		ctx, touch, stop := NewIdleContext(t.Context(), time.Second)
		var calls sync.WaitGroup
		calls.Go(touch)
		calls.Go(stop)
		calls.Wait()
		deadline, _ := ctx.Deadline()
		touch()
		stop()
		time.Sleep(2 * time.Second)
		if after, _ := ctx.Deadline(); !after.Equal(deadline) || ctx.Err() != context.Canceled {
			t.Fatalf("stopped context renewed or changed error: %v, %v", after, ctx.Err())
		}
	})
}

func TestIdleTimeoutDisabled(t *testing.T) {
	parent := t.Context()
	ctx, touch, stop := NewIdleContext(parent, 0)
	touch()
	stop()
	body := io.NopCloser(strings.NewReader("body"))
	defer func() { _ = body.Close() }()
	if ctx != parent || WrapActivityReadCloser(body, nil) != body || WrapActivityReadCloser(nil, touch) != nil {
		t.Fatal("disabled timeout or activity wrapper changed its input")
	}
}
