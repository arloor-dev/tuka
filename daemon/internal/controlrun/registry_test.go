package controlrun

import (
	"context"
	"errors"
	"testing"
	"time"
)

func TestBrowserHandoverCancelsOnlyTheActiveBrowserRun(t *testing.T) {
	r := New()
	parent, cancel := context.WithTimeout(context.Background(), time.Second)
	defer cancel()
	browser, err := r.Begin(parent, "u", "s", "browser_agent", "Edge")
	if err != nil {
		t.Fatal(err)
	}
	browser.PID(123)

	next := make(chan *Lease, 1)
	go func() {
		lease, _ := r.Begin(parent, "u", "s2", "browser_agent", "Edge")
		next <- lease
	}()
	for len(r.Snapshot("u").Runs) < 2 {
		select {
		case <-parent.Done():
			t.Fatal("browser run failed to queue")
		case <-time.After(time.Millisecond):
		}
	}

	r.HandoverBrowser()
	if !errors.Is(context.Cause(browser.Context()), ErrBrowserHandedOver) || parent.Err() != nil {
		t.Fatal("handover must cancel only the browser run context")
	}
	runs := r.Snapshot("u").Runs
	if runs[0].Status != "handed_over" || runs[1].Status != "queued" {
		t.Fatalf("unexpected runs after handover: %+v", runs)
	}
	select {
	case <-next:
		t.Fatal("queued run acquired the slot before cleanup")
	default:
	}
	browser.Finish(nil)

	select {
	case lease := <-next:
		if lease == nil || lease.Context().Err() != nil {
			t.Fatal("queued browser task could not proceed")
		}
		lease.Finish(nil)
	case <-parent.Done():
		t.Fatal("queued run did not start")
	}
	computer, err := r.Begin(parent, "u", "s", "computer_agent", "Finder")
	if err != nil {
		t.Fatal(err)
	}
	r.HandoverBrowser()
	if computer.Context().Err() != nil {
		t.Fatal("page handover cancelled a computer run")
	}
	computer.Finish(nil)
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
