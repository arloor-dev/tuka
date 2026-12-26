package controlrun

import (
	"context"
	"errors"
	"strconv"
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
	browser.Running()

	computer, err := r.Begin(parent, "u", "desktop", "computer_agent", "Finder")
	if err != nil {
		t.Fatal(err)
	}
	defer computer.Finish(nil)

	next := make(chan *Lease, 1)
	go func() {
		lease, _ := r.Begin(parent, "u", "s2", "browser_agent", "Edge")
		next <- lease
	}()
	for len(r.Snapshot("u").Runs) < 3 {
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
	if runs[0].Status != "handed_over" || runs[2].Status != "queued" {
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
	if computer.Context().Err() != nil {
		t.Fatal("page handover cancelled a computer run")
	}
}

func TestOrdinaryDesktopRunsAlongsideBrowser(t *testing.T) {
	r := New()
	ctx, cancel := context.WithTimeout(context.Background(), time.Second)
	defer cancel()
	browser, err := r.Begin(ctx, "u", "browser", "browser_agent", "Edge")
	if err != nil {
		t.Fatal(err)
	}
	defer browser.Finish(nil)

	for _, target := range []string{"", "Finder", "tuka", "Knowledge", "Chromebook"} {
		computer, err := r.BeginWithObserver(ctx, "u", "computer", "computer_agent", target, func(blocker View) {
			t.Errorf("target %q unexpectedly queued behind %+v", target, blocker)
		})
		if err != nil {
			t.Fatalf("target %q: %v", target, err)
		}
		computer.Finish(nil)
	}
}

func TestQueuedCancellation(t *testing.T) {
	for _, tc := range []struct {
		firstKind, waitingKind, target string
	}{
		{"browser_agent", "browser_agent", ""},
		{"computer_agent", "computer_agent", "Finder"},
		{"browser_agent", "computer_agent", "Microsoft Edge"},
		{"browser_agent", "computer_agent", "Edge浏览器"},
		{"browser_agent", "computer_agent", "Google Chrome"},
		{"browser_agent", "computer_agent", "chromium"},
		{"browser_agent", "computer_agent", "apps/MSedge.exe"},
		{"computer_agent", "browser_agent", "CHROME"},
	} {
		t.Run(tc.firstKind+"/"+tc.waitingKind+"/"+tc.target, func(t *testing.T) {
			r := New()
			parent, stop := context.WithTimeout(context.Background(), time.Second)
			defer stop()
			first, err := r.Begin(parent, "u", "first", tc.firstKind, tc.target)
			if err != nil {
				t.Fatal(err)
			}
			defer first.Finish(nil)

			ctx, cancel := context.WithCancel(parent)
			defer cancel()
			queued := make(chan View, 1)
			result := make(chan error, 1)
			go func() {
				l, err := r.BeginWithObserver(ctx, "u", "waiting", tc.waitingKind, tc.target, func(blocker View) {
					// Snapshot also takes the registry mutex.
					r.Snapshot("u")
					queued <- blocker
				})
				if l != nil {
					l.Finish(nil)
				}
				result <- err
			}()
			select {
			case blocker := <-queued:
				if blocker.Kind != tc.firstKind || blocker.SessionID != "first" || blocker.Status != "preparing" {
					t.Fatalf("unexpected blocker: %+v", blocker)
				}
			case <-parent.Done():
				t.Fatal("missing queue notification")
			}
			select {
			case err := <-result:
				t.Fatalf("waiter exited before cancellation: %v", err)
			default:
			}
			cancel()
			select {
			case err := <-result:
				if !errors.Is(err, context.Canceled) {
					t.Fatalf("got %v, want context.Canceled", err)
				}
			case <-parent.Done():
				t.Fatal("queued cancel stuck")
			}

			if tc.firstKind == "browser_agent" && tc.waitingKind == "computer_agent" {
				desktop, err := r.Begin(parent, "u", "desktop", "computer_agent", "Finder")
				if err != nil {
					t.Fatalf("computer slot leaked: %v", err)
				}
				desktop.Finish(nil)
			}
		})
	}
}

func TestCloseReleasesPartiallyAcquiredSlots(t *testing.T) {
	r := New()
	ctx, cancel := context.WithTimeout(context.Background(), time.Second)
	defer cancel()
	browser, err := r.Begin(ctx, "u", "browser", "browser_agent", "Edge")
	if err != nil {
		t.Fatal(err)
	}
	defer browser.Finish(nil)

	lease, err := r.BeginWithObserver(ctx, "u", "computer", "computer_agent", "Chrome", func(blocker View) {
		if blocker.Kind != "browser_agent" {
			t.Errorf("unexpected blocker: %+v", blocker)
		}
		r.Close()
	})
	if lease != nil || !errors.Is(err, context.Canceled) {
		t.Fatalf("begin after close: lease=%v, err=%v", lease, err)
	}
	if len(r.waiting) != 0 || len(r.active) != 1 || r.active[0] != browser {
		t.Fatal("close must release the partially acquired computer slot")
	}
}

func TestFreezeForRestart(t *testing.T) {
	r := New()
	l, err := r.Begin(t.Context(), "u", "s", "browser_agent", "test")
	if err != nil || r.FreezeForRestart() {
		t.Fatal("active control did not block restart")
	}
	l.Finish(nil)
	if !r.FreezeForRestart() {
		t.Fatal("idle freeze")
	}
	if _, err = r.Begin(t.Context(), "u", "s", "computer_agent", "test"); err == nil {
		t.Fatal("control admitted")
	}
}

func TestParallelBrowserGroups(t *testing.T) {
	r := New()
	ctx, cancel := context.WithTimeout(t.Context(), 3*time.Second)
	defer cancel()
	var leases []*Lease
	for i := 0; i < 128; i++ {
		group := strconv.Itoa(i)
		l, err := r.BeginBrowser(ctx, "u", "same-session", group, group, func(View) { t.Error("unrelated group blocked") })
		if err != nil {
			t.Fatal(err)
		}
		l.Progress(1, "", "changed display label")
		leases = append(leases, l)
	}
	if got := len(r.Snapshot("u").Runs); got != 128 {
		t.Fatalf("active runs = %d", got)
	}
	leases[0].HandoverBrowser()
	for _, l := range leases[1:] {
		if l.Context().Err() != nil {
			t.Fatal("handover cancelled another group")
		}
	}
	queued := false
	next, err := r.BeginBrowser(ctx, "u", "other-session", "same group", "0", func(blocker View) {
		queued = true
		if blocker.Status != "handed_over" {
			t.Errorf("wrong blocker: %+v", blocker)
		}
		leases[0].Finish(nil)
	})
	if err != nil || !queued {
		t.Fatal("same group must wait for cleanup", err)
	}
	next.Finish(nil)
	for _, l := range leases[1:] {
		l.Finish(nil)
	}
	if got := len(r.Snapshot("u").Runs); got != 100 {
		t.Fatalf("terminal history = %d", got)
	}
}

func TestDesktopWaitsForAllGroupsAndBlocksNewGroups(t *testing.T) {
	r := New()
	ctx, cancel := context.WithTimeout(t.Context(), 3*time.Second)
	defer cancel()
	a, err := r.BeginBrowser(ctx, "u", "s", "a", "a", nil)
	if err != nil {
		t.Fatal(err)
	}
	b, err := r.BeginBrowser(ctx, "u", "s", "b", "b", nil)
	if err != nil {
		t.Fatal(err)
	}
	waiting := make(chan struct{})
	done := make(chan *Lease, 1)
	go func() {
		l, _ := r.BeginWithObserver(ctx, "u", "s", "computer_agent", "msedge.exe", func(View) { close(waiting) })
		done <- l
	}()
	select {
	case <-waiting:
	case <-ctx.Done():
		t.Fatal("desktop did not queue")
	}
	a.Finish(nil)
	other, stop := context.WithCancel(ctx)
	defer stop()
	_, err = r.BeginBrowser(other, "u", "s", "c", "c", func(blocker View) {
		if blocker.Kind != "computer_agent" || blocker.Status != "queued" {
			t.Error("desktop should still be waiting", blocker)
		}
		stop()
	})
	if !errors.Is(err, context.Canceled) {
		t.Fatal("new group overtook desktop", err)
	}
	b.Finish(nil)
	select {
	case l := <-done:
		if l == nil {
			t.Fatal("desktop failed")
		}
		l.Finish(nil)
	case <-ctx.Done():
		t.Fatal("desktop still waiting")
	}
}
