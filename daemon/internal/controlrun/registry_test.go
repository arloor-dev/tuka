package controlrun

import (
	"context"
	"errors"
	"testing"
	"time"
)

func TestTakeoverWaitsForCleanupAndBlocksNewRuns(t *testing.T) {
	r := New()
	l, err := r.Begin(context.Background(), "u", "s", "browser_agent", "Edge")
	if err != nil {
		t.Fatal(err)
	}
	l.PID(123)
	if r.Takeover("other", l.view.ID) {
		t.Fatal("cross-user takeover")
	}
	if !r.Takeover("u", l.view.ID) {
		t.Fatal("takeover failed")
	}
	if l.Context().Err() == nil {
		t.Fatal("run was not cancelled")
	}
	if r.Snapshot("u").Runs[0].Status != "stopping" {
		t.Fatal("premature handover")
	}
	if r.Resume() == nil {
		t.Fatal("resumed before cleanup")
	}
	if _, err = r.Begin(context.Background(), "u", "s", "computer_agent", "Finder"); !errors.Is(err, ErrHumanControl) {
		t.Fatal(err)
	}
	l.Finish(context.Canceled)
	if r.Snapshot("u").Runs[0].Status != "handed_over" {
		t.Fatal("handover missing")
	}
	if err = r.Resume(); err != nil {
		t.Fatal(err)
	}
	next, err := r.Begin(context.Background(), "u", "s", "computer_agent", "Finder")
	if err != nil {
		t.Fatal(err)
	}
	next.Finish(nil)
}
func TestSharedLaneAndQueuedCancellation(t *testing.T) {
	r := New()
	first, _ := r.Begin(context.Background(), "u", "s", "browser_agent", "Edge")
	ctx, cancel := context.WithCancel(context.Background())
	result := make(chan error, 1)
	go func() {
		l, err := r.Begin(ctx, "u", "s2", "computer_agent", "Finder")
		if l != nil {
			l.Finish(nil)
		}
		result <- err
	}()
	select {
	case <-result:
		t.Fatal("concurrent native/browser control")
	case <-time.After(20 * time.Millisecond):
	}
	cancel()
	select {
	case err := <-result:
		if err == nil {
			t.Fatal("missing cancellation")
		}
	case <-time.After(time.Second):
		t.Fatal("queued cancel stuck")
	}
	first.Finish(nil)
}
func TestFailedRevocationNeverReportsHandedOver(t *testing.T) {
	r := New()
	l, _ := r.Begin(context.Background(), "u", "s", "browser_agent", "Edge")
	r.Takeover("u", l.view.ID)
	l.CleanupFailed(errors.New("no ack"), nil)
	l.Finish(context.Canceled)
	if r.Snapshot("u").Runs[0].Status != "stop_failed" {
		t.Fatal(r.Snapshot("u"))
	}
	if r.Resume() == nil {
		t.Fatal("resumed with unknown browser state")
	}
}

func TestRetryStopRequiresOwnershipAndConfirmedCleanup(t *testing.T) {
	r := New()
	l, _ := r.Begin(context.Background(), "u", "s", "browser_agent", "Edge")
	r.Takeover("u", l.view.ID)
	attempts := 0
	l.CleanupFailed(errors.New("no ack"), func(context.Context) error {
		attempts++
		if attempts == 1 {
			return errors.New("still no ack")
		}
		return nil
	})
	l.Finish(context.Canceled)
	if attempted, _ := r.RetryStop(context.Background(), "other", l.view.ID); attempted {
		t.Fatal("another user retried cleanup")
	}
	if attempted, err := r.RetryStop(context.Background(), "u", l.view.ID); !attempted || err == nil || r.Resume() == nil {
		t.Fatal("failed cleanup must remain blocked")
	}
	if attempted, err := r.RetryStop(context.Background(), "u", l.view.ID); !attempted || err != nil {
		t.Fatalf("retry failed: %v", err)
	}
	snapshot := r.Snapshot("u")
	if !snapshot.HumanControl || snapshot.Runs[0].Status != "handed_over" || r.Resume() != nil {
		t.Fatal(snapshot)
	}
}
