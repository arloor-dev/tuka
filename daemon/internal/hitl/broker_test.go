package hitl

import (
	"context"
	"errors"
	"sync"
	"testing"
	"time"
)

func TestBrokerAskAndAnswer(t *testing.T) {
	b := NewBroker()

	var (
		mu         sync.Mutex
		requested  []PendingQuestion
		resolved   []Resolution
		requestedC = make(chan PendingQuestion, 1)
	)
	b.AddHooks(Hooks{
		OnRequested: func(q PendingQuestion) {
			mu.Lock()
			requested = append(requested, q)
			mu.Unlock()
			requestedC <- q
		},
		OnResolved: func(_ PendingQuestion, r Resolution) {
			mu.Lock()
			resolved = append(resolved, r)
			mu.Unlock()
		},
	})

	done := make(chan struct {
		res Resolution
		err error
	}, 1)
	go func() {
		res, err := b.Ask(context.Background(), PendingQuestion{
			RequestID: "call-1",
			UserID:    "local",
			SessionID: "sess-1",
			Questions: []QuestionItem{
				{
					ID:       "q1",
					Question: "Choose database",
					Options: []QuestionOption{
						{Label: "SQLite"},
						{Label: "Postgres"},
					},
				},
			},
		})
		done <- struct {
			res Resolution
			err error
		}{res, err}
	}()

	req := <-requestedC
	if req.RequestID != "call-1" || req.SessionID != "sess-1" {
		t.Fatalf("unexpected requested question: %+v", req)
	}
	if p := b.PendingForSession("local", "sess-1"); p == nil || p.RequestID != "call-1" {
		t.Fatalf("expected pending question for session, got %+v", p)
	}
	if list := b.PendingForUser("local"); len(list) != 1 {
		t.Fatalf("expected 1 pending question for user, got %d", len(list))
	}

	// Wrong requestId is rejected.
	if err := b.Answer("local", "sess-1", "wrong", Resolution{
		Status:  StatusAnswered,
		Answers: []QuestionAnswer{{QuestionID: "q1", Selected: []string{"SQLite"}}},
	}); !errors.Is(err, ErrNotFound) {
		t.Fatalf("expected ErrNotFound for wrong requestID, got %v", err)
	}

	// Empty answers is rejected.
	if err := b.Answer("local", "sess-1", "call-1", Resolution{
		Status: StatusAnswered,
	}); !errors.Is(err, ErrInvalidAnswer) {
		t.Fatalf("expected ErrInvalidAnswer for empty answers, got %v", err)
	}

	// Valid answer unblocks Ask.
	if err := b.Answer("local", "sess-1", "call-1", Resolution{
		Status: StatusAnswered,
		Answers: []QuestionAnswer{
			{QuestionID: "q1", Selected: []string{"SQLite", "Postgres"}, CustomText: "keep it local"},
		},
	}); err != nil {
		t.Fatalf("unexpected Answer error: %v", err)
	}

	got := <-done
	if got.err != nil {
		t.Fatalf("unexpected Ask error: %v", got.err)
	}
	if got.res.Status != StatusAnswered || len(got.res.Answers) != 1 {
		t.Fatalf("unexpected resolution: %+v", got.res)
	}
	// Single-select clamps to 1 selected option.
	if len(got.res.Answers[0].Selected) != 1 || got.res.Answers[0].Selected[0] != "SQLite" {
		t.Fatalf("expected single selected option SQLite, got %+v", got.res.Answers[0].Selected)
	}
	if got.res.Answers[0].CustomText != "keep it local" {
		t.Fatalf("unexpected custom text: %q", got.res.Answers[0].CustomText)
	}
	if p := b.PendingForSession("local", "sess-1"); p != nil {
		t.Fatalf("expected pending question to be cleared, got %+v", p)
	}

	mu.Lock()
	defer mu.Unlock()
	if len(requested) != 1 || len(resolved) != 1 {
		t.Fatalf("expected 1 requested and 1 resolved hook call, got %d / %d", len(requested), len(resolved))
	}
}

func TestBrokerNonInteractiveAndCancel(t *testing.T) {
	b := NewBroker()

	res, err := b.Ask(WithMode(context.Background(), ModeNonInteractive), PendingQuestion{
		UserID:    "local",
		SessionID: "sched-1",
		Questions: []QuestionItem{{ID: "q1", Question: "Proceed?"}},
	})
	if err != nil {
		t.Fatalf("expected nil error in non-interactive mode, got %v", err)
	}
	if res.Status != StatusUnavailable {
		t.Fatalf("expected unavailable status, got %q", res.Status)
	}

	ctx, cancel := context.WithCancel(context.Background())
	requestedC := make(chan struct{}, 1)
	resolvedC := make(chan Resolution, 1)
	b.AddHooks(Hooks{
		OnRequested: func(PendingQuestion) { requestedC <- struct{}{} },
		OnResolved:  func(_ PendingQuestion, r Resolution) { resolvedC <- r },
	})

	errC := make(chan error, 1)
	go func() {
		_, askErr := b.Ask(ctx, PendingQuestion{
			RequestID: "call-cancel",
			UserID:    "local",
			SessionID: "sess-cancel",
			Questions: []QuestionItem{{ID: "q1", Question: "Wait?"}},
		})
		errC <- askErr
	}()

	<-requestedC
	cancel()

	select {
	case askErr := <-errC:
		if !errors.Is(askErr, context.Canceled) {
			t.Fatalf("expected context.Canceled, got %v", askErr)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("Ask did not unblock on cancel")
	}

	select {
	case r := <-resolvedC:
		if r.Status != StatusCancelled {
			t.Fatalf("expected cancelled resolution hook, got %+v", r)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("OnResolved hook did not fire on cancel")
	}

	if p := b.PendingForSession("local", "sess-cancel"); p != nil {
		t.Fatalf("pending entry leaked after cancel: %+v", p)
	}
}

func TestBrokerAnswerByText(t *testing.T) {
	b := NewBroker()
	reqC := make(chan struct{}, 1)
	b.AddHooks(Hooks{OnRequested: func(PendingQuestion) { reqC <- struct{}{} }})

	resC := make(chan Resolution, 1)
	go func() {
		res, _ := b.Ask(context.Background(), PendingQuestion{
			RequestID: "req-multi",
			UserID:    "u1",
			SessionID: "s1",
			Questions: []QuestionItem{
				{
					ID:          "q1",
					Question:    "Pick features",
					MultiSelect: true,
					Options: []QuestionOption{
						{Label: "Auth"},
						{Label: "Metrics"},
						{Label: "Cache"},
					},
				},
			},
		})
		resC <- res
	}()
	<-reqC

	_, _, err := b.AnswerByText("u1", "s1", "1、3")
	if err != nil {
		t.Fatalf("AnswerByText failed: %v", err)
	}
	res := <-resC
	if res.Status != StatusAnswered || len(res.Answers) != 1 {
		t.Fatalf("unexpected resolution: %+v", res)
	}
	if len(res.Answers[0].Selected) != 2 || res.Answers[0].Selected[0] != "Auth" || res.Answers[0].Selected[1] != "Cache" {
		t.Fatalf("unexpected multi-select parsed options: %+v", res.Answers[0].Selected)
	}
}
