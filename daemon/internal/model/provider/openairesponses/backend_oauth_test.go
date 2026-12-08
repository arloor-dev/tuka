package openairesponses

import (
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"sync/atomic"
	"testing"

	"github.com/arloor/tuka/daemon/internal/contracts"
	tukemodel "github.com/arloor/tuka/daemon/internal/model"
)

func TestOpenAIOAuthProfileWireCompatibility(t *testing.T) {
	profile := OpenAIOAuthProfile()

	// Server compaction must be rejected by New() under SIWC profile.
	if _, err := New(Config{
		Model:            "gpt-6.2-sol",
		APIKey:           func(context.Context) (string, error) { return "tok", nil },
		Profile:          &profile,
		CompactThreshold: 100_000,
	}); contracts.CodeOf(err) != contracts.ErrUnsupportedCapability {
		t.Fatalf("expected ErrUnsupportedCapability when CompactThreshold > 0 with SIWC profile, got %v", err)
	}

	var captured map[string]any
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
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
	stream, err := backend.Stream(context.Background(), tukemodel.Request{
		Model:           "gpt-6.2-sol",
		Store:           true, // Must still be forced to false on wire!
		MaxOutputTokens: 16384,
		Temperature:     &temp,
		Thinking:        tukemodel.ThinkingRequest{Level: tukemodel.ThinkingOff, PreserveItems: true},
		Messages: []tukemodel.Message{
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
	if captured["instructions"] != "You are Tuka.\n\nBe concise." {
		t.Fatalf("instructions = %#v, want combined leading system messages", captured["instructions"])
	}
	for _, forbidden := range []string{"max_output_tokens", "temperature", "context_management"} {
		if _, exists := captured[forbidden]; exists {
			t.Fatalf("SIWC payload must omit %q, got %#v", forbidden, captured[forbidden])
		}
	}
	inputItems, ok := captured["input"].([]any)
	if !ok || len(inputItems) != 2 {
		t.Fatalf("expected 2 input items (user + mid-turn developer), got %#v", captured["input"])
	}
	first := inputItems[0].(map[string]any)
	second := inputItems[1].(map[string]any)
	if first["role"] != "user" {
		t.Fatalf("first input role = %#v, want user", first["role"])
	}
	if second["role"] != "developer" {
		t.Fatalf("mid-turn system message role = %#v, want developer", second["role"])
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
	_, err = backend.Stream(context.Background(), tukemodel.Request{
		Model:    "gpt-6.2-sol",
		Messages: []tukemodel.Message{{Role: "user", Content: "hi"}},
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

	stream, err := backend.Stream(context.Background(), tukemodel.Request{
		Model:    "gpt-6.2-sol",
		Messages: []tukemodel.Message{{Role: "user", Content: "hi"}},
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
