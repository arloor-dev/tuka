// Package resilience provides provider-neutral reliability decorators for
// model backends.
package resilience

import (
	"context"
	"errors"
	"math/rand/v2"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
)

const (
	defaultMaxAttempts    = 3
	defaultInitialBackoff = time.Second
	defaultMaxBackoff     = 4 * time.Second
)

// RetryEvent describes a retry that will occur after Delay. Attempt is the
// failed attempt and NextAttempt is the attempt that will follow it.
type RetryEvent struct {
	Attempt     int
	NextAttempt int
	Delay       time.Duration
	Err         error
}

// RetryConfig controls bounded retries of transient provider failures.
// MaxAttempts includes the initial attempt. An established stream is retried
// only when it reports an explicitly retryable error; a response_reset event
// is emitted first so downstream preview consumers can discard that attempt.
type RetryConfig struct {
	MaxAttempts    int
	InitialBackoff time.Duration
	MaxBackoff     time.Duration
	// RateLimitMaxAttempts, RateLimitInitialBackoff, and RateLimitMaxBackoff
	// optionally override the retry budget and backoff window for
	// contracts.ErrRateLimited (HTTP 429). Zero values inherit the general
	// retry settings.
	RateLimitMaxAttempts    int
	RateLimitInitialBackoff time.Duration
	RateLimitMaxBackoff     time.Duration
	OnRetry                 func(RetryEvent)
	// Jitter returns an additional delay for a computed backoff. It exists so
	// callers and tests can override the default 0-25% random jitter.
	Jitter func(time.Duration) time.Duration
}

// RetryBackend retries only errors explicitly marked Retryable by the
// provider. Established streams use an explicit response_reset boundary, so
// replay is observable and cannot be mistaken for more deltas from the failed
// attempt.
type RetryBackend struct {
	backend tukamodel.LLMBackend
	cfg     RetryConfig
	sleep   func(context.Context, time.Duration) error
}

var _ tukamodel.LLMBackend = (*RetryBackend)(nil)

func NewRetryBackend(backend tukamodel.LLMBackend, cfg RetryConfig) (*RetryBackend, error) {
	if backend == nil {
		return nil, contracts.E(contracts.ErrInvalidArgument, "retry backend is required", nil)
	}
	if cfg.MaxAttempts <= 0 {
		cfg.MaxAttempts = defaultMaxAttempts
	}
	if cfg.InitialBackoff <= 0 {
		cfg.InitialBackoff = defaultInitialBackoff
	}
	if cfg.MaxBackoff <= 0 {
		cfg.MaxBackoff = defaultMaxBackoff
	}
	if cfg.MaxBackoff < cfg.InitialBackoff {
		return nil, contracts.E(contracts.ErrInvalidArgument, "retry max backoff must not be shorter than initial backoff", nil)
	}
	if cfg.RateLimitMaxAttempts <= 0 {
		cfg.RateLimitMaxAttempts = cfg.MaxAttempts
	}
	if cfg.RateLimitInitialBackoff <= 0 {
		cfg.RateLimitInitialBackoff = cfg.InitialBackoff
	}
	if cfg.RateLimitMaxBackoff <= 0 {
		cfg.RateLimitMaxBackoff = max(cfg.MaxBackoff, cfg.RateLimitInitialBackoff)
	}
	if cfg.RateLimitMaxBackoff < cfg.RateLimitInitialBackoff {
		return nil, contracts.E(contracts.ErrInvalidArgument, "rate limit retry max backoff must not be shorter than initial backoff", nil)
	}
	if cfg.Jitter == nil {
		cfg.Jitter = func(delay time.Duration) time.Duration {
			window := delay / 4
			if window <= 0 {
				return 0
			}
			return time.Duration(rand.Int64N(int64(window) + 1))
		}
	}
	return &RetryBackend{backend: backend, cfg: cfg, sleep: sleepContext}, nil
}

func (b *RetryBackend) ID() string                   { return b.backend.ID() }
func (b *RetryBackend) Kind() tukamodel.BackendKind  { return b.backend.Kind() }
func (b *RetryBackend) Unwrap() tukamodel.LLMBackend { return b.backend }

func (b *RetryBackend) DiscoverModels(ctx context.Context) ([]tukamodel.ModelDescriptor, error) {
	return b.backend.DiscoverModels(ctx)
}

func (b *RetryBackend) Capabilities(ctx context.Context, model string) (tukamodel.Capabilities, error) {
	return b.backend.Capabilities(ctx, model)
}

// PromptInput forwards provider-side prompt pruning through the retry wrapper.
func (b *RetryBackend) PromptInput(req tukamodel.Request) (tukamodel.Request, error) {
	if p, ok := b.backend.(tukamodel.PromptInputNormalizer); ok {
		return p.PromptInput(req)
	}
	return req, nil
}

func (b *RetryBackend) Stream(ctx context.Context, request tukamodel.Request) (tukamodel.EventStream, error) {
	stream, attempt, err := b.open(ctx, request, 1)
	if err != nil {
		return nil, err
	}
	return func(yield func(tukamodel.StreamEvent, error) bool) {
		current := stream
		currentAttempt := attempt
		for {
			var streamErr error
			for event, err := range current {
				if err != nil {
					streamErr = err
					break
				}
				if !yield(event, nil) {
					return
				}
			}
			if streamErr == nil {
				return
			}
			if contextErr := ctx.Err(); contextErr != nil {
				yield(tukamodel.StreamEvent{}, contracts.ContextError("model request", contextErr))
				return
			}
			if currentAttempt >= b.maxAttempts(streamErr) || !isRetryable(streamErr) {
				yield(tukamodel.StreamEvent{}, streamErr)
				return
			}
			if !yield(tukamodel.StreamEvent{
				Type: tukamodel.EventResponseReset, Attempt: currentAttempt,
			}, nil) {
				return
			}
			if waitErr := b.waitForRetry(ctx, currentAttempt, streamErr); waitErr != nil {
				yield(tukamodel.StreamEvent{}, waitErr)
				return
			}
			current, currentAttempt, streamErr = b.open(ctx, request, currentAttempt+1)
			if streamErr != nil {
				yield(tukamodel.StreamEvent{}, streamErr)
				return
			}
		}
	}, nil
}

// open establishes a provider stream, consuming the shared attempt budget for
// failures that happen before an EventStream is returned.
func (b *RetryBackend) open(ctx context.Context, request tukamodel.Request, firstAttempt int) (tukamodel.EventStream, int, error) {
	for attempt := firstAttempt; ; attempt++ {
		if contextErr := ctx.Err(); contextErr != nil {
			return nil, attempt, contracts.ContextError("model request", contextErr)
		}
		stream, err := b.backend.Stream(ctx, request)
		if err == nil {
			return stream, attempt, nil
		}
		if contextErr := ctx.Err(); contextErr != nil {
			return nil, attempt, contracts.ContextError("model request", contextErr)
		}
		if attempt >= b.maxAttempts(err) || !isRetryable(err) {
			return nil, attempt, err
		}

		if waitErr := b.waitForRetry(ctx, attempt, err); waitErr != nil {
			return nil, attempt, waitErr
		}
	}
}

func (b *RetryBackend) waitForRetry(ctx context.Context, failedAttempt int, err error) error {
	delay := b.backoff(failedAttempt, err)
	if retryAfter := retryAfter(err); retryAfter > delay {
		delay = retryAfter
	}
	if b.cfg.OnRetry != nil {
		b.cfg.OnRetry(RetryEvent{
			Attempt: failedAttempt, NextAttempt: failedAttempt + 1, Delay: delay, Err: err,
		})
	}
	if sleepErr := b.sleep(ctx, delay); sleepErr != nil {
		return contracts.ContextError("model retry backoff", sleepErr)
	}
	return nil
}

func (b *RetryBackend) maxAttempts(err error) int {
	if contracts.CodeOf(err) == contracts.ErrRateLimited {
		return b.cfg.RateLimitMaxAttempts
	}
	return b.cfg.MaxAttempts
}

func (b *RetryBackend) backoff(failedAttempt int, err error) time.Duration {
	initialBackoff := b.cfg.InitialBackoff
	maxBackoff := b.cfg.MaxBackoff
	if contracts.CodeOf(err) == contracts.ErrRateLimited {
		initialBackoff = b.cfg.RateLimitInitialBackoff
		maxBackoff = b.cfg.RateLimitMaxBackoff
	}
	delay := initialBackoff
	for step := 1; step < failedAttempt && delay < maxBackoff; step++ {
		if delay > maxBackoff/2 {
			delay = maxBackoff
			break
		}
		delay *= 2
	}
	if delay > maxBackoff {
		delay = maxBackoff
	}
	jitter := b.cfg.Jitter(delay)
	if jitter < 0 {
		jitter = 0
	}
	if jitter > maxBackoff-delay {
		jitter = maxBackoff - delay
	}
	return delay + jitter
}

func isRetryable(err error) bool {
	var providerErr *contracts.Error
	return errors.As(err, &providerErr) && providerErr.Retryable
}

func retryAfter(err error) time.Duration {
	var providerErr *contracts.Error
	if !errors.As(err, &providerErr) || providerErr.RetryAfter <= 0 {
		return 0
	}
	return providerErr.RetryAfter
}

func sleepContext(ctx context.Context, delay time.Duration) error {
	timer := time.NewTimer(delay)
	defer timer.Stop()
	select {
	case <-timer.C:
		return nil
	case <-ctx.Done():
		return ctx.Err()
	}
}
