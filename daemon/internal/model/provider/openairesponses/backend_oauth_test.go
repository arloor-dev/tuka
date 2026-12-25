package openairesponses

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
)

func TestOpenAIOAuthProfileWireCompatibility(t *testing.T) {
	profile := OpenAIOAuthProfile()

	var captured map[string]any
	var capturedHeaders http.Header
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		capturedHeaders = r.Header.Clone()
		raw, _ := io.ReadAll(r.Body)
		if err := json.Unmarshal(raw, &captured); err != nil {
			t.Errorf("unmarshal request body: %v", err)
		}
		w.Header().Set("Content-Type", "text/event-stream")
		_, _ = w.Write([]byte("event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_siwc\",\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"ok\"}]}]}}\n\n"))
	}))
	t.Cleanup(srv.Close)

	backend, err := New(Config{
		BaseURL: srv.URL,
		Model:   "gpt-6.2-sol",
		APIKey:  func(context.Context) (string, error) { return "oauth_access_token", nil },
		Profile: &profile,
	})
	if err != nil {
		t.Fatalf("New: %v", err)
	}

	temp := float32(0.7)
	stream, err := backend.Stream(context.Background(), tukamodel.Request{
		Model:           "gpt-6.2-sol",
		Store:           true, // Must still be forced to false on wire!
		MaxOutputTokens: 16384,
		Temperature:     &temp,
		PromptCacheKey:  "tuke-session-v2:abcdef0123456789",
		Thinking:        tukamodel.ThinkingRequest{Level: tukamodel.ThinkingOff, PreserveItems: true},
		Messages: []tukamodel.Message{
			{Role: "system", Content: "You are Tuka."},
			{Role: "system", Content: "Be concise."},
			{Role: "user", Content: "Hello"},
			{Role: "system", Content: "Mid-turn reminder"},
		},
	})
	if err != nil {
		t.Fatalf("Stream: %v", err)
	}
	for _, streamErr := range stream {
		if streamErr != nil {
			t.Fatalf("stream error: %v", streamErr)
		}
	}

	if captured["store"] != false {
		t.Fatalf("store = %#v, want false", captured["store"])
	}
	if captured["stream"] != true {
		t.Fatalf("stream = %#v, want true", captured["stream"])
	}
	if captured["prompt_cache_key"] != "tuke-session-v2:abcdef0123456789" {
		t.Fatalf("prompt_cache_key = %#v, want session cache key", captured["prompt_cache_key"])
	}
	if got := capturedHeaders.Get("session_id"); got != "tuke-session-v2:abcdef0123456789" {
		t.Fatalf("session_id header = %q, want %q", got, "tuke-session-v2:abcdef0123456789")
	}
	for _, forbidden := range []string{"instructions", "max_output_tokens", "temperature", "context_management"} {
		if _, exists := captured[forbidden]; exists {
			t.Fatalf("SIWC payload must omit %q, got %#v", forbidden, captured[forbidden])
		}
	}
	inputItems, ok := captured["input"].([]any)
	if !ok || len(inputItems) != 4 {
		t.Fatalf("expected 4 input items (2 leading developer + user + mid-turn developer), got %#v", captured["input"])
	}
	wantRoles := []string{"developer", "developer", "user", "developer"}
	for idx, want := range wantRoles {
		got := inputItems[idx].(map[string]any)["role"]
		if got != want {
			t.Fatalf("input[%d].role = %#v, want %q", idx, got, want)
		}
	}
}

func TestSIWCUsageLimitExceededIsNotRetryable(t *testing.T) {
	profile := OpenAIOAuthProfile()
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(http.StatusTooManyRequests)
		_, _ = w.Write([]byte(`{"error":{"code":"subscription_sharing_usage_limit_exceeded","message":"limit reached"}}`))
	}))
	t.Cleanup(srv.Close)

	backend, err := New(Config{
		BaseURL: srv.URL,
		Model:   "gpt-6.2-sol",
		APIKey:  func(context.Context) (string, error) { return "tok", nil },
		Profile: &profile,
	})
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	_, err = backend.Stream(context.Background(), tukamodel.Request{
		Model:    "gpt-6.2-sol",
		Messages: []tukamodel.Message{{Role: "user", Content: "hi"}},
	})
	var ce *contracts.Error
	if err == nil {
		t.Fatal("expected error")
	}
	if contracts.CodeOf(err) != contracts.ErrRateLimited {
		t.Fatalf("code = %v, want rate_limited", contracts.CodeOf(err))
	}
	if ok := func() bool {
		if e, ok := err.(*contracts.Error); ok {
			ce = e
			return true
		}
		return false
	}(); !ok || ce.Retryable {
		t.Fatalf("SIWC usage limit error must not be retryable: %+v", err)
	}
	if msg, _ := ce.Details[contracts.ErrorDetailUserMessage].(string); !strings.Contains(msg, "订阅共享用量上限") {
		t.Fatalf("expected user-facing SIWC message in Details, got %#v", ce.Details)
	}
}

func TestSIWCUsageLimitExceededInSSEStreamIsNotRetryable(t *testing.T) {
	cases := []struct {
		name string
		body string
	}{
		{
			name: "stream_error_event",
			body: "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\"code\":\"subscription_sharing_usage_limit_exceeded\",\"message\":\"limit reached\"}}\n\n",
		},
		{
			name: "response_failed_event",
			body: "event: response.failed\ndata: {\"type\":\"response.failed\",\"response\":{\"id\":\"resp_1\",\"status\":\"failed\",\"error\":{\"code\":\"subscription_sharing_usage_limit_exceeded\",\"message\":\"limit reached\"}}}\n\n",
		},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			profile := OpenAIOAuthProfile()
			srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				w.Header().Set("Content-Type", "text/event-stream")
				_, _ = w.Write([]byte(tc.body))
			}))
			t.Cleanup(srv.Close)

			backend, err := New(Config{
				BaseURL: srv.URL,
				Model:   "gpt-6.3-astra",
				APIKey:  func(context.Context) (string, error) { return "tok", nil },
				Profile: &profile,
			})
			if err != nil {
				t.Fatalf("New: %v", err)
			}
			stream, err := backend.Stream(context.Background(), tukamodel.Request{
				Model:    "gpt-6.3-astra",
				Messages: []tukamodel.Message{{Role: "user", Content: "hi"}},
			})
			if err != nil {
				t.Fatalf("Stream: %v", err)
			}
			var gotErr error
			for _, streamErr := range stream {
				if streamErr != nil {
					gotErr = streamErr
				}
			}
			var ce *contracts.Error
			if !errors.As(gotErr, &ce) {
				t.Fatalf("expected contracts.Error, got %v", gotErr)
			}
			if ce.Code != contracts.ErrRateLimited || ce.Retryable {
				t.Fatalf("code=%s retryable=%t, want rate_limited / false (err=%v)", ce.Code, ce.Retryable, ce)
			}
			if msg, _ := ce.Details[contracts.ErrorDetailUserMessage].(string); !strings.Contains(msg, "订阅共享用量上限") {
				t.Fatalf("expected user-facing SIWC message in Details, got %#v", ce.Details)
			}
		})
	}
}

func TestBackendRefreshesOAuthTokenOnceOn401(t *testing.T) {
	var attempts atomic.Int32
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		n := attempts.Add(1)
		auth := r.Header.Get("Authorization")
		if n == 1 {
			if auth != "Bearer expired_token" {
				t.Errorf("first request auth = %q, want Bearer expired_token", auth)
			}
			w.WriteHeader(http.StatusUnauthorized)
			_, _ = w.Write([]byte(`{"error":{"message":"token expired"}}`))
			return
		}
		if auth != "Bearer fresh_token" {
			t.Errorf("retry request auth = %q, want Bearer fresh_token", auth)
		}
		w.Header().Set("Content-Type", "text/event-stream")
		_, _ = w.Write([]byte("event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"ok\"}]}],\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n"))
	}))
	t.Cleanup(srv.Close)

	var refreshCalls atomic.Int32
	backend, err := New(Config{
		BaseURL: srv.URL,
		Model:   "gpt-6.2-sol",
		APIKey:  func(context.Context) (string, error) { return "expired_token", nil },
		OnAuthRejected: func(_ context.Context, rejected string) (string, error) {
			refreshCalls.Add(1)
			if rejected != "expired_token" {
				t.Errorf("rejected key = %q, want expired_token", rejected)
			}
			return "fresh_token", nil
		},
	})
	if err != nil {
		t.Fatalf("New: %v", err)
	}

	stream, err := backend.Stream(context.Background(), tukamodel.Request{
		Model:    "gpt-6.2-sol",
		Messages: []tukamodel.Message{{Role: "user", Content: "hi"}},
	})
	if err != nil {
		t.Fatalf("Stream failed after refresh retry: %v", err)
	}
	for _, streamErr := range stream {
		if streamErr != nil {
			t.Fatalf("stream error: %v", streamErr)
		}
	}

	if attempts.Load() != 2 {
		t.Fatalf("attempts = %d, want 2", attempts.Load())
	}
	if refreshCalls.Load() != 1 {
		t.Fatalf("refreshCalls = %d, want 1", refreshCalls.Load())
	}
}

func TestOpenAIPromptCacheDiagnosticsTracksAndParsesResponses(t *testing.T) {
	var requests []map[string]any
	var turn atomic.Int32
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		raw, _ := io.ReadAll(r.Body)
		var body map[string]any
		if err := json.Unmarshal(raw, &body); err != nil {
			t.Errorf("unmarshal body: %v", err)
		}
		requests = append(requests, body)
		n := turn.Add(1)
		w.Header().Set("Content-Type", "text/event-stream")
		switch n {
		case 1:
			_, _ = w.Write([]byte("event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_turn_1\",\"model\":\"gpt-6.2-sol\",\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"ok1\"}]}],\"usage\":{\"input_tokens\":5000,\"output_tokens\":5,\"total_tokens\":5005}}}\n\n"))
		case 2:
			_, _ = w.Write([]byte("event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_turn_2\",\"model\":\"gpt-6.2-sol\",\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"ok2\"}]}],\"usage\":{\"input_tokens\":5100,\"input_tokens_details\":{\"cached_tokens\":0},\"output_tokens\":5,\"total_tokens\":5105},\"prompt_cache_diagnostics\":{\"type\":\"cache_miss\",\"reason\":\"tools_changed\",\"cache_missed_tokens\":4900,\"comparison_reusable_tokens\":5000}}}\n\n"))
		default:
			_, _ = w.Write([]byte("event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_turn_3\",\"model\":\"gpt-6.2-sol\",\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"ok3\"}]}],\"usage\":{\"input_tokens\":5200,\"input_tokens_details\":{\"cached_tokens\":5000},\"output_tokens\":5,\"total_tokens\":5205},\"prompt_cache_diagnostics\":{\"type\":\"cache_hit\"}}}\n\n"))
		}
	}))
	t.Cleanup(srv.Close)

	profile := OpenAIOAuthProfile()
	backend, err := New(Config{
		BaseURL:                      srv.URL,
		Model:                        "gpt-6.2-sol",
		APIKey:                       func(context.Context) (string, error) { return "tok", nil },
		Profile:                      &profile,
		EnablePromptCacheDiagnostics: true,
	})
	if err != nil {
		t.Fatalf("New: %v", err)
	}

	runTurn := func(req tukamodel.Request) *tukamodel.PromptCacheDiagnostics {
		t.Helper()
		stream, err := backend.Stream(context.Background(), req)
		if err != nil {
			t.Fatalf("Stream: %v", err)
		}
		var diag *tukamodel.PromptCacheDiagnostics
		for ev, streamErr := range stream {
			if streamErr != nil {
				t.Fatalf("stream err: %v", streamErr)
			}
			if ev.Type == tukamodel.EventResponseDone {
				diag = ev.PromptCacheDiagnostics
			}
		}
		return diag
	}

	// Turn 1: no previous response yet -> prompt_cache_options must be omitted.
	diag1 := runTurn(tukamodel.Request{
		Model:          "gpt-6.2-sol",
		PromptCacheKey: "sess-key-1",
		Messages:       []tukamodel.Message{{Role: "user", Content: "t1"}},
	})
	if diag1 != nil {
		t.Fatalf("turn 1 diagnostics = %+v, want nil", diag1)
	}
	if _, exists := requests[0]["prompt_cache_options"]; exists {
		t.Fatalf("turn 1 must omit prompt_cache_options, got %#v", requests[0]["prompt_cache_options"])
	}

	// Turn 2: automatically uses resp_turn_1 as comparison_response_id (and omits mode/ttl).
	diag2 := runTurn(tukamodel.Request{
		Model:          "gpt-6.2-sol",
		PromptCacheKey: "sess-key-1",
		Messages:       []tukamodel.Message{{Role: "user", Content: "t2"}},
	})
	opts2, ok := requests[1]["prompt_cache_options"].(map[string]any)
	if !ok || opts2["comparison_response_id"] != "resp_turn_1" {
		t.Fatalf("turn 2 prompt_cache_options = %#v, want comparison_response_id=resp_turn_1", requests[1]["prompt_cache_options"])
	}
	for _, forbidden := range []string{"mode", "ttl", "prewarm"} {
		if _, exists := opts2[forbidden]; exists {
			t.Fatalf("prompt_cache_options must omit %q on gpt-6.2-sol, got %#v", forbidden, opts2)
		}
	}
	if diag2 == nil || diag2.Type != "cache_miss" || diag2.Reason != "tools_changed" ||
		diag2.CacheMissedTokens != 4900 || diag2.ComparisonReusableTokens != 5000 {
		t.Fatalf("turn 2 diagnostics = %+v", diag2)
	}

	// Turn 3: explicit comparison_response_id overrides tracked response ID.
	diag3 := runTurn(tukamodel.Request{
		Model:                           "gpt-6.2-sol",
		PromptCacheKey:                  "sess-key-1",
		PromptCacheComparisonResponseID: "resp_explicit_override",
		Messages:                        []tukamodel.Message{{Role: "user", Content: "t3"}},
	})
	opts3, ok := requests[2]["prompt_cache_options"].(map[string]any)
	if !ok || opts3["comparison_response_id"] != "resp_explicit_override" {
		t.Fatalf("turn 3 prompt_cache_options = %#v, want explicit override", requests[2]["prompt_cache_options"])
	}
	if diag3 == nil || diag3.Type != "cache_hit" {
		t.Fatalf("turn 3 diagnostics = %+v, want cache_hit", diag3)
	}
}

func TestNonOpenAIProfilesOmitPromptCacheOptionsAndSessionHeader(t *testing.T) {
	for _, profile := range []ProviderProfile{DeepSeekProfile(), GrokProfile()} {
		t.Run(profile.ID, func(t *testing.T) {
			var capturedBody map[string]any
			var capturedHeaders http.Header
			srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				capturedHeaders = r.Header.Clone()
				raw, _ := io.ReadAll(r.Body)
				_ = json.Unmarshal(raw, &capturedBody)
				w.Header().Set("Content-Type", "text/event-stream")
				_, _ = w.Write([]byte("event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"ok\"}]}]}}\n\n"))
			}))
			t.Cleanup(srv.Close)

			p := profile
			model := "test-model"
			if p.FixedModel != "" {
				model = p.FixedModel
			}
			backend, err := New(Config{
				BaseURL:                      srv.URL,
				Model:                        model,
				APIKey:                       func(context.Context) (string, error) { return "tok", nil },
				Profile:                      &p,
				EnablePromptCacheDiagnostics: true,
			})
			if err != nil {
				t.Fatalf("New: %v", err)
			}
			stream, err := backend.Stream(context.Background(), tukamodel.Request{
				Model:                           model,
				PromptCacheKey:                  "sess-key",
				PromptCacheComparisonResponseID: "resp_prev",
				Messages:                        []tukamodel.Message{{Role: "user", Content: "hi"}},
			})
			if err != nil {
				t.Fatalf("Stream: %v", err)
			}
			for _, streamErr := range stream {
				if streamErr != nil {
					t.Fatalf("stream error: %v", streamErr)
				}
			}
			if _, exists := capturedBody["prompt_cache_options"]; exists {
				t.Fatalf("%s must omit prompt_cache_options, got %#v", profile.ID, capturedBody["prompt_cache_options"])
			}
			if got := capturedHeaders.Get("session_id"); got != "" {
				t.Fatalf("%s must omit session_id header, got %q", profile.ID, got)
			}
		})
	}
}

func TestLiveOpenAIOAuthPromptCache(t *testing.T) {
	if os.Getenv("TUKA_LIVE_OPENAI_OAUTH_TEST") != "1" {
		t.Skip("set TUKA_LIVE_OPENAI_OAUTH_TEST=1 to run live Sign in with ChatGPT prompt cache test")
	}
	accessToken := strings.TrimSpace(os.Getenv("TUKA_OPENAI_OAUTH_TOKEN"))
	if accessToken == "" {
		oauthPath := strings.TrimSpace(os.Getenv("TUKA_OPENAI_OAUTH_FILE"))
		if oauthPath == "" {
			home, err := os.UserHomeDir()
			if err != nil {
				t.Fatalf("home dir: %v", err)
			}
			oauthPath = filepath.Join(home, "Library", "Application Support", "tuka", "openai-oauth.json")
		}
		raw, err := os.ReadFile(oauthPath)
		if err != nil {
			t.Fatalf("read %s: %v", oauthPath, err)
		}
		var creds struct {
			AccessToken      string `json:"access_token"`
			AccessTokenCamel string `json:"accessToken"`
			ExpiresAt        string `json:"expiresAt"`
			Token            *struct {
				AccessToken      string `json:"access_token"`
				AccessTokenCamel string `json:"accessToken"`
			} `json:"token"`
		}
		if err := json.Unmarshal(raw, &creds); err != nil {
			t.Fatalf("parse oauth file: %v", err)
		}
		if creds.ExpiresAt != "" {
			if exp, err := time.Parse(time.RFC3339Nano, creds.ExpiresAt); err == nil && time.Now().After(exp) {
				t.Skipf("cached OAuth access token in %s expired at %s; refresh via tukad or pass TUKA_OPENAI_OAUTH_TOKEN", oauthPath, creds.ExpiresAt)
			}
		}
		accessToken = strings.TrimSpace(creds.AccessToken)
		if accessToken == "" {
			accessToken = strings.TrimSpace(creds.AccessTokenCamel)
		}
		if accessToken == "" && creds.Token != nil {
			accessToken = strings.TrimSpace(creds.Token.AccessToken)
			if accessToken == "" {
				accessToken = strings.TrimSpace(creds.Token.AccessTokenCamel)
			}
		}
		if accessToken == "" {
			t.Fatal("access_token is empty in oauth file")
		}
	}

	profile := OpenAIOAuthProfile()
	backend, err := New(Config{
		BaseURL:                      DefaultBaseURL,
		Model:                        "gpt-6.2-sol",
		APIKey:                       func(context.Context) (string, error) { return accessToken, nil },
		Profile:                      &profile,
		Logger:                       slog.Default(),
		EnablePromptCacheDiagnostics: true,
	})
	if err != nil {
		t.Fatalf("New: %v", err)
	}

	var sb strings.Builder
	tag := fmt.Sprintf("tuka-go-live-cache-%d", time.Now().UnixNano())
	for i := 1; i <= 300; i++ {
		fmt.Fprintf(&sb, "Rule #%04d: Verify deterministic prefix caching and developer role framing for module_%04d (%s).\n", i, i, tag)
	}
	systemPrompt := sb.String()
	cacheKey := "tuka-live-oauth-cache:" + tag

	messages := []tukamodel.Message{
		{Role: "system", Content: systemPrompt},
		{Role: "user", Content: "Reply with exactly: OK1"},
	}
	var maxHitRate float64
	for turn := 1; turn <= 4; turn++ {
		stream, err := backend.Stream(context.Background(), tukamodel.Request{
			Model:          "gpt-6.2-sol",
			PromptCacheKey: cacheKey,
			Thinking:       tukamodel.ThinkingRequest{Level: tukamodel.ThinkingLow, PreserveItems: true},
			Messages:       messages,
		})
		if err != nil {
			t.Fatalf("turn %d Stream: %v", turn, err)
		}
		var usage contracts.TokenUsage
		var diag *tukamodel.PromptCacheDiagnostics
		var text strings.Builder
		var opaque []json.RawMessage
		for ev, streamErr := range stream {
			if streamErr != nil {
				t.Fatalf("turn %d stream err: %v", turn, streamErr)
			}
			switch ev.Type {
			case tukamodel.EventTextDelta:
				text.WriteString(ev.Delta)
			case tukamodel.EventUsage:
				if ev.Usage != nil {
					usage = *ev.Usage
				}
			case tukamodel.EventResponseDone:
				diag = ev.PromptCacheDiagnostics
				opaque = ev.OpaqueItems
			}
		}
		hitRate := 0.0
		if usage.InputTokens > 0 {
			hitRate = float64(usage.CacheReadTokens) / float64(usage.InputTokens) * 100
		}
		if turn > 1 && hitRate > maxHitRate {
			maxHitRate = hitRate
		}
		t.Logf("turn=%d in=%d cached=%d (%.1f%%) uncached=%d diag=%+v",
			turn, usage.InputTokens, usage.CacheReadTokens, hitRate, usage.InputUncachedTokens, diag)

		var rawOpaque json.RawMessage
		if len(opaque) > 0 {
			rawOpaque, _ = json.Marshal(opaque)
		}
		messages = append(messages,
			tukamodel.Message{Role: "assistant", Content: text.String(), RawItems: rawOpaque},
			tukamodel.Message{Role: "user", Content: fmt.Sprintf("Reply with exactly: OK%d", turn+1)},
		)
		time.Sleep(1500 * time.Millisecond)
	}
	if maxHitRate < 50 {
		t.Fatalf("expected >=50%% cache hit rate on turns 2..4, got max %.1f%%", maxHitRate)
	}
}

func TestInitialUsageOnlyFromCompleteSingleStepResponses(t *testing.T) {
	for _, tc := range []struct {
		name, suffix, output, counts string
		grok                         bool
		wantInitial, wantWindow      int64
	}{
		{name: "oauth clean", wantInitial: 100},
		{name: "truncated", suffix: `,"truncation":"auto"`},
		{name: "web search count only", suffix: `,"tool_usage":{"web_search":{"num_requests":8}}`},
		{name: "web search output", output: `,{"id":"search-1","type":"web_search_call","status":"completed"}`},
		{name: "incomplete", suffix: `,"incomplete_details":{"reason":"max_output_tokens"}`},
		{name: "grok clean", grok: true, counts: `,"context_details":{"input_tokens":100,"output_tokens":10}`, wantInitial: 100, wantWindow: 110},
		{name: "grok cumulative", grok: true, counts: `,"context_details":{"input_tokens":20,"output_tokens":10}`, wantWindow: 30},
		{name: "grok missing context details", grok: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			eventType, status := "response.completed", "completed"
			if tc.name == "incomplete" {
				eventType, status = "response.incomplete", "incomplete"
			}
			body := fmt.Sprintf("event: %s\ndata: {\"type\":%q,\"response\":{\"id\":\"test\",\"model\":\"fixture-v1\",\"status\":%q,\"output\":[{\"type\":\"message\",\"role\":\"assistant\"}%s],\"usage\":{\"input_tokens\":100,\"output_tokens\":10,\"total_tokens\":110%s}%s}}\n\n", eventType, eventType, status, tc.output, tc.counts, tc.suffix)
			profile := OpenAIOAuthProfile()
			if tc.grok {
				profile = GrokProfile()
			}
			backend, err := New(Config{Model: "fixture", APIKey: func(context.Context) (string, error) { return "fixture", nil }, Profile: &profile})
			if err != nil {
				t.Fatal(err)
			}
			var seen bool
			for ev, err := range backend.decode(t.Context(), func() {}, &http.Response{Body: io.NopCloser(strings.NewReader(body))}, "fixture", "", "", true, false) {
				if err != nil {
					t.Fatal(err)
				}
				if ev.Type != tukamodel.EventUsage {
					continue
				}
				seen = true
				if ev.InitialInputTokens != tc.wantInitial || ev.ContextWindowTokens != tc.wantWindow || ev.Usage.InputTokens != 100 || ev.Usage.TotalTokens != 110 {
					t.Fatalf("initial=%d, window=%d, usage=%+v", ev.InitialInputTokens, ev.ContextWindowTokens, ev.Usage)
				}
			}
			if !seen {
				t.Fatal("missing usage event")
			}
		})
	}
}
