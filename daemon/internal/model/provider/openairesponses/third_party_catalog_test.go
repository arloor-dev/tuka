package openairesponses

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"slices"
	"strings"
	"sync/atomic"
	"testing"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/model"
)

const testConnection = "responses-0123456789abcdef0123456789abcdef"

func TestThirdPartyCatalog(t *testing.T) {
	entries, err := thirdPartyModels([]byte(`{"data":[
 {"id":"vision","input_modalities":["image"],"context_window":1048576,"max_output_tokens":393216,"asi_request_policy":{"reasoning_efforts":["low","high","max","none"],"default_reasoning_effort":"high"}},
 {"id":"org/X~1:free","pricing":{"prompt":"0"},"reasoning":{"supported_efforts":["minimal","none"],"mandatory":true},"top_provider":{"max_completion_tokens":100}},
 {"id":"inferred","supported_parameters":["tools","reasoning_effort"]},
 {"id":"empty","reasoning":{"supported_efforts":[]},"supported_parameters":["tools","reasoning"]},
 {"id":"gpt-6"},{"id":"bad","supported_parameters":["reasoning"]},{"id":"doubao-seedream-5.5"},{"id":"y:batch"},null,{}, {"id":"gpt-6"}]}`))
	if err != nil || len(entries) != 5 {
		t.Fatalf("%v %v", entries, err)
	}
	if !*entries[0].SupportsImages || entries[0].AdvertisedDefaultThinking != "high" || entries[0].TokenLimits.Context != 1048576 || !slices.Equal(entries[0].Capabilities.ThinkingLevels, []model.ThinkingLevel{"off", "low", "high", "max"}) {
		t.Fatal(entries[0])
	}
	if entries[1].ID != "org/X~1:free" || entries[1].TokenLimits.Output != 100 || !slices.Equal(entries[1].Capabilities.ThinkingLevels, []model.ThinkingLevel{"minimal"}) || !entries[2].InferredLevels || len(entries[3].Capabilities.ThinkingLevels)+len(entries[4].Capabilities.ThinkingLevels) != 0 {
		t.Fatal(entries)
	}
}
func TestThirdPartyWire(t *testing.T) {
	b := Backend{profile: ThirdPartyResponsesProfile(testConnection)}
	for _, level := range []model.ThinkingLevel{"auto", "off", "minimal", "low", "medium", "high", "xhigh", "max"} {
		req := model.Request{Model: "org/X:free", Messages: []model.Message{{Role: "system", Content: "hello"}}, Store: true}
		req.Thinking.Level = level
		req.Thinking.PreserveItems = true
		wire, err := b.toWireRequest(req)
		if err != nil {
			t.Fatal(err)
		}
		raw, err := marshalStreamingRequest(wire)
		if err != nil {
			t.Fatal(err)
		}
		var obj map[string]any
		json.Unmarshal(raw, &obj)
		include, _ := obj["include"].([]any)
		if obj["store"] != false || obj["stream"] != true || len(include) != 1 || include[0] != "reasoning.encrypted_content" || obj["input"].([]any)[0].(map[string]any)["role"] != "developer" {
			t.Fatal(string(raw))
		}
		if level == "auto" {
			if obj["reasoning"] != nil {
				t.Fatal(string(raw))
			}
		} else if effort, _ := model.MapThinking("openai", level, false); obj["reasoning"].(map[string]any)["effort"] != effort {
			t.Fatal(string(raw))
		}
	}
}

func TestThirdPartyErrorsAndOrigin(t *testing.T) {
	for _, status := range []int{307, 400, 429, 200} {
		t.Run(fmt.Sprint(status), func(t *testing.T) {
			var requests atomic.Int32
			srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				requests.Add(1)
				if r.URL.Path != "/api/v1/responses" || r.Header.Get("Authorization") != "Bearer fixture-only" || r.Header.Get("User-Agent") != model.DefaultUserAgent || r.Header.Get("session_id") != "" || r.Header.Get("x-opencode-session") != "" || r.Header.Get("X-Client-Request-Id") != "" {
					t.Error("unexpected path or header")
				}
				if status == 307 {
					w.Header().Set("Location", "/unexpected")
				}
				if status == 200 {
					w.Header().Set("Content-Type", "text/event-stream")
					fmt.Fprint(w, "event: error\ndata: {\"type\":\"error\",\"message\":\"private-upstream\"}\n\n")
					return
				}
				http.Error(w, "private-upstream fixture-only", status)
			}))
			defer srv.Close()
			var logs bytes.Buffer
			p := ThirdPartyResponsesProfile(testConnection)
			b := mustBackend(t, Config{Profile: &p, BaseURL: srv.URL + "/api/v1/", Model: "org/x", Logger: slog.New(slog.NewTextHandler(&logs, nil)), APIKey: func(context.Context) (string, error) { return "fixture-only", nil }})
			req := model.Request{RequestID: "client-only", Messages: []model.Message{{Role: "user", Content: "hello"}}, Thinking: model.ThinkingRequest{Level: model.ThinkingLow}}
			stream, err := b.Stream(t.Context(), req)
			if err == nil {
				for _, streamErr := range stream {
					if streamErr != nil {
						err = streamErr
					}
				}
			}
			if err == nil || requests.Load() != 1 {
				t.Fatal("missing error or unexpected retry/redirect")
			}
			// Credentials must never appear in logs or user-facing errors.
			if strings.Contains(logs.String()+err.Error(), "fixture-only") {
				t.Fatal("credential exposed")
			}
			// User-facing errors remain sanitized, while diagnostic logs capture upstream detail.
			if strings.Contains(err.Error(), "private-upstream") {
				t.Fatal("raw upstream error exposed to user")
			}
			if !strings.Contains(logs.String(), "private-upstream") {
				t.Fatalf("expected detailed upstream error in logs, got %q", logs.String())
			}
			var e *contracts.Error
			if !errors.As(err, &e) || (status == 429 && !e.Retryable) ||
				(status == 400 && (e.Retryable || !strings.Contains(e.Message, "请求参数被拒绝") || strings.Contains(e.Message, "思考强度"))) {
				t.Fatal("wrong retry or recovery advice")
			}
			req.Messages = []model.Message{{Role: "assistant", ReplayProvider: "responses-" + strings.Repeat("b", 32), RawItems: json.RawMessage(`[{"type":"reasoning","encrypted_content":"opaque"}]`)}}
			if _, err = b.Stream(t.Context(), req); err == nil || requests.Load() != 1 {
				t.Fatal("cross-connection replay not rejected before send")
			}
		})
	}
}

func TestThirdPartyLargeMixedCatalog(t *testing.T) {
	var raw strings.Builder
	raw.WriteString(`{"models":[{"id":"private","visibility":"hide"},{"id":"video","architecture":{"output_modalities":["video"]}},{"id":"bad","context_length":"huge"},{"slug":"only","supported_reasoning_levels":[{"effort":"none"},{"effort":"high"}],"reasoning":{"mandatory":true}},{"id":"disabled","reasoning":{"supported_efforts":["none","low"],"default_enabled":false,"default_effort":"low"}}`)
	for i := range 600 {
		fmt.Fprintf(&raw, `,{"id":"org/%d:free","pricing":{},"supported_parameters":["tools","reasoning"],"reasoning":{"supported_efforts":null},"architecture":{"input_modalities":["video"]}}`, i)
	}
	raw.WriteString(`]}`)
	options, err := thirdPartyModels([]byte(raw.String()))
	if err != nil || len(options) != 602 || !slices.Equal(options[0].Capabilities.ThinkingLevels, []model.ThinkingLevel{"high"}) || options[1].AdvertisedDefaultThinking != "off" || !options[601].InferredLevels || *options[601].SupportsImages {
		t.Fatal("unexpected capability projection")
	}
}

func TestThirdPartyHostedWebSearch(t *testing.T) {
	webSearchItem := json.RawMessage(`{"id":"ws_tp_1","type":"web_search_call","status":"completed","action":{"type":"search","query":"kimi code","sources":[{"type":"url","url":"https://example.com/kimi"}]}}`)
	var captured struct {
		Include []string         `json:"include"`
		Tools   []map[string]any `json:"tools"`
	}
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if err := json.NewDecoder(r.Body).Decode(&captured); err != nil {
			t.Errorf("decode request: %v", err)
		}
		w.Header().Set("Content-Type", "text/event-stream")
		emitSSE(t, w, "response.created", map[string]any{
			"response": map[string]any{"id": "resp_tp_search", "model": "kimi-code"},
		})
		emitSSE(t, w, "response.output_item.added", map[string]any{
			"output_index": 0,
			"item":         map[string]any{"id": "ws_tp_1", "type": "web_search_call", "status": "in_progress"},
		})
		emitSSE(t, w, "response.web_search_call.in_progress", map[string]any{
			"item_id": "ws_tp_1", "output_index": 0,
		})
		emitSSE(t, w, "response.web_search_call.searching", map[string]any{
			"item_id": "ws_tp_1", "output_index": 0,
		})
		emitSSE(t, w, "response.web_search_call.completed", map[string]any{
			"item_id": "ws_tp_1", "output_index": 0,
		})
		emitSSE(t, w, "response.output_item.done", map[string]any{
			"output_index": 0, "item": webSearchItem,
		})
		emitSSE(t, w, "response.output_text.delta", map[string]any{
			"item_id": "msg_tp_1", "output_index": 1, "delta": "Kimi result.",
		})
		emitSSE(t, w, "response.completed", map[string]any{
			"response": map[string]any{
				"id": "resp_tp_search", "model": "kimi-code", "status": "completed",
				"output": []any{
					webSearchItem,
					map[string]any{
						"id": "msg_tp_1", "type": "message", "role": "assistant", "status": "completed",
						"content": []any{map[string]any{"type": "output_text", "text": "Kimi result.", "annotations": []any{}}},
					},
				},
			},
		})
	}))
	defer srv.Close()

	p := ThirdPartyResponsesProfile(testConnection)
	b := mustBackend(t, Config{
		Profile: &p, BaseURL: srv.URL + "/v1", Model: "kimi-code",
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	stream, err := b.Stream(t.Context(), model.Request{
		Model:       "kimi-code",
		Messages:    []model.Message{{Role: "user", Content: "search kimi"}},
		Thinking:    model.ThinkingRequest{PreserveItems: true},
		HostedTools: []model.HostedToolDefinition{{Type: model.HostedToolWebSearch}},
	})
	if err != nil {
		t.Fatal(err)
	}
	var done *model.StreamEvent
	var statuses []string
	for event, streamErr := range stream {
		if streamErr != nil {
			t.Fatal(streamErr)
		}
		if event.Type == model.EventHostedToolStatus && event.HostedTool != nil {
			statuses = append(statuses, event.HostedTool.Name+":"+event.HostedTool.Status)
		}
		if event.Type == model.EventResponseDone {
			copy := event
			done = &copy
		}
	}
	if len(captured.Tools) != 1 || captured.Tools[0]["type"] != "web_search" {
		t.Fatalf("tools = %#v", captured.Tools)
	}
	if slices.Contains(captured.Include, "web_search_call.action.sources") {
		t.Fatalf("third-party should not force web_search_call.action.sources include: %v", captured.Include)
	}
	if !slices.Equal(statuses, []string{"web_search:in_progress", "web_search:searching", "web_search:completed"}) {
		t.Fatalf("statuses = %v", statuses)
	}
	if done == nil || len(done.SearchSources) != 1 || done.SearchSources[0].URL != "https://example.com/kimi" {
		t.Fatalf("done = %#v", done)
	}
	rawItems, err := json.Marshal(done.OpaqueItems)
	if err != nil {
		t.Fatal(err)
	}
	wire, err := b.toWireRequest(model.Request{
		Model: "kimi-code",
		Messages: []model.Message{
			{Role: "assistant", ReplayProvider: testConnection, Content: "Kimi result.", RawItems: rawItems},
			{Role: "user", Content: "follow up"},
		},
		HostedTools: []model.HostedToolDefinition{{Type: model.HostedToolWebSearch}},
	})
	if err != nil {
		t.Fatal(err)
	}
	rawWire, err := json.Marshal(wire)
	if err != nil || strings.Count(string(rawWire), `"type":"web_search_call"`) != 1 {
		t.Fatalf("replay wire = %s err = %v", string(rawWire), err)
	}

	for _, bad := range []model.HostedToolDefinition{
		{Type: model.HostedToolXSearch},
		{Type: model.HostedToolCode},
		{Type: "unknown"},
		{Type: model.HostedToolWebSearch, EnableImageSearch: true},
		{Type: model.HostedToolWebSearch, EnableImageUnderstanding: true},
	} {
		if _, err := b.toWireRequest(model.Request{
			Model:       "kimi-code",
			Messages:    []model.Message{{Role: "user", Content: "hi"}},
			HostedTools: []model.HostedToolDefinition{bad},
		}); err == nil {
			t.Fatalf("expected error for unsupported third-party hosted tool %+v", bad)
		}
	}
}

func TestThirdPartyCatalogDialects(t *testing.T) {
	for _, tc := range []struct {
		baseURL  string
		dialect  CatalogDialect
		endpoint string
	}{
		{"https://api.kimi.com/coding/v1", CatalogDialectKimiCode, "https://api.kimi.com/coding/v1/models"},
		{"https://api.kimi.ai/coding/v1/", CatalogDialectKimiCode, "https://api.kimi.ai/coding/v1/models"},
		{"https://opencode.ai/inference/go/openai/v1", CatalogDialectOpenCodeGo, "https://opencode.ai/inference/go/v1/models"},
		{"https://opencode.ai/inference/go/v1", CatalogDialectOpenCodeGo, "https://opencode.ai/inference/go/v1/models"},
		{"https://opencode.ai/inference/go", CatalogDialectOpenCodeGo, "https://opencode.ai/inference/go/v1/models"},
		{"https://ark.cn-beijing.volces.com/api/v3", CatalogDialectGeneric, "https://ark.cn-beijing.volces.com/api/v3/models"},
		{"https://openrouter.ai/api/v1", CatalogDialectGeneric, "https://openrouter.ai/api/v1/models"},
	} {
		gotDialect := DetectCatalogDialect(tc.baseURL)
		if gotDialect != tc.dialect {
			t.Fatalf("DetectCatalogDialect(%q) = %q, want %q", tc.baseURL, gotDialect, tc.dialect)
		}
		if gotEndpoint := catalogEndpoint(tc.baseURL, gotDialect); gotEndpoint != tc.endpoint {
			t.Fatalf("catalogEndpoint(%q) = %q, want %q", tc.baseURL, gotEndpoint, tc.endpoint)
		}
	}

	// Kimi Code dialect: flat supports_image_in / supports_reasoning / context_length.
	kimiRaw := []byte(`{"object":"list","data":[
		{"id":"k3.1-pro","display_name":"K3.1 Pro","context_length":1048576,"supports_image_in":true,"supports_video_in":true,"supports_reasoning":true},
		{"id":"kimi-for-coding","display_name":"Kimi For Coding","context_length":262144,"supports_reasoning":true},
		{"id":"kimi-non-reasoning","context_length":131072,"supports_image_in":false,"supports_reasoning":false}
	]}`)
	kimiModels, err := thirdPartyModelsForDialect(kimiRaw, CatalogDialectKimiCode, false)
	if err != nil || len(kimiModels) != 3 {
		t.Fatalf("kimiModels = %+v, err = %v", kimiModels, err)
	}
	if kimiModels[0].SupportsImages == nil || !*kimiModels[0].SupportsImages ||
		kimiModels[0].TokenLimits.Context != 1048576 ||
		!kimiModels[0].InferredLevels ||
		!slices.Equal(kimiModels[0].Capabilities.ThinkingLevels, []model.ThinkingLevel{model.ThinkingLow, model.ThinkingHigh, model.ThinkingMax}) {
		t.Fatalf("unexpected k3.1-pro descriptor: %+v", kimiModels[0])
	}
	if kimiModels[1].SupportsImages == nil || *kimiModels[1].SupportsImages || kimiModels[1].TokenLimits.Context != 262144 {
		t.Fatalf("unexpected kimi-for-coding descriptor: %+v", kimiModels[1])
	}
	if len(kimiModels[2].Capabilities.ThinkingLevels) != 0 || kimiModels[2].InferredLevels {
		t.Fatalf("unexpected non-reasoning descriptor: %+v", kimiModels[2])
	}

	// OpenCode Go dialect via third-party Responses connection: rewrites /openai/v1 -> /v1/models and parses Go schema.
	var gotPath, gotUA string
	goRaw := `{"data":[
		{"id":"deepseek-v4.1-flash","name":"DeepSeek Flash","type":"chat","modalities":{"input":["text","image"]},"limit":{"context":262144,"output":65536},"capabilities":{"tools":{"supported":true},"reasoning":{"effort":["low","high","max"],"default":{"type":"effort","value":"high"}}},"go":{"monthly_usage":{"limit":100}}},
		{"id":"embed-only","type":"embedding","capabilities":{"tools":{"supported":false}},"go":{"monthly_usage":{"limit":100}}}
	]}`
	client := &http.Client{Transport: roundTripFunc(func(r *http.Request) (*http.Response, error) {
		gotPath = r.URL.Path
		gotUA = r.Header.Get("User-Agent")
		w := httptest.NewRecorder()
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.WriteString(goRaw)
		return w.Result(), nil
	})}
	p := ThirdPartyResponsesProfile(testConnection)
	b := mustBackend(t, Config{
		Profile: &p, BaseURL: OpenCodeGoBaseURL, Model: OpenCodeGoModel, HTTPClient: client,
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	ocModels, err := b.DiscoverModels(t.Context())
	if err != nil || len(ocModels) != 1 {
		t.Fatalf("ocModels = %+v, err = %v", ocModels, err)
	}
	if gotPath != "/inference/go/v1/models" || gotUA != model.DefaultUserAgent {
		t.Fatalf("path=%q ua=%q", gotPath, gotUA)
	}
	if ocModels[0].ID != "deepseek-v4.1-flash" || ocModels[0].SupportsImages == nil || !*ocModels[0].SupportsImages ||
		ocModels[0].DefaultThinking != model.ThinkingAuto || ocModels[0].AdvertisedDefaultThinking != model.ThinkingHigh ||
		!slices.Equal(ocModels[0].Capabilities.ThinkingLevels, []model.ThinkingLevel{model.ThinkingLow, model.ThinkingHigh, model.ThinkingMax}) {
		t.Fatalf("unexpected opencode-go third-party descriptor: %+v", ocModels[0])
	}
}

func TestThirdPartyCatalogErrorLoggingRedactsKey(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("User-Agent") != model.DefaultUserAgent {
			t.Errorf("User-Agent = %q", r.Header.Get("User-Agent"))
		}
		http.Error(w, `{"error":"Kimi For Coding is only available for Coding Agents secret-key-123"}`, http.StatusForbidden)
	}))
	defer srv.Close()
	var logs bytes.Buffer
	p := ThirdPartyResponsesProfile(testConnection)
	b := mustBackend(t, Config{
		Profile: &p, BaseURL: srv.URL + "/coding/v1", Model: "k3.1-pro",
		Logger: slog.New(slog.NewTextHandler(&logs, nil)),
		APIKey: func(context.Context) (string, error) { return "secret-key-123", nil },
	})
	_, err := b.DiscoverModels(t.Context())
	if err == nil {
		t.Fatal("expected catalog error")
	}
	if strings.Contains(logs.String(), "secret-key-123") {
		t.Fatalf("API key leaked into catalog logs: %s", logs.String())
	}
	if !strings.Contains(logs.String(), "Coding Agents") || !strings.Contains(logs.String(), "status=403") {
		t.Fatalf("expected detailed catalog error log, got: %s", logs.String())
	}
}

func TestThirdPartyCustomCatalogURL(t *testing.T) {
	var defaultCatalogHits, customHits atomic.Int32
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/api/plan/v3/models":
			defaultCatalogHits.Add(1)
			w.Header().Set("Content-Type", "application/json")
			http.Error(w, `{"error":{"message":"Required authenticated query context is missing."}}`, http.StatusUnauthorized)
		case "/catalog/plan-models":
			customHits.Add(1)
			if r.Method != http.MethodGet || r.URL.RawQuery != "scope=text" ||
				r.Header.Get("Authorization") != "Bearer fixture-plan-key" ||
				r.Header.Get("User-Agent") != model.DefaultUserAgent {
				t.Errorf("unexpected custom catalog request: %s %s headers=%v", r.Method, r.URL.String(), r.Header)
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			w.Header().Set("Content-Type", "application/json")
			_, _ = fmt.Fprint(w, `{"data":[{"id":"kimi-k3.2-flash","context_window":1048576,"max_output_tokens":65536,"input_modalities":["text","image"]},{"id":"ark-code-latest"}]}`)
		case "/catalog/redirect":
			http.Redirect(w, r, "/catalog/plan-models?scope=text", http.StatusFound)
		case "/api/plan/v3/responses":
			t.Error("inference endpoint must not be called during discovery")
			w.WriteHeader(http.StatusInternalServerError)
		default:
			t.Errorf("unexpected request path %q", r.URL.Path)
			w.WriteHeader(http.StatusNotFound)
		}
	}))
	defer srv.Close()

	p := ThirdPartyResponsesProfile(testConnection)
	resolve := func(context.Context) (string, error) { return "fixture-plan-key", nil }
	customURL := srv.URL + "/catalog/plan-models?scope=text"
	b := mustBackend(t, Config{
		Profile: &p, BaseURL: srv.URL + "/api/plan/v3", CatalogURL: "  " + customURL + "  ",
		Model: "kimi-k3.2-flash", APIKey: resolve, HTTPClient: srv.Client(),
	})
	models, err := b.DiscoverModels(t.Context())
	if err != nil || len(models) != 2 || models[0].ID != "kimi-k3.2-flash" || models[0].TokenLimits.Context != 1048576 || models[0].TokenLimits.Output != 65536 {
		t.Fatalf("models = %+v, err = %v", models, err)
	}
	if defaultCatalogHits.Load() != 0 {
		t.Fatalf("default /models endpoint was contacted %d times", defaultCatalogHits.Load())
	}

	// Redirects must not be followed, especially to a custom catalog endpoint.
	bRedirect := mustBackend(t, Config{
		Profile: &p, BaseURL: srv.URL + "/api/plan/v3", CatalogURL: srv.URL + "/catalog/redirect",
		Model: "kimi-k3.2-flash", APIKey: resolve, HTTPClient: srv.Client(),
	})
	if _, err = bRedirect.DiscoverModels(t.Context()); err == nil {
		t.Fatal("expected redirect status error from custom catalog")
	} else {
		var httpErr *CatalogHTTPError
		if !errors.As(err, &httpErr) || httpErr.StatusCode != http.StatusFound {
			t.Fatalf("redirect error = %v, want 302 CatalogHTTPError", err)
		}
	}
	if customHits.Load() != 1 {
		t.Fatalf("redirect target was fetched; customHits = %d", customHits.Load())
	}

	for _, bad := range []string{"http://non-loopback.invalid/models", "https://user:pass@example.com/models", "https://example.com/models#frag"} {
		if _, err := New(Config{Profile: &p, BaseURL: srv.URL + "/api/plan/v3", CatalogURL: bad, Model: "m", APIKey: resolve}); err == nil {
			t.Fatalf("New accepted invalid CatalogURL %q", bad)
		}
	}
}

func TestSignedCatalogDiagnostics(t *testing.T) {
	for _, failure := range []string{"network", "http", "parse"} {
		t.Run(failure, func(t *testing.T) {
			var logs bytes.Buffer
			p := ThirdPartyResponsesProfile(testConnection)
			client := &http.Client{Transport: roundTripFunc(func(r *http.Request) (*http.Response, error) {
				if r.Header.Get("Authorization") != "" || r.URL.Query().Get("sig") != "private-query" {
					t.Error("unexpected anonymous request")
				}
				if failure == "network" {
					return nil, errors.New("transport failure")
				}
				w := httptest.NewRecorder()
				if failure == "http" {
					w.WriteHeader(403)
				}
				_, _ = w.WriteString(r.URL.RawQuery)
				return w.Result(), nil
			})}
			b := mustBackend(t, Config{Profile: &p, BaseURL: "https://gateway.example.com/v1", Model: "m", CatalogURL: "https://cdn.example.com/list?sig=private-query", HTTPClient: client, Logger: slog.New(slog.NewTextHandler(&logs, nil)), APIKey: func(context.Context) (string, error) { t.Fatal("anonymous discovery resolved key"); return "", nil }})
			_, err := b.DiscoverModels(t.Context())
			if err == nil || !strings.Contains(logs.String(), "cdn.example.com/list") || strings.Contains(logs.String()+err.Error(), "private-query") {
				t.Error("expected sanitized diagnostics")
			}
		})
	}
}

func TestCustomCatalogToolsValidation(t *testing.T) {
	for _, bad := range []string{`[{}]`, `["web_search"]`, `[{"type":"function","name":"shell"}]`, `[{"type":"mcp"}]`, `[{"type":"web_search"},{"type":"web_search"}]`} {
		raw := []byte(`{"data":[{"id":"m","hosted_tools":` + bad + `}]}`)
		if _, err := thirdPartyModelsForDialect(raw, CatalogDialectGeneric, true); err == nil {
			t.Errorf("accepted %s", bad)
		}
		if models, err := thirdPartyModels(raw); err != nil || len(models) != 1 || len(models[0].CatalogTools) != 0 {
			t.Error("default directory must ignore custom field")
		}
	}
	for _, dialect := range []CatalogDialect{CatalogDialectGeneric, CatalogDialectKimiCode, CatalogDialectOpenCodeGo} {
		raw := []byte(`{"data":[{"id":"m","type":"chat","go":{"monthly_usage":{"x":1}},"capabilities":{"tools":{"supported":true}},"tools":[{"type":"ignored"}],"hosted_tools":[{"type":"image_process","options":{"enabled":false,"n":9007199254740993}}]}]}`)
		models, err := thirdPartyModelsForDialect(raw, dialect, true)
		if err != nil || len(models) != 1 || len(models[0].CatalogTools) != 1 || models[0].CatalogTools[0].Type != "image_process" || !strings.Contains(models[0].CatalogTools[0].CatalogJSON(), `"n":9007199254740993`) {
			t.Errorf("dialect %s: %v %v", dialect, models, err)
		}
	}
}

func TestCustomCatalogHostedCallAndUnpositionedSources(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "text/event-stream")
		fmt.Fprint(w, `data: {"type":"response.output_item.done","output_index":0,"item":{"type":"file_search_call","id":"fs1","status":"completed"}}

data: {"type":"response.completed","response":{"id":"resp","model":"m","status":"completed","output":[{"type":"file_search_call","id":"fs1","status":"completed"},{"type":"message","id":"msg","role":"assistant","content":[{"type":"output_text","text":"result","annotations":[{"type":"url_citation","title":"example","url":"https://example.org/result"}]}]}]}}

`)
	}))
	defer srv.Close()
	p := ThirdPartyResponsesProfile(testConnection)
	b := mustBackend(t, Config{Profile: &p, BaseURL: srv.URL, CatalogURL: srv.URL + "/catalog", Model: "m", APIKey: func(context.Context) (string, error) { return "fixture", nil }})
	var tools model.CatalogTools
	if err := json.Unmarshal([]byte(`[{"type":"file_search","vector_store_ids":["vs1"]},{"type":"web_search"}]`), &tools); err != nil {
		t.Fatal(err)
	}
	stream, err := b.Stream(t.Context(), model.Request{Model: "m", Messages: []model.Message{{Role: "user", Content: "search"}}, HostedTools: tools})
	if err != nil {
		t.Fatal(err)
	}
	var called, done bool
	for e, err := range stream {
		if err != nil {
			t.Fatal(err)
		}
		if e.HostedTool != nil && e.HostedTool.Name == "file_search" && e.HostedTool.Status == "completed" {
			called = true
		}
		if e.Type == model.EventResponseDone {
			done = len(e.Citations) == 0 && len(e.SearchSources) == 1 && e.SearchSources[0].URL == "https://example.org/result"
		}
	}
	if !called || !done {
		t.Fatalf("hosted status=%v source=%v", called, done)
	}
}
