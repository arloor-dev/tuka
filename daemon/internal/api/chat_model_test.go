package api

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"github.com/arloor/tuka/daemon/internal/model/provider/deepseek"
	"github.com/arloor/tuka/daemon/internal/model/provider/openairesponses"
	"github.com/arloor/tuka/daemon/internal/runtime"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/runner"
)

func TestChatModelSwitchEndToEnd(t *testing.T) {
	// Capture the actual Responses wire request after ADK history replay.
	requests := make(chan string, 10)
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var wire struct {
			Model     string
			Reasoning struct{ Effort string }
			Input     json.RawMessage
		}
		if err := json.NewDecoder(r.Body).Decode(&wire); err != nil {
			t.Error(err)
			w.WriteHeader(400)
			return
		}
		requests <- fmt.Sprintf("%s:%s:%t", wire.Model, wire.Reasoning.Effort, strings.Contains(string(wire.Input), "previous answer"))
		w.Header().Set("Content-Type", "text/event-stream")
		emitResponsesEvent(t, w, "response.created", map[string]any{
			"response": map[string]any{"id": "resp-test", "model": wire.Model, "status": "in_progress"},
		})
		emitResponsesEvent(t, w, "response.output_text.delta", map[string]any{
			"item_id": "msg-test", "output_index": 0, "delta": "previous answer",
		})
		emitResponsesEvent(t, w, "response.completed", map[string]any{
			"response": map[string]any{
				"id": "resp-test", "model": wire.Model, "status": "completed",
				"output": []any{map[string]any{
					"id": "msg-test", "type": "message", "role": "assistant", "status": "completed",
					"content": []any{map[string]any{"type": "output_text", "text": "previous answer"}},
				}},
			},
		})
	}))
	defer upstream.Close()
	backend, err := openairesponses.New(openairesponses.Config{
		BaseURL: upstream.URL, Model: "gpt-5.4",
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	if err != nil {
		t.Fatal(err)
	}
	bridge := &adkbridge.Bridge{Backend: backend, DefaultModel: "gpt-5.4", Thinking: model.ThinkingRequest{Level: model.ThinkingHigh}}
	root, err := llmagent.New(llmagent.Config{Name: "test_agent", Model: bridge})
	if err != nil {
		t.Fatal(err)
	}
	services, err := runtime.NewPersistentServices(t.Context(), filepath.Join(t.TempDir(), "chat.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer services.Close()
	sessions := services.Sessions
	run, err := runner.New(runner.Config{AppName: "tuke", Agent: root, SessionService: sessions})
	if err != nil {
		t.Fatal(err)
	}
	server, err := NewServer(Config{
		AppName: "tuke", Sessions: sessions, InternalAPIKey: testInternalAPIKey, DefaultModel: "openai",
		Runtimes: map[string]ModelRuntime{"openai": {Runner: run, MainLLM: bridge}},
	})
	if err != nil {
		t.Fatal(err)
	}
	list := httptest.NewRequest(http.MethodGet, "/api/chat/models", nil)
	setTestIdentity(list, "user")
	catalog := httptest.NewRecorder()
	server.ServeHTTP(catalog, list)
	if !strings.Contains(catalog.Body.String(), `"id":"gpt-5.4"`) || !strings.Contains(catalog.Body.String(), `"thinkingLevel":"high"`) {
		t.Fatalf("missing runtime defaults: %s", catalog.Body.String())
	}
	var sid string
	for _, tc := range []struct {
		newSession bool
		extra      string
		want       string
	}{
		{true, "", "gpt-5.4:high:false"},
		{false, `,"chatModel":{"id":"gpt-6.2","thinkingLevel":"low"}`, "gpt-6.2:low:true"},
		{true, "", "gpt-5.4:high:false"}, // another session shares the bridge
		{false, "", "gpt-6.2:low:true"},
		{false, `,"chatModel":{"id":"gpt-6.2","thinkingLevel":"xhigh"}`, "gpt-6.2:xhigh:true"},
		{false, `,"chatModel":{}`, "gpt-5.4:high:true"},
		{false, "", "gpt-5.4:high:true"},
		{true, `,"chatModel":{"id":"gpt-6.2","thinkingLevel":"auto"}`, "gpt-6.2::false"},
	} {
		id := sid
		if tc.newSession {
			id = ""
		}
		body := fmt.Sprintf(`{"sessionId":%q,"message":"hello"%s}`, id, tc.extra)
		req := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(body))
		setTestIdentity(req, "user")
		rec := httptest.NewRecorder()
		server.ServeHTTP(rec, req)
		if rec.Code != 200 || strings.Contains(rec.Body.String(), "event: error") {
			t.Fatalf("%s: %d %s", body, rec.Code, rec.Body.String())
		}
		select {
		case got := <-requests:
			if got != tc.want {
				t.Fatalf("%s: got %q, want %q", body, got, tc.want)
			}
		default:
			t.Fatalf("missing provider request: %s", rec.Body.String())
		}
		var started struct{ SessionID string }
		if err := json.Unmarshal(parseSSE(t, rec.Body.Bytes())[0].Data, &started); err != nil {
			t.Fatal(err)
		}
		if sid == "" {
			sid = started.SessionID
		}
		get := httptest.NewRequest(http.MethodGet, "/api/chat/sessions/"+started.SessionID, nil)
		setTestIdentity(get, "user")
		detail := httptest.NewRecorder()
		server.ServeHTTP(detail, get)
		var restored struct{ ChatModel *chatModel }
		if err := json.Unmarshal(detail.Body.Bytes(), &restored); err != nil || detail.Code != 200 {
			t.Fatalf("get session: %s", detail.Body.String())
		}
		if strings.HasPrefix(tc.want, "gpt-6.2:") {
			if restored.ChatModel == nil || restored.ChatModel.ID != "gpt-6.2" || restored.ChatModel.ThinkingLevel == "" {
				t.Fatalf("session override not restored: %s", detail.Body.String())
			}
		} else if restored.ChatModel != nil {
			t.Fatalf("unexpected override: %s", detail.Body.String())
		}
	}
}

func TestChatModelValidation(t *testing.T) {
	backend, err := deepseek.New(deepseek.Config{APIKey: func(context.Context) (string, error) { return "fixture", nil }})
	if err != nil {
		t.Fatal(err)
	}
	server, _ := testServer(t, func(cfg *Config) {
		cfg.Runtimes = map[string]ModelRuntime{"deepseek": {
			Runner: cfg.Runner, MainLLM: &adkbridge.Bridge{Backend: backend, DefaultModel: deepseek.DefaultModel},
		}}
	})
	for _, tc := range []struct {
		id, level string
		headless  bool
		status    int
	}{
		{"gpt-5", "high", false, 400},
		{deepseek.DefaultModel, "medium", false, 400},
		{deepseek.DefaultModel, "invalid", false, 400},
		{deepseek.DefaultModel, "low", true, 403},
		{deepseek.DefaultModel, "low", false, 200},
	} {
		server.cfg.Headless = tc.headless
		body := fmt.Sprintf(`{"message":"hello","chatModel":{"id":%q,"thinkingLevel":%q}}`, tc.id, tc.level)
		req := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(body))
		setTestIdentity(req, "user")
		rec := httptest.NewRecorder()
		server.ServeHTTP(rec, req)
		if rec.Code != tc.status {
			t.Errorf("%s: %d %s", body, rec.Code, rec.Body.String())
		}
	}
}
