package api

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"sync/atomic"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"github.com/arloor/tuka/daemon/internal/model/provider/openairesponses"
	"github.com/arloor/tuka/daemon/internal/model/resilience"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
)

// TestStreamRetryRetractsPreviewEndToEnd covers the complete production path:
// OpenAI Responses SSE -> retry decorator -> ADK bridge/runner -> Tuka SSE and
// SessionService. The first provider attempt emits visible output and then an
// error; only the second attempt may survive as the canonical session event.
func TestStreamRetryRetractsPreviewEndToEnd(t *testing.T) {
	var attempts atomic.Int32
	upstream := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
		attempt := attempts.Add(1)
		writer.Header().Set("Content-Type", "text/event-stream")
		emitResponsesEvent(t, writer, "response.created", map[string]any{
			"response": map[string]any{
				"id": fmt.Sprintf("resp-%d", attempt), "model": "gpt-test", "status": "in_progress",
			},
		})
		emitResponsesEvent(t, writer, "response.output_text.delta", map[string]any{
			"item_id": fmt.Sprintf("msg-%d", attempt), "output_index": 0,
			"delta": map[bool]string{true: "discarded draft", false: "fresh answer"}[attempt == 1],
		})
		if attempt == 1 {
			emitResponsesEvent(t, writer, "error", map[string]any{
				"error": map[string]any{"type": "upstream_error", "message": "retry me"},
			})
			return
		}
		emitResponsesEvent(t, writer, "response.completed", map[string]any{
			"response": map[string]any{
				"id": "resp-2", "model": "gpt-test", "status": "completed",
				"output": []any{map[string]any{
					"id": "msg-2", "type": "message", "role": "assistant", "status": "completed",
					"content": []any{map[string]any{"type": "output_text", "text": "fresh answer"}},
				}},
			},
		})
	}))
	defer upstream.Close()

	provider, err := openairesponses.New(openairesponses.Config{
		BaseURL: upstream.URL, Model: "gpt-test",
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	if err != nil {
		t.Fatal(err)
	}
	retrying, err := resilience.NewRetryBackend(provider, resilience.RetryConfig{
		MaxAttempts: 2, InitialBackoff: time.Millisecond, MaxBackoff: time.Millisecond,
		Jitter: func(time.Duration) time.Duration { return 0 },
	})
	if err != nil {
		t.Fatal(err)
	}
	model := &adkbridge.Bridge{Backend: retrying, DefaultModel: "gpt-test"}
	agentValue, err := llmagent.New(llmagent.Config{Name: "retry_agent", Model: model})
	if err != nil {
		t.Fatal(err)
	}
	sessions := session.InMemoryService()
	run, err := runner.New(runner.Config{
		AppName: "tuka", Agent: agentValue, SessionService: sessions, AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	server, err := NewServer(Config{
		AppName: "tuka", Runner: run, Sessions: sessions, InternalAPIKey: testInternalAPIKey,
	})
	if err != nil {
		t.Fatal(err)
	}

	requestBody, err := json.Marshal(map[string]any{
		"message": "hello",
	})
	if err != nil {
		t.Fatal(err)
	}
	request := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", bytes.NewReader(requestBody))
	setTestIdentity(request, "retry-user")
	recorder := httptest.NewRecorder()
	server.ServeHTTP(recorder, request)
	if recorder.Code != http.StatusOK {
		t.Fatalf("status=%d body=%s", recorder.Code, recorder.Body.String())
	}

	frames := parseSSE(t, recorder.Body.Bytes())
	var sessionID string
	var projected []EventView
	for _, frame := range frames {
		switch frame.Name {
		case "session":
			var value struct {
				SessionID string `json:"sessionId"`
			}
			if err := json.Unmarshal(frame.Data, &value); err != nil {
				t.Fatal(err)
			}
			sessionID = value.SessionID
		case "event":
			var view EventView
			if err := json.Unmarshal(frame.Data, &view); err != nil {
				t.Fatal(err)
			}
			projected = append(projected, view)
		}
	}
	if attempts.Load() != 2 || sessionID == "" {
		t.Fatalf("attempts=%d session=%q frames=%#v", attempts.Load(), sessionID, frames)
	}

	if len(projected) == 0 || projected[0].Author != "user" || projected[0].ID == "" {
		t.Fatalf("saved user event must precede model output: %#v", projected)
	}
	var failedPartial, reset, retryPartial, final *EventView
	for index := range projected {
		view := &projected[index]
		switch {
		case view.Reset:
			reset = view
		case view.Partial && len(view.Parts) == 1 && view.Parts[0].Text == "discarded draft":
			failedPartial = view
		case view.Partial && len(view.Parts) == 1 && view.Parts[0].Text == "fresh answer":
			retryPartial = view
		case !view.Partial && len(view.Parts) == 1 && view.Parts[0].Text == "fresh answer":
			final = view
		}
	}
	if failedPartial == nil || reset == nil || retryPartial == nil || final == nil ||
		failedPartial.ResponseID != reset.ResponseID || reset.ResponseID != retryPartial.ResponseID ||
		retryPartial.ResponseID != final.ResponseID {
		t.Fatalf("projected events=%#v", projected)
	}

	stored, err := sessions.Get(context.Background(), &session.GetRequest{
		AppName: "tuka", UserID: "retry-user", SessionID: sessionID,
	})
	if err != nil {
		t.Fatal(err)
	}
	if stored.Session.Events().Len() != 2 {
		t.Fatalf("persisted events=%#v", stored.Session.Events())
	}
	answer := stored.Session.Events().At(1)
	if answer.Partial || answer.Content == nil || len(answer.Content.Parts) != 1 || answer.Content.Parts[0].Text != "fresh answer" {
		t.Fatalf("persisted answer=%#v", answer)
	}
}

func TestRepetitionGuardRecoversViaResetEndToEnd(t *testing.T) {
	repeatedLine := "目录、LaunchAgent 和 GitHub 上的 runner 名都带 `tuka`。先停服务、改成本机通用目录，并尽量把 GitHub 侧的 runner 名也一并改掉。\n"
	var attempts atomic.Int32
	upstream := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, req *http.Request) {
		attempt := attempts.Add(1)
		writer.Header().Set("Content-Type", "text/event-stream")
		flusher, _ := writer.(http.Flusher)
		emitResponsesEvent(t, writer, "response.created", map[string]any{
			"response": map[string]any{
				"id": fmt.Sprintf("resp-loop-%d", attempt), "model": "grok-test", "status": "in_progress",
			},
		})
		if flusher != nil {
			flusher.Flush()
		}
		if attempt == 1 {
			for range 50 {
				if req.Context().Err() != nil {
					return
				}
				emitResponsesEvent(t, writer, "response.output_text.delta", map[string]any{
					"item_id": "msg-loop-1", "output_index": 0, "delta": repeatedLine,
				})
				if flusher != nil {
					flusher.Flush()
				}
			}
			return
		}
		emitResponsesEvent(t, writer, "response.output_text.delta", map[string]any{
			"item_id": "msg-loop-2", "output_index": 0, "delta": "recovered answer",
		})
		emitResponsesEvent(t, writer, "response.completed", map[string]any{
			"response": map[string]any{
				"id": "resp-loop-2", "model": "grok-test", "status": "completed",
				"output": []any{map[string]any{
					"id": "msg-loop-2", "type": "message", "role": "assistant", "status": "completed",
					"content": []any{map[string]any{"type": "output_text", "text": "recovered answer"}},
				}},
			},
		})
		if flusher != nil {
			flusher.Flush()
		}
	}))
	defer upstream.Close()

	provider, err := openairesponses.New(openairesponses.Config{
		BaseURL: upstream.URL, Model: "grok-test",
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	if err != nil {
		t.Fatal(err)
	}
	guarded, err := resilience.NewRepetitionGuardBackend(provider, resilience.RepetitionGuardConfig{})
	if err != nil {
		t.Fatal(err)
	}
	retrying, err := resilience.NewRetryBackend(guarded, resilience.RetryConfig{
		MaxAttempts: 2, InitialBackoff: time.Millisecond, MaxBackoff: time.Millisecond,
		Jitter: func(time.Duration) time.Duration { return 0 },
	})
	if err != nil {
		t.Fatal(err)
	}
	model := &adkbridge.Bridge{Backend: retrying, DefaultModel: "grok-test"}
	agentValue, err := llmagent.New(llmagent.Config{Name: "loop_guard_agent", Model: model})
	if err != nil {
		t.Fatal(err)
	}
	sessions := session.InMemoryService()
	run, err := runner.New(runner.Config{
		AppName: "tuka", Agent: agentValue, SessionService: sessions, AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	server, err := NewServer(Config{
		AppName: "tuka", Runner: run, Sessions: sessions, InternalAPIKey: testInternalAPIKey,
	})
	if err != nil {
		t.Fatal(err)
	}

	requestBody, err := json.Marshal(map[string]any{"message": "rename runner"})
	if err != nil {
		t.Fatal(err)
	}
	request := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", bytes.NewReader(requestBody))
	setTestIdentity(request, "loop-user")
	recorder := httptest.NewRecorder()
	server.ServeHTTP(recorder, request)
	if recorder.Code != http.StatusOK {
		t.Fatalf("status=%d body=%s", recorder.Code, recorder.Body.String())
	}

	frames := parseSSE(t, recorder.Body.Bytes())
	var sessionID string
	var projected []EventView
	for _, frame := range frames {
		switch frame.Name {
		case "session":
			var value struct {
				SessionID string `json:"sessionId"`
			}
			if err := json.Unmarshal(frame.Data, &value); err != nil {
				t.Fatal(err)
			}
			sessionID = value.SessionID
		case "event":
			var view EventView
			if err := json.Unmarshal(frame.Data, &view); err != nil {
				t.Fatal(err)
			}
			projected = append(projected, view)
		}
	}
	if attempts.Load() != 2 || sessionID == "" {
		t.Fatalf("attempts=%d session=%q", attempts.Load(), sessionID)
	}
	var sawReset bool
	var final *EventView
	for i := range projected {
		if projected[i].Reset {
			sawReset = true
		}
		if !projected[i].Partial && projected[i].Author == "loop_guard_agent" {
			final = &projected[i]
		}
	}
	if !sawReset || final == nil || len(final.Parts) != 1 || final.Parts[0].Text != "recovered answer" {
		t.Fatalf("sawReset=%v final=%#v", sawReset, final)
	}

	stored, err := sessions.Get(context.Background(), &session.GetRequest{
		AppName: "tuka", UserID: "loop-user", SessionID: sessionID,
	})
	if err != nil {
		t.Fatal(err)
	}
	if stored.Session.Events().Len() != 2 {
		t.Fatalf("persisted events=%d want 2", stored.Session.Events().Len())
	}
	answer := stored.Session.Events().At(1)
	if answer.Partial || answer.Content == nil || len(answer.Content.Parts) != 1 || answer.Content.Parts[0].Text != "recovered answer" {
		t.Fatalf("persisted answer=%#v", answer)
	}

	view := classifyError(&contracts.Error{
		Code:      contracts.ErrProviderProtocol,
		Message:   "grok stream entered a repetition loop",
		Retryable: true,
		Details:   map[string]any{"reason": resilience.RepetitionLoopReason},
	})
	if !view.Retryable || view.Message != "模型输出陷入重复循环，已自动中止，请重试或换个表述继续。" {
		t.Fatalf("unexpected classifyError view: %+v", view)
	}
}

func emitResponsesEvent(t *testing.T, writer http.ResponseWriter, eventType string, fields map[string]any) {
	t.Helper()
	fields["type"] = eventType
	raw, err := json.Marshal(fields)
	if err != nil {
		t.Fatal(err)
	}
	_, _ = fmt.Fprintf(writer, "event: %s\ndata: %s\n\n", eventType, raw)
}
