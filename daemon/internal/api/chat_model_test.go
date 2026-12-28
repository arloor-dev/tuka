package api

import (
	"context"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/localmedia"
	"github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	"github.com/arloor/tuka/daemon/internal/model/contextusage"
	"github.com/arloor/tuka/daemon/internal/model/provider/deepseek"
	"github.com/arloor/tuka/daemon/internal/model/provider/openairesponses"
	"github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessionrun"
	"github.com/arloor/tuka/daemon/internal/work"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/plugin"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
)

type countedRunSessions struct{ *countingSessionService }

func (s *countedRunSessions) AcquireRun(a, u, id string, cancel context.CancelFunc) (func(), bool) {
	return s.Service.(interface {
		AcquireRun(string, string, string, context.CancelFunc) (func(), bool)
	}).AcquireRun(a, u, id, cancel)
}
func (s *countedRunSessions) RunActive(a, u, id string) bool {
	return s.Service.(interface {
		RunActive(string, string, string) bool
	}).RunActive(a, u, id)
}
func (s *countedRunSessions) CancelRun(a, u, id string) bool {
	return s.Service.(interface {
		CancelRun(string, string, string) bool
	}).CancelRun(a, u, id)
}

func TestChatModelSwitchEndToEnd(t *testing.T) {
	// Capture the actual Responses wire request after ADK history replay.
	requests := make(chan string, 10)
	var catalogCalls atomic.Int32
	counted := &countingSessionService{}
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/models" {
			catalogCalls.Add(1)
			_, _ = fmt.Fprint(w, `{"models":[{"slug":"gpt-5.4","context_window":8000},{"slug":"gpt-6.2","context_length":1000},{"slug":"gpt-tiny","context_window":200,"max_context_window":8000}]}`)
			return
		}
		if counted.fullCalls.Load() != 1 {
			t.Errorf("full history reads before model: %d", counted.fullCalls.Load())
		}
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
	services, err := runtime.NewPersistentServices(t.Context(), filepath.Join(t.TempDir(), "chat.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = services.Close() }()
	media, err := localmedia.New(t.Context(), filepath.Join(t.TempDir(), "media"), services.DB())
	if err != nil {
		t.Fatal(err)
	}
	backend, err := openairesponses.New(openairesponses.Config{
		BaseURL: upstream.URL, Model: "gpt-5.4", MediaReader: media.ReadByURI,
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	if err != nil {
		t.Fatal(err)
	}
	bridge := &adkbridge.Bridge{
		Backend: backend, DefaultModel: "gpt-5.4", Thinking: model.ThinkingRequest{Level: model.ThinkingHigh},
		ContextEstimator: &contextusage.Estimator{},
	}
	root, err := llmagent.New(llmagent.Config{Name: "test_agent", Model: bridge})
	if err != nil {
		t.Fatal(err)
	}
	sessions := services.Sessions
	counted.Service = sessions
	restore, err := plugin.New(plugin.Config{Name: "restore", BeforeRunCallback: work.BeforeRun})
	if err != nil {
		t.Fatal(err)
	}
	run, err := runner.New(runner.Config{AppName: "tuka", Agent: root, SessionService: counted, PluginConfig: runner.PluginConfig{Plugins: []*plugin.Plugin{restore}}})
	if err != nil {
		t.Fatal(err)
	}
	server, err := NewServer(Config{
		AppName: "tuka", Media: media, RunnerRestoresWork: true, Sessions: &countedRunSessions{countingSessionService: counted}, InternalAPIKey: testInternalAPIKey, DefaultModel: "openai",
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
		message    string
	}{
		{true, "", "gpt-5.4:high:false", "hello"},
		{false, `,"chatModel":{"id":"gpt-6.2","thinkingLevel":"low"}`, "gpt-6.2:low:true", "hello"},
		{true, "", "gpt-5.4:high:false", "hello"}, // another session shares the bridge
		{false, "", "gpt-6.2:low:true", strings.Repeat(" historical detail", 200)},
		{false, `,"chatModel":{"id":"gpt-tiny","thinkingLevel":"low"}`, "", "short follow-up"},
		{false, "", "gpt-6.2:low:true", "still using the previous model"},
		{false, `,"chatModel":{"id":"gpt-6.2","thinkingLevel":"xhigh"}`, "gpt-6.2:xhigh:true", "hello"},
		{false, `,"chatModel":{}`, "gpt-5.4:high:true", "hello"},
		{false, "", "gpt-5.4:high:true", "hello"},
		{true, `,"chatModel":{"id":"gpt-6.2","thinkingLevel":"auto"}`, "gpt-6.2::false", "hello"},
	} {
		id := sid
		if tc.newSession {
			id = ""
		}
		body := fmt.Sprintf(`{"sessionId":%q,"message":%q%s}`, id, tc.message, tc.extra)
		req := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(body))
		setTestIdentity(req, "user")
		rec := httptest.NewRecorder()
		counted.fullCalls.Store(0)
		counted.oneCalls.Store(0)
		counted.repairCalls.Store(0)
		server.ServeHTTP(rec, req)
		if !tc.newSession && (counted.fullCalls.Load() != 1 || counted.oneCalls.Load() != 1 || counted.repairCalls.Load() != 1) {
			t.Fatalf("history calls full=%d tail1=%d tail64=%d", counted.fullCalls.Load(), counted.oneCalls.Load(), counted.repairCalls.Load())
		}
		if tc.want == "" {
			stored, getErr := sessions.Get(t.Context(), &session.GetRequest{AppName: "tuka", UserID: "user", SessionID: sid})
			if getErr != nil {
				t.Fatal(getErr)
			}
			for ev := range stored.Session.Events().All() {
				if ev.Content != nil && len(ev.Content.Parts) > 0 && ev.Content.Parts[0].Text == tc.message {
					t.Fatal("rejected input persisted")
				}
			}
			text := rec.Body.String()
			if !strings.Contains(text, `"targetModel":"gpt-tiny"`) || strings.Contains(text, tc.message) {
				t.Fatal(text)
			}
			if rec.Code != 200 || !strings.Contains(text, `"code":"model_switch_context_exceeded"`) ||
				!strings.Contains(text, "请切回刚才的模型 gpt-6.2") || !strings.Contains(text, "200 个") {
				t.Fatalf("want switch rejection, got %d %s", rec.Code, text)
			}
			select {
			case got := <-requests:
				t.Fatalf("rejected switch sent provider request: %s", got)
			default:
			}
			continue
		}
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
		var restored struct{ ChatModel *ChatModel }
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
	t.Run("shared queue keeps rejected model and order", func(t *testing.T) {
		ctx := t.Context()
		c := sessionrun.New(services.DB(), services.ReadDB(), server.bootID)
		server.cfg.SessionRuns = c
		server.cfg.EnableSessionRuns = true
		img, err := media.Save(ctx, testPNG(t, 2, 2), "image/png", "turn.png")
		if err != nil {
			t.Fatal(err)
		}
		k := server.runKey("user", sid)
		for _, id := range []string{"A", "B", "C"} {
			in := RunInput{SessionID: sid, Message: id}
			if id == "A" {
				in.ChatModel = &ChatModel{ID: "gpt-tiny", ThinkingLevel: "low"}
				in.Mode = "plan"
				if err := json.Unmarshal([]byte(fmt.Sprintf(`{"images":[{"name":"turn.png","mimeType":"image/png","url":%q}]}`, img.URI)), &in); err != nil {
					t.Fatal(err)
				}
			}
			fixtureSubmission(t, server, "user", id, in)
		}
		run := func() { t.Helper(); counted.fullCalls.Store(0); fixtureExecute(t, server, k) }
		run()
		snap, e := c.Snapshot(ctx, k)
		if e != nil || len(snap.Queue) != 3 || snap.Queue[0].Error != "model_switch_context_exceeded" || snap.Queue[0].PreviousModel == "" || snap.Queue[0].Event != "" || len(requests) != 0 {
			t.Fatal(e, snap, len(requests))
		}
		head := snap.Queue[0]
		if snap.LastError == nil || snap.LastError.Run == "" || snap.LastError.Code != head.Error {
			t.Fatal("missing attempt error after disconnect")
		}
		var retained RunInput
		if err := json.Unmarshal(head.Payload, &retained); err != nil || retained.Mode != "plan" || retained.ChatModel == nil || retained.ChatModel.ID != "gpt-tiny" || len(retained.Images) != 1 || retained.Images[0].URL != img.URI {
			t.Fatal("lost mode, model or stored attachment", err)
		}
		cmd := sessionrun.Command{ID: "fix", Namespace: "client", Authority: "local", Issued: time.Now().UnixMilli(), Action: "retry_previous_model", Item: head.ID, Version: head.Version}
		r, e := c.Act(ctx, k, cmd)
		if e != nil {
			t.Fatal(e)
		}
		cmd.ID = "resume"
		cmd.Action = "resume"
		cmd.Revision = r.Revision
		if _, e = c.Act(ctx, k, cmd); e != nil {
			t.Fatal(e)
		}
		for _, id := range []string{"A", "B", "C"} {
			run()
			r, e = c.Lookup(ctx, k, "client", id)
			if e != nil || r.State != "completed" {
				t.Fatal(e, r)
			}
		}
		if len(requests) != 3 {
			t.Fatal("provider starts", len(requests))
		}
		if final, err := c.Snapshot(ctx, k); err != nil || final.LastError != nil {
			t.Fatal("stale error after recovery", err)
		}
	})
	if got := catalogCalls.Load(); got != 1 {
		t.Fatalf("expected one runtime catalog fetch, got %d", got)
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
		{deepseek.DefaultModel, "low", true, 200},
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

func TestResponsesSwitchChecksReplayedImagesBeforeCommit(t *testing.T) {
	for _, profile := range []openairesponses.ProviderProfile{openairesponses.OpenCodeGoProfile(), openairesponses.ThirdPartyResponsesProfile("responses-" + strings.Repeat("a", 32))} {
		t.Run(profile.ID, func(t *testing.T) {
			var calls atomic.Int32
			transport := goGatewayTransport(func(w http.ResponseWriter, r *http.Request) {
				if profile.ThirdParty && r.URL.Path == "/v1/models" {
					fmt.Fprint(w, `{"data":[{"id":"vision","input_modalities":["image","text"],"context_length":1000000},{"id":"text","reasoning_efforts":["high"],"context_length":1000000}]}`)
					return
				}
				if r.URL.Path == "/inference/go/v1/models" {
					fmt.Fprint(w, `{"data":[
				{"id":"vision","type":"chat","modalities":{"input":["text","image/png"]},"go":{"monthly_usage":{"go":10}},"capabilities":{"tools":{"supported":true},"reasoning":{"supported":true}},"limit":{"context":1000000}},
				{"id":"text","type":"chat","modalities":{"input":["text"]},"go":{"monthly_usage":{"go":10}},"capabilities":{"tools":{"supported":true},"reasoning":{"effort":["high","max"]}},"limit":{"context":1000000}}
			]}`)
					return
				}
				calls.Add(1)
				var wire struct {
					Model     string
					Reasoning struct{ Effort string }
					Input     json.RawMessage
				}
				if err := json.NewDecoder(r.Body).Decode(&wire); err != nil {
					t.Error(err)
					return
				}
				if wire.Model != "vision" || wire.Reasoning.Effort != "" || !strings.Contains(string(wire.Input), "input_image") || strings.Contains(string(wire.Input), "rejected-turn") {
					t.Errorf("invalid request after switch: model=%s effort=%s", wire.Model, wire.Reasoning.Effort)
				}
				w.Header().Set("Content-Type", "text/event-stream")
				emitResponsesEvent(t, w, "response.output_text.delta", map[string]any{"item_id": "msg", "output_index": 0, "delta": "ok"})
				emitResponsesEvent(t, w, "response.completed", map[string]any{"response": map[string]any{"id": "resp", "model": wire.Model, "status": "completed", "output": []any{}}})
			})
			backend, err := openairesponses.New(openairesponses.Config{
				BaseURL: "https://gateway.invalid/v1", Profile: &profile, Model: "vision", HTTPClient: &http.Client{Transport: transport},
				APIKey: func(context.Context) (string, error) { return "fixture", nil },
			})
			if err != nil {
				t.Fatal(err)
			}
			// A legacy default may specify high even though this model has no selectable effort.
			bridge := &adkbridge.Bridge{Backend: backend, DefaultModel: "vision", Thinking: model.ThinkingRequest{Level: model.ThinkingHigh}, ContextEstimator: &contextusage.Estimator{}}
			root, err := llmagent.New(llmagent.Config{Name: "test_agent", Model: bridge})
			if err != nil {
				t.Fatal(err)
			}
			services, err := runtime.NewPersistentServices(t.Context(), filepath.Join(t.TempDir(), "chat.db"))
			if err != nil {
				t.Fatal(err)
			}
			defer services.Close()
			run, err := runner.New(runner.Config{AppName: "tuka", Agent: root, SessionService: services.Sessions})
			if err != nil {
				t.Fatal(err)
			}
			server, err := NewServer(Config{AppName: "tuka", Sessions: services.Sessions, InternalAPIKey: testInternalAPIKey, DefaultModel: profile.ID,
				Runtimes: map[string]ModelRuntime{profile.ID: {Runner: run, MainLLM: bridge}}})
			if err != nil {
				t.Fatal(err)
			}
			send := func(body string) string {
				t.Helper()
				req := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(body))
				setTestIdentity(req, "user")
				rec := httptest.NewRecorder()
				server.ServeHTTP(rec, req)
				if rec.Code != 200 {
					t.Fatal(rec.Body.String())
				}
				return rec.Body.String()
			}
			image := base64.StdEncoding.EncodeToString(testPNG(t, 2, 2))
			first := send(fmt.Sprintf(`{"message":"image","images":[{"name":"a.png","mimeType":"image/png","data":%q}]}`, image))
			var started struct{ SessionID string }
			if err := json.Unmarshal(parseSSE(t, []byte(first))[0].Data, &started); err != nil || started.SessionID == "" || strings.Contains(first, "event: error") {
				t.Fatal(first)
			}
			for _, explicit := range []bool{true, false} {
				selection := `,"chatModel":{"id":"text","thinkingLevel":"high"}`
				if !explicit {
					// A conversation following settings must also validate an implicit switch.
					bridge.SetDefaults("text", model.ThinkingHigh)
					selection = ""
				}
				text := send(fmt.Sprintf(`{"sessionId":%q,"message":"rejected-turn"%s}`, started.SessionID, selection))
				if calls.Load() != 1 || !strings.Contains(text, `"code":"model_switch_context_exceeded"`) ||
					!strings.Contains(text, "包含图片") || !strings.Contains(text, `"previousModel":"vision"`) || strings.Contains(text, "rejected-turn") {
					t.Fatal(text)
				}
			}
			last := send(fmt.Sprintf(`{"sessionId":%q,"message":"continue","chatModel":{"id":"vision"}}`, started.SessionID))
			if strings.Contains(last, "event: error") {
				t.Fatal(last)
			}
			if calls.Load() != 2 {
				t.Fatalf("got %d upstream calls", calls.Load())
			}
		})
	}
}
