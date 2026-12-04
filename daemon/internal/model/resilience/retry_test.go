package resilience

import (
	"context"
	"errors"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	tukemodel "github.com/arloor/tuka/daemon/internal/model"
)

type retryFixtureBackend struct {
	failures     []error
	calls        int
	streamErr    error
	streamErrors []error
	streamEvents [][]tukemodel.StreamEvent
}

func (*retryFixtureBackend) ID() string                  { return "fixture" }
func (*retryFixtureBackend) Kind() tukemodel.BackendKind { return tukemodel.BackendLLM }
func (*retryFixtureBackend) DiscoverModels(context.Context) ([]tukemodel.ModelDescriptor, error) {
	return nil, nil
}
func (*retryFixtureBackend) Capabilities(context.Context, string) (tukemodel.Capabilities, error) {
	return tukemodel.Capabilities{}, nil
}
func (b *retryFixtureBackend) Stream(context.Context, tukemodel.Request) (tukemodel.EventStream, error) {
	b.calls++
	if len(b.failures) > 0 {
		err := b.failures[0]
		b.failures = b.failures[1:]
		return nil, err
	}
	var events []tukemodel.StreamEvent
	if len(b.streamEvents) > 0 {
		events = b.streamEvents[0]
		b.streamEvents = b.streamEvents[1:]
	}
	streamErr := b.streamErr
	if len(b.streamErrors) > 0 {
		streamErr = b.streamErrors[0]
		b.streamErrors = b.streamErrors[1:]
	}
	return func(yield func(tukemodel.StreamEvent, error) bool) {
		for _, event := range events {
			if !yield(event, nil) {
				return
			}
		}
		if streamErr != nil {
			yield(tukemodel.StreamEvent{}, streamErr)
			return
		}
		yield(tukemodel.StreamEvent{Type: tukemodel.EventResponseDone}, nil)
	}, nil
}

func retryableUnavailable() error {
	return &contracts.Error{Code: contracts.ErrUnavailable, Message: "temporary", Retryable: true}
}

func newTestRetryBackend(t *testing.T, backend tukemodel.LLMBackend, attempts int) (*RetryBackend, *[]time.Duration) {
	t.Helper()
	delays := &[]time.Duration{}
	retrying, err := NewRetryBackend(backend, RetryConfig{
		MaxAttempts: attempts, InitialBackoff: time.Second, MaxBackoff: 4 * time.Second,
		Jitter: func(time.Duration) time.Duration { return 0 },
	})
	if err != nil {
		t.Fatal(err)
	}
	retrying.sleep = func(_ context.Context, delay time.Duration) error {
		*delays = append(*delays, delay)
		return nil
	}
	return retrying, delays
}

func TestRetryBackendRetriesInitialRetryableFailures(t *testing.T) {
	fixture := &retryFixtureBackend{failures: []error{retryableUnavailable(), retryableUnavailable()}}
	retrying, delays := newTestRetryBackend(t, fixture, 3)
	var events []tukemodel.StreamEvent
	stream, err := retrying.Stream(context.Background(), tukemodel.Request{})
	if err != nil {
		t.Fatal(err)
	}
	for event, streamErr := range stream {
		if streamErr != nil {
			t.Fatal(streamErr)
		}
		events = append(events, event)
	}
	if fixture.calls != 3 || len(events) != 1 {
		t.Fatalf("calls=%d events=%v", fixture.calls, events)
	}
	if got := *delays; len(got) != 2 || got[0] != time.Second || got[1] != 2*time.Second {
		t.Fatalf("delays=%v", got)
	}
}

func TestRetryBackendStopsAfterConfiguredAttempts(t *testing.T) {
	fixture := &retryFixtureBackend{failures: []error{
		retryableUnavailable(), retryableUnavailable(), retryableUnavailable(),
	}}
	retrying, _ := newTestRetryBackend(t, fixture, 3)
	_, err := retrying.Stream(context.Background(), tukemodel.Request{})
	if !isRetryable(err) || fixture.calls != 3 {
		t.Fatalf("error=%v calls=%d", err, fixture.calls)
	}
}

func TestRetryBackendHonorsProviderRetryAfter(t *testing.T) {
	fixture := &retryFixtureBackend{failures: []error{&contracts.Error{
		Code: contracts.ErrRateLimited, Message: "slow down", Retryable: true, RetryAfter: 7 * time.Second,
	}}}
	retrying, delays := newTestRetryBackend(t, fixture, 2)
	if _, err := retrying.Stream(context.Background(), tukemodel.Request{}); err != nil {
		t.Fatal(err)
	}
	if got := *delays; len(got) != 1 || got[0] != 7*time.Second {
		t.Fatalf("delays=%v", got)
	}
}

func TestRetryBackendDoesNotRetryNonRetryableFailure(t *testing.T) {
	fixture := &retryFixtureBackend{failures: []error{
		contracts.E(contracts.ErrAuthRequired, "bad credential", nil),
	}}
	retrying, _ := newTestRetryBackend(t, fixture, 3)
	_, err := retrying.Stream(context.Background(), tukemodel.Request{})
	if contracts.CodeOf(err) != contracts.ErrAuthRequired || fixture.calls != 1 {
		t.Fatalf("error=%v calls=%d", err, fixture.calls)
	}
}

func TestRetryBackendResetsAndRetriesEstablishedStream(t *testing.T) {
	streamFailure := retryableUnavailable()
	fixture := &retryFixtureBackend{
		streamErrors: []error{streamFailure, nil},
		streamEvents: [][]tukemodel.StreamEvent{
			{{Type: tukemodel.EventTextDelta, Delta: "discard me"}},
			{{Type: tukemodel.EventTextDelta, Delta: "keep me"}},
		},
	}
	retrying, delays := newTestRetryBackend(t, fixture, 3)
	stream, err := retrying.Stream(context.Background(), tukemodel.Request{})
	if err != nil {
		t.Fatal(err)
	}
	var events []tukemodel.StreamEvent
	for event, streamErr := range stream {
		if streamErr != nil {
			t.Fatal(streamErr)
		}
		events = append(events, event)
	}
	if fixture.calls != 2 || len(events) != 4 || events[0].Delta != "discard me" ||
		events[1].Type != tukemodel.EventResponseReset || events[1].Attempt != 1 ||
		events[2].Delta != "keep me" || events[3].Type != tukemodel.EventResponseDone {
		t.Fatalf("calls=%d events=%#v", fixture.calls, events)
	}
	if got := *delays; len(got) != 1 || got[0] != time.Second {
		t.Fatalf("delays=%v", got)
	}
}

func TestRetryBackendDoesNotResetNonRetryableEstablishedStream(t *testing.T) {
	streamFailure := contracts.E(contracts.ErrInvalidArgument, "bad stream", nil)
	fixture := &retryFixtureBackend{streamErr: streamFailure}
	retrying, _ := newTestRetryBackend(t, fixture, 3)
	stream, err := retrying.Stream(context.Background(), tukemodel.Request{})
	if err != nil {
		t.Fatal(err)
	}
	var got error
	for event, streamErr := range stream {
		if event.Type == tukemodel.EventResponseReset {
			t.Fatal("non-retryable stream emitted reset")
		}
		got = streamErr
	}
	if !errors.Is(got, streamFailure) || fixture.calls != 1 {
		t.Fatalf("error=%v calls=%d", got, fixture.calls)
	}
}

func TestRetryBackendHonorsCancellationDuringBackoff(t *testing.T) {
	fixture := &retryFixtureBackend{failures: []error{retryableUnavailable()}}
	ctx, cancel := context.WithCancel(context.Background())
	retrying, err := NewRetryBackend(fixture, RetryConfig{
		MaxAttempts: 3, InitialBackoff: time.Second, MaxBackoff: 4 * time.Second,
		Jitter:  func(time.Duration) time.Duration { return 0 },
		OnRetry: func(RetryEvent) { cancel() },
	})
	if err != nil {
		t.Fatal(err)
	}
	_, err = retrying.Stream(ctx, tukemodel.Request{})
	if contracts.CodeOf(err) != contracts.ErrCancelled || fixture.calls != 1 {
		t.Fatalf("error=%v calls=%d", err, fixture.calls)
	}
}

func TestRetryBackendUsesRelaxedPolicyForRateLimitedFailures(t *testing.T) {
	rateLimited := func() error {
		return &contracts.Error{Code: contracts.ErrRateLimited, Message: "at capacity", Retryable: true}
	}
	fixture := &retryFixtureBackend{failures: []error{
		rateLimited(), rateLimited(), rateLimited(), rateLimited(), rateLimited(),
	}}
	var delays []time.Duration
	retrying, err := NewRetryBackend(fixture, RetryConfig{
		MaxAttempts:             3,
		InitialBackoff:          time.Second,
		MaxBackoff:              4 * time.Second,
		RateLimitMaxAttempts:    6,
		RateLimitInitialBackoff: 2 * time.Second,
		RateLimitMaxBackoff:     30 * time.Second,
		Jitter:                  func(time.Duration) time.Duration { return 0 },
	})
	if err != nil {
		t.Fatal(err)
	}
	retrying.sleep = func(_ context.Context, delay time.Duration) error {
		delays = append(delays, delay)
		return nil
	}

	stream, err := retrying.Stream(context.Background(), tukemodel.Request{})
	if err != nil {
		t.Fatal(err)
	}
	for _, streamErr := range stream {
		if streamErr != nil {
			t.Fatal(streamErr)
		}
	}
	if fixture.calls != 6 {
		t.Fatalf("calls = %d, want 6", fixture.calls)
	}
	wantDelays := []time.Duration{
		2 * time.Second,
		4 * time.Second,
		8 * time.Second,
		16 * time.Second,
		30 * time.Second,
	}
	if len(delays) != len(wantDelays) {
		t.Fatalf("delays = %v, want %v", delays, wantDelays)
	}
	for i := range wantDelays {
		if delays[i] != wantDelays[i] {
			t.Fatalf("delays[%d] = %v, want %v (all=%v)", i, delays[i], wantDelays[i], delays)
		}
	}
}

func TestRetryBackendRejectsInvalidRateLimitBackoff(t *testing.T) {
	_, err := NewRetryBackend(&retryFixtureBackend{}, RetryConfig{
		MaxAttempts:             3,
		InitialBackoff:          time.Second,
		MaxBackoff:              4 * time.Second,
		RateLimitInitialBackoff: 10 * time.Second,
		RateLimitMaxBackoff:     5 * time.Second,
	})
	if contracts.CodeOf(err) != contracts.ErrInvalidArgument {
		t.Fatalf("error = %v, want ErrInvalidArgument", err)
	}
}
