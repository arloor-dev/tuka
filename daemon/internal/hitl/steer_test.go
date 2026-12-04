package hitl

import (
	"errors"
	"strings"
	"testing"

	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/genai"
)

func TestSteerBrokerEnqueueConsumeAndClear(t *testing.T) {
	broker := NewSteerBroker()
	var queued []SteerMessage
	var deliveredTargets []string
	var deliveredCounts []int
	broker.AddHooks(SteerHooks{
		OnQueued: func(m SteerMessage) {
			queued = append(queued, m)
		},
		OnDelivered: func(userID, sessionID, target string, msgs []SteerMessage) {
			deliveredTargets = append(deliveredTargets, target)
			deliveredCounts = append(deliveredCounts, len(msgs))
		},
	})

	msg1, err := broker.Enqueue("local", "sess-1", "拖动下面的三列符号")
	if err != nil {
		t.Fatalf("Enqueue 1: %v", err)
	}
	if len(queued) != 1 || queued[0].ID != msg1.ID {
		t.Fatalf("queued hook mismatch: %+v", queued)
	}
	if pending := broker.Pending("local", "sess-1"); len(pending) != 1 {
		t.Fatalf("expected 1 pending, got %d", len(pending))
	}

	// First consumption drains into invocation-1.
	all, fresh := broker.ConsumeForInvocation("local", "sess-1", "inv-1", "browser_agent")
	if len(all) != 1 || len(fresh) != 1 || all[0].Text != "拖动下面的三列符号" {
		t.Fatalf("unexpected first consume: all=%+v fresh=%+v", all, fresh)
	}
	if len(broker.Pending("local", "sess-1")) != 0 {
		t.Fatal("expected pending queue empty after consume")
	}

	// Second consumption on same invocation keeps sticky steers without re-firing OnDelivered.
	all, fresh = broker.ConsumeForInvocation("local", "sess-1", "inv-1", "browser_agent")
	if len(all) != 1 || len(fresh) != 0 {
		t.Fatalf("unexpected sticky consume: all=%+v fresh=%+v", all, fresh)
	}
	if len(deliveredTargets) != 1 || deliveredTargets[0] != "browser_agent" || deliveredCounts[0] != 1 {
		t.Fatalf("unexpected delivered hooks: targets=%v counts=%v", deliveredTargets, deliveredCounts)
	}

	// Another steer appends to the same invocation.
	if _, err := broker.Enqueue("local", "sess-1", "发布后再告诉我"); err != nil {
		t.Fatalf("Enqueue 2: %v", err)
	}
	all, fresh = broker.ConsumeForInvocation("local", "sess-1", "inv-1", "browser_agent")
	if len(all) != 2 || len(fresh) != 1 {
		t.Fatalf("unexpected second consume: all=%+v fresh=%+v", all, fresh)
	}

	// ClearSession wipes both queued and invocation-scoped history.
	broker.ClearSession("local", "sess-1")
	all, fresh = broker.ConsumeForInvocation("local", "sess-1", "inv-1", "browser_agent")
	if len(all) != 0 || len(fresh) != 0 {
		t.Fatalf("expected empty after ClearSession: all=%+v fresh=%+v", all, fresh)
	}
}

func TestSteerBrokerValidationAndLimits(t *testing.T) {
	broker := NewSteerBroker()
	if _, err := broker.Enqueue("local", "sess-1", "   "); !errors.Is(err, ErrInvalidSteer) {
		t.Fatalf("expected ErrInvalidSteer for blank message, got %v", err)
	}
	if _, err := broker.Enqueue("local", "sess-1", strings.Repeat("a", maxSteerMessageRunes+1)); !errors.Is(err, ErrInvalidSteer) {
		t.Fatalf("expected ErrInvalidSteer for oversized message, got %v", err)
	}
	for i := 0; i < maxQueuedSteers; i++ {
		if _, err := broker.Enqueue("local", "sess-1", "ok"); err != nil {
			t.Fatalf("Enqueue %d: %v", i, err)
		}
	}
	if _, err := broker.Enqueue("local", "sess-1", "overflow"); !errors.Is(err, ErrSteerFull) {
		t.Fatalf("expected ErrSteerFull, got %v", err)
	}
}

func TestInjectSteeringIntoRequest(t *testing.T) {
	// Case 1: trailing RoleUser content (e.g. FunctionResponse) gets merged without mutating caller slice element.
	origPart := &genai.Part{FunctionResponse: &genai.FunctionResponse{ID: "c1", Name: "agent_browser", Response: map[string]any{"ok": true}}}
	origContent := &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{origPart}}
	req := &adkmodel.LLMRequest{Contents: []*genai.Content{origContent}}

	InjectSteeringIntoRequest(req, []SteerMessage{{Text: "拖动下面的三列符号"}})
	if len(req.Contents) != 1 {
		t.Fatalf("expected merged single user content, got %d", len(req.Contents))
	}
	if len(req.Contents[0].Parts) != 2 {
		t.Fatalf("expected 2 parts in merged content, got %d", len(req.Contents[0].Parts))
	}
	if len(origContent.Parts) != 1 {
		t.Fatalf("original content must not be mutated")
	}
	if !strings.Contains(req.Contents[0].Parts[1].Text, "拖动下面的三列符号") {
		t.Fatalf("unexpected injected text: %q", req.Contents[0].Parts[1].Text)
	}

	// Case 2: trailing RoleModel content gets a fresh RoleUser content appended.
	req2 := &adkmodel.LLMRequest{Contents: []*genai.Content{genai.NewContentFromText("working...", genai.RoleModel)}}
	InjectSteeringIntoRequest(req2, []SteerMessage{{Text: "第一步"}, {Text: "第二步"}})
	if len(req2.Contents) != 2 || req2.Contents[1].Role != genai.RoleUser {
		t.Fatalf("expected appended user content, got %+v", req2.Contents)
	}
	if !strings.Contains(req2.Contents[1].Parts[0].Text, "1. 第一步") || !strings.Contains(req2.Contents[1].Parts[0].Text, "2. 第二步") {
		t.Fatalf("unexpected multi-steer text: %q", req2.Contents[1].Parts[0].Text)
	}
}
