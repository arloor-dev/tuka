package providerhttp

import (
	"context"
	"io"
	"sync"
	"time"
)

// NewIdleContext cancels after timeout without activity. Call stop when the
// request ends to release the timer and the parent cancellation callback.
func NewIdleContext(parent context.Context, timeout time.Duration) (context.Context, func(), func()) {
	if timeout <= 0 {
		return parent, func() {}, func() {}
	}

	base, cancel := context.WithCancelCause(context.WithoutCancel(parent))
	ctx := &idleContext{
		Context:  base,
		parent:   parent,
		cancel:   cancel,
		done:     make(chan struct{}),
		deadline: time.Now().Add(timeout),
	}
	ctx.mu.Lock()
	ctx.timer = time.AfterFunc(time.Until(ctx.deadline), func() {
		ctx.mu.Lock()
		defer ctx.mu.Unlock()
		if ctx.err != nil {
			return
		}
		// A callback already queued before touch may still run.
		if remaining := time.Until(ctx.deadline); remaining > 0 {
			ctx.timer.Reset(remaining)
			return
		}
		ctx.finish(context.DeadlineExceeded)
	})
	ctx.detach = context.AfterFunc(parent, func() {
		ctx.mu.Lock()
		defer ctx.mu.Unlock()
		ctx.finish(parent.Err())
	})
	if err := parent.Err(); err != nil {
		ctx.finish(err)
	}
	ctx.mu.Unlock()

	touch := func() {
		ctx.mu.Lock()
		defer ctx.mu.Unlock()
		if ctx.err == nil {
			ctx.deadline = time.Now().Add(timeout)
			ctx.timer.Reset(time.Until(ctx.deadline))
		}
	}
	stop := func() {
		ctx.mu.Lock()
		defer ctx.mu.Unlock()
		ctx.finish(context.Canceled)
	}
	return ctx, touch, stop
}

type idleContext struct {
	context.Context
	mu       sync.Mutex
	parent   context.Context
	cancel   context.CancelCauseFunc
	done     chan struct{}
	deadline time.Time
	err      error
	timer    *time.Timer
	detach   func() bool
}

// finish is called with mu held.
func (ctx *idleContext) finish(err error) {
	if ctx.err != nil {
		return
	}
	cause := err
	if parentErr := ctx.parent.Err(); parentErr != nil {
		err = parentErr
		cause = context.Cause(ctx.parent)
	}
	ctx.err = err
	ctx.timer.Stop()
	ctx.detach()
	ctx.cancel(cause)
	close(ctx.done)
}

func (ctx *idleContext) Deadline() (time.Time, bool) {
	ctx.mu.Lock()
	deadline := ctx.deadline
	ctx.mu.Unlock()
	if parentDeadline, ok := ctx.parent.Deadline(); ok && parentDeadline.Before(deadline) {
		return parentDeadline, true
	}
	return deadline, true
}

// Use a separate Done channel so child contexts propagate Err() from
// idleContext while Value still exposes the inner cancellation cause.
func (ctx *idleContext) Done() <-chan struct{} { return ctx.done }

func (ctx *idleContext) Err() error {
	ctx.mu.Lock()
	defer ctx.mu.Unlock()
	return ctx.err
}

// WrapActivityReadCloser reports activity on every read that returns bytes.
func WrapActivityReadCloser(body io.ReadCloser, touch func()) io.ReadCloser {
	if body == nil || touch == nil {
		return body
	}
	return &activityReadCloser{ReadCloser: body, touch: touch}
}

type activityReadCloser struct {
	io.ReadCloser
	touch func()
}

func (r *activityReadCloser) Read(p []byte) (int, error) {
	n, err := r.ReadCloser.Read(p)
	if n > 0 {
		r.touch()
	}
	return n, err
}
