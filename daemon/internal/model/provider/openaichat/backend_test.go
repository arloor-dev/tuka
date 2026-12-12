package openaichat

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"testing/synctest"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	tukemodel "github.com/arloor/tuka/daemon/internal/model"
)

func TestFinishWaitsForTailUsageAndDone(t *testing.T) {
	temperature := float32(0.7)
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		var wire map[string]any
		if err := json.NewDecoder(request.Body).Decode(&wire); err != nil {
			t.Errorf("decode request: %v", err)
			return
		}
		if _, present := wire["temperature"]; present {
			t.Errorf("temperature must be omitted while thinking: %#v", wire["temperature"])
		}
		thinking, _ := wire["thinking"].(map[string]any)
		if thinking["type"] != "enabled" || wire["reasoning_effort"] != "high" {
			t.Errorf("thinking payload=%#v effort=%#v", thinking, wire["reasoning_effort"])
		}
		messages, _ := wire["messages"].([]any)
		assistant := messages[0].(map[string]any)
		if assistant["reasoning_content"] != "prior reasoning" {
			t.Errorf("reasoning replay=%#v", assistant)
		}

		writer.Header().Set("Content-Type", "text/event-stream")
		_, _ = writer.Write([]byte("data: {\"id\":\"resp-1\",\"choices\":[{\"delta\":{\"reasoning_content\":\"check\"}}]}\n\n"))
		_, _ = writer.Write([]byte("data: {\"id\":\"resp-1\",\"choices\":[{\"delta\":{\"content\":\"answer\"}}]}\n\n"))
		_, _ = writer.Write([]byte("data: {\"id\":\"resp-1\",\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call-1\",\"function\":{\"name\":\"lookup\",\"arguments\":\"{\\\"q\\\":\"}}]} }]}\n\n"))
		_, _ = writer.Write([]byte("data: {\"id\":\"resp-1\",\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"x\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n"))
		_, _ = writer.Write([]byte("data: {\"id\":\"resp-1\",\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5,\"total_tokens\":15,\"prompt_cache_hit_tokens\":4,\"prompt_cache_miss_tokens\":6,\"completion_tokens_details\":{\"reasoning_tokens\":2}}}\n\n"))
		_, _ = writer.Write([]byte("data: [DONE]\n\n"))
	}))
	defer server.Close()

	backend := mustBackend(t, Config{
		ID: "deepseek", BaseURL: server.URL,
		APIKey: func(context.Context) (string, error) { return "fixture-key", nil },
	})
	stream, err := backend.Stream(context.Background(), tukemodel.Request{
		Model: "fixture",
		Messages: []tukemodel.Message{{
			Role: "assistant", Thinking: "prior reasoning",
			ToolCalls: []tukemodel.ToolCall{{ID: "prior-call", Name: "lookup", Arguments: json.RawMessage(`{"q":"old"}`)}},
		}},
		Tools:       []tukemodel.ToolDefinition{{Name: "lookup", Parameters: json.RawMessage(`{"type":"object"}`)}},
		Temperature: &temperature,
		Thinking:    tukemodel.ThinkingRequest{Level: tukemodel.ThinkingHigh},
	})
	if err != nil {
		t.Fatal(err)
	}

	var types []tukemodel.EventType
	var usage *contracts.TokenUsage
	var call *tukemodel.ToolCall
	for event, streamErr := range stream {
		if streamErr != nil {
			t.Fatal(streamErr)
		}
		types = append(types, event.Type)
		if event.Type == tukemodel.EventUsage {
			usage = event.Usage
		}
		if event.Type == tukemodel.EventToolCallEnd {
			call = event.ToolCall
		}
	}
	usageIndex, doneIndex := indexOf(types, tukemodel.EventUsage), indexOf(types, tukemodel.EventResponseDone)
	if usageIndex < 0 || doneIndex <= usageIndex {
		t.Fatalf("event order=%v", types)
	}
	if usage == nil || usage.CacheReadTokens != 4 || usage.InputUncachedTokens != 6 ||
		usage.CacheWriteTokens != 0 || usage.ReasoningTokens != 2 {
		t.Fatalf("usage=%#v", usage)
	}
	if call == nil || call.Name != "lookup" || string(call.Arguments) != `{"q":"x"}` {
		t.Fatalf("tool call=%#v", call)
	}
}

func TestCleanEOFAfterFinishIsNotSuccess(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
		writer.Header().Set("Content-Type", "text/event-stream")
		_, _ = writer.Write([]byte("data: {\"id\":\"truncated\",\"choices\":[{\"delta\":{\"content\":\"partial\"},\"finish_reason\":\"stop\"}]}\n\n"))
	}))
	defer server.Close()
	backend := mustBackend(t, Config{
		ID: "deepseek", BaseURL: server.URL,
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	stream, err := backend.Stream(context.Background(), tukemodel.Request{Model: "fixture"})
	if err != nil {
		t.Fatal(err)
	}
	var done bool
	var gotErr error
	for event, streamErr := range stream {
		done = done || event.Type == tukemodel.EventResponseDone
		if streamErr != nil {
			gotErr = streamErr
		}
	}
	if done || contracts.CodeOf(gotErr) != contracts.ErrProviderProtocol {
		t.Fatalf("done=%v error=%v", done, gotErr)
	}
}

func TestDoneWithoutFinishReasonIsNotSuccess(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
		writer.Header().Set("Content-Type", "text/event-stream")
		_, _ = writer.Write([]byte("data: {\"id\":\"missing-finish\",\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n"))
		_, _ = writer.Write([]byte("data: [DONE]\n\n"))
	}))
	defer server.Close()
	backend := mustBackend(t, Config{
		ID: "deepseek", BaseURL: server.URL,
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	stream, err := backend.Stream(context.Background(), tukemodel.Request{Model: "fixture"})
	if err != nil {
		t.Fatal(err)
	}
	var done bool
	var gotErr error
	for event, streamErr := range stream {
		done = done || event.Type == tukemodel.EventResponseDone
		if streamErr != nil {
			gotErr = streamErr
		}
	}
	if done || contracts.CodeOf(gotErr) != contracts.ErrProviderProtocol {
		t.Fatalf("done=%v error=%v", done, gotErr)
	}
}

func TestRequestDeadlineHasTypedError(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
		time.Sleep(100 * time.Millisecond)
		writer.Header().Set("Content-Type", "text/event-stream")
		_, _ = writer.Write([]byte("data: [DONE]\n\n"))
	}))
	defer server.Close()
	backend := mustBackend(t, Config{
		ID: "deepseek", BaseURL: server.URL, RequestTimeout: 25 * time.Millisecond,
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	_, err := backend.Stream(context.Background(), tukemodel.Request{Model: "fixture"})
	if contracts.CodeOf(err) != contracts.ErrTimeout {
		t.Fatalf("error=%v code=%s", err, contracts.CodeOf(err))
	}
}

func TestResponseLimitHasTypedError(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
		writer.Header().Set("Content-Type", "text/event-stream")
		_, _ = writer.Write([]byte("data: " + strings.Repeat("x", 256) + "\n\n"))
	}))
	defer server.Close()
	backend := mustBackend(t, Config{
		ID: "deepseek", BaseURL: server.URL, MaxBody: 64, MaxEventBytes: 64,
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	stream, err := backend.Stream(context.Background(), tukemodel.Request{Model: "fixture"})
	if err != nil {
		t.Fatal(err)
	}
	var gotErr error
	for _, streamErr := range stream {
		if streamErr != nil {
			gotErr = streamErr
		}
	}
	if contracts.CodeOf(gotErr) != contracts.ErrOutputLimit {
		t.Fatalf("error=%v code=%s", gotErr, contracts.CodeOf(gotErr))
	}
}

func TestCredentialErrorsAndProviderBodiesDoNotLeakKey(t *testing.T) {
	const canary = "key-canary-do-not-log"
	backend := mustBackend(t, Config{
		ID: "deepseek", BaseURL: "https://example.invalid",
		APIKey: func(context.Context) (string, error) { return "", errors.New(canary) },
	})
	_, err := backend.Stream(context.Background(), tukemodel.Request{Model: "fixture"})
	if err == nil || strings.Contains(err.Error(), canary) {
		t.Fatalf("credential resolver leaked through error: %v", err)
	}

	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
		http.Error(writer, "rejected "+canary, http.StatusUnauthorized)
	}))
	defer server.Close()
	backend = mustBackend(t, Config{
		ID: "deepseek", BaseURL: server.URL,
		APIKey: func(context.Context) (string, error) { return canary, nil },
	})
	_, err = backend.Stream(context.Background(), tukemodel.Request{Model: "fixture"})
	if err == nil || strings.Contains(err.Error(), canary) {
		t.Fatalf("provider body leaked credential: %v", err)
	}
}

func TestProviderRedirectDoesNotForwardCredential(t *testing.T) {
	var redirectedAuthorization string
	destination := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		redirectedAuthorization = request.Header.Get("Authorization")
		writer.WriteHeader(http.StatusOK)
	}))
	defer destination.Close()
	source := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
		writer.Header().Set("Location", destination.URL+"/capture")
		writer.WriteHeader(http.StatusTemporaryRedirect)
	}))
	defer source.Close()

	backend := mustBackend(t, Config{
		ID: "deepseek", BaseURL: source.URL,
		APIKey: func(context.Context) (string, error) { return "redirect-canary", nil },
	})
	_, err := backend.Stream(context.Background(), tukemodel.Request{Model: "fixture"})
	if err == nil || redirectedAuthorization != "" {
		t.Fatalf("error=%v redirected Authorization=%q", err, redirectedAuthorization)
	}
}

func TestProviderHTTPStatusClassification(t *testing.T) {
	for _, test := range []struct {
		name   string
		status int
		code   contracts.ErrorCode
	}{
		{name: "forbidden", status: http.StatusForbidden, code: contracts.ErrPermissionDenied},
		{name: "rate limited", status: http.StatusTooManyRequests, code: contracts.ErrRateLimited},
	} {
		t.Run(test.name, func(t *testing.T) {
			server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
				writer.WriteHeader(test.status)
			}))
			defer server.Close()
			backend := mustBackend(t, Config{
				ID: "deepseek", BaseURL: server.URL,
				APIKey: func(context.Context) (string, error) { return "fixture", nil },
			})
			_, err := backend.Stream(context.Background(), tukemodel.Request{Model: "fixture"})
			if contracts.CodeOf(err) != test.code {
				t.Fatalf("status=%d error=%v code=%s", test.status, err, contracts.CodeOf(err))
			}
		})
	}
}

func TestModelDiscoveryReturnsFallbackAndTypedError(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
		writer.WriteHeader(http.StatusUnauthorized)
	}))
	defer server.Close()
	backend := mustBackend(t, Config{
		ID: "deepseek", BaseURL: server.URL, RemoteDiscovery: true,
		Models: []tukemodel.ModelDescriptor{{ID: "configured-model"}},
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	models, err := backend.DiscoverModels(context.Background())
	if len(models) != 1 || models[0].ID != "configured-model" || contracts.CodeOf(err) != contracts.ErrAuthRequired {
		t.Fatalf("models=%#v error=%v code=%s", models, err, contracts.CodeOf(err))
	}
}

type chatRoundTripFunc func(*http.Request) (*http.Response, error)

func (f chatRoundTripFunc) RoundTrip(r *http.Request) (*http.Response, error) { return f(r) }

type chatFailingReadCloser struct {
	prefix []byte
	err    error
}

func (r *chatFailingReadCloser) Read(p []byte) (int, error) {
	if len(r.prefix) > 0 {
		n := copy(p, r.prefix)
		r.prefix = r.prefix[n:]
		return n, nil
	}
	return 0, r.err
}

func (r *chatFailingReadCloser) Close() error { return nil }

func TestChatMidStreamTransportErrorIsUnavailableAndRetryable(t *testing.T) {
	client := &http.Client{
		Transport: chatRoundTripFunc(func(_ *http.Request) (*http.Response, error) {
			return &http.Response{
				StatusCode: http.StatusOK,
				Header:     http.Header{"Content-Type": []string{"text/event-stream"}},
				Body: &chatFailingReadCloser{
					prefix: []byte("data: {\"id\":\"chat-1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\n"),
					err:    io.ErrUnexpectedEOF,
				},
			}, nil
		}),
	}
	backend := mustBackend(t, Config{
		ID: "deepseek", BaseURL: "https://api.example/v1", HTTPClient: client,
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	stream, err := backend.Stream(context.Background(), tukemodel.Request{Model: "fixture"})
	if err != nil {
		t.Fatal(err)
	}
	var gotErr error
	for _, streamErr := range stream {
		if streamErr != nil {
			gotErr = streamErr
		}
	}
	var providerErr *contracts.Error
	if !errors.As(gotErr, &providerErr) || providerErr.Code != contracts.ErrUnavailable || !providerErr.Retryable {
		t.Fatalf("error = %#v, want retryable ErrUnavailable", gotErr)
	}
}

func TestChatInvalidUTF8RemainsNonRetryableProtocolError(t *testing.T) {
	client := &http.Client{
		Transport: chatRoundTripFunc(func(_ *http.Request) (*http.Response, error) {
			return &http.Response{
				StatusCode: http.StatusOK,
				Header:     http.Header{"Content-Type": []string{"text/event-stream"}},
				Body:       io.NopCloser(bytes.NewReader([]byte{'d', 'a', 't', 'a', ':', ' ', 0xff, '\n', '\n'})),
			}, nil
		}),
	}
	backend := mustBackend(t, Config{
		ID: "deepseek", BaseURL: "https://api.example/v1", HTTPClient: client,
		APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	stream, err := backend.Stream(context.Background(), tukemodel.Request{Model: "fixture"})
	if err != nil {
		t.Fatal(err)
	}
	var gotErr error
	for _, streamErr := range stream {
		if streamErr != nil {
			gotErr = streamErr
		}
	}
	var providerErr *contracts.Error
	if !errors.As(gotErr, &providerErr) || providerErr.Code != contracts.ErrProviderProtocol || providerErr.Retryable {
		t.Fatalf("error = %#v, want non-retryable ErrProviderProtocol", gotErr)
	}
}

func mustBackend(t *testing.T, config Config) *Backend {
	t.Helper()
	backend, err := New(config)
	if err != nil {
		t.Fatal(err)
	}
	return backend
}

func indexOf(events []tukemodel.EventType, target tukemodel.EventType) int {
	for index, event := range events {
		if event == target {
			return index
		}
	}
	return -1
}

func TestChatJSONResponseFormatOnWire(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var payload struct {
			Format map[string]string `json:"response_format"`
		}
		if err := json.NewDecoder(r.Body).Decode(&payload); err != nil || payload.Format["type"] != "json_object" {
			t.Errorf("unexpected format=%v err=%v", payload.Format, err)
		}
		w.Header().Set("Content-Type", "text/event-stream")
		_, _ = io.WriteString(w, "data: {\"id\":\"fixture\",\"choices\":[{\"delta\":{\"content\":\"{}\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
	}))
	defer server.Close()
	b := mustBackend(t, Config{
		ID: "deepseek", BaseURL: server.URL, APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	stream, err := b.Stream(t.Context(), tukemodel.Request{
		Model: "fixture", ResponseMIMEType: "application/json",
		Messages: []tukemodel.Message{{Role: "user", Content: "Return JSON"}},
	})
	if err != nil {
		t.Fatal(err)
	}
	for _, err := range stream {
		if err != nil {
			t.Fatal(err)
		}
	}
}

func TestStreamIdleTimeout(t *testing.T) {
	const timeout = 400 * time.Millisecond
	for _, silent := range []bool{false, true} {
		name := "active"
		if silent {
			name = "silent"
		}
		t.Run(name, func(t *testing.T) {
			synctest.Test(t, func(t *testing.T) {
				client := &http.Client{Transport: chatRoundTripFunc(func(r *http.Request) (*http.Response, error) {
					_ = r.Body.Close()
					reader, writer := io.Pipe()
					go func() {
						defer func() { _ = writer.CloseWithError(r.Context().Err()) }()
						for range 5 {
							if _, err := io.WriteString(writer, ": heartbeat\n\n"); err != nil {
								return
							}
							if silent {
								<-r.Context().Done()
								return
							}
							select {
							case <-time.After(100 * time.Millisecond):
							case <-r.Context().Done():
								return
							}
						}
						_, _ = io.WriteString(writer, "data: {\"id\":\"fixture\",\"choices\":[{\"delta\":{\"content\":\"done\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
					}()
					return &http.Response{
						StatusCode: http.StatusOK, Body: reader,
						Header: http.Header{"Content-Type": {"text/event-stream"}},
					}, nil
				})}
				backend := mustBackend(t, Config{
					ID: "deepseek", BaseURL: "https://fixture.invalid", HTTPClient: client,
					APIKey: func(context.Context) (string, error) { return "fixture", nil },
				})
				ctx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
				defer cancel()
				started := time.Now()
				stream, err := backend.Stream(ctx, tukemodel.Request{
					Model: "fixture", RequestTimeout: timeout,
					Messages: []tukemodel.Message{{Role: "user", Content: "hello"}},
				})
				if err != nil {
					t.Fatal(err)
				}
				var done bool
				for event, streamErr := range stream {
					if streamErr != nil {
						err = streamErr
						break
					}
					done = done || event.Type == tukemodel.EventResponseDone
				}
				if silent {
					var providerErr *contracts.Error
					if done || !errors.As(err, &providerErr) || providerErr.Code != contracts.ErrTimeout || ctx.Err() != nil {
						t.Fatalf("done=%v stream error=%v parent error=%v", done, err, ctx.Err())
					}
				} else if !done || err != nil || time.Since(started) <= timeout {
					t.Fatalf("done=%v stream error=%v elapsed=%v", done, err, time.Since(started))
				}
			})
		})
	}
}

func TestToolChoiceNone(t *testing.T) {
	var seen []map[string]any
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var payload map[string]any
		if err := json.NewDecoder(r.Body).Decode(&payload); err != nil {
			t.Errorf("decode payload: %v", err)
		}
		seen = append(seen, payload)
		w.Header().Set("Content-Type", "text/event-stream")
		_, _ = io.WriteString(w, "data: {\"id\":\"fixture\",\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
	}))
	defer server.Close()
	b := mustBackend(t, Config{
		ID: "deepseek", BaseURL: server.URL, APIKey: func(context.Context) (string, error) { return "fixture", nil },
	})
	base := tukemodel.Request{
		Model:    "fixture",
		Messages: []tukemodel.Message{{Role: "user", Content: "summarize"}},
		Tools:    []tukemodel.ToolDefinition{{Name: "lookup", Parameters: json.RawMessage(`{"type":"object"}`)}},
	}
	for _, choice := range []tukemodel.ToolChoiceMode{tukemodel.ToolChoiceAuto, tukemodel.ToolChoiceNone} {
		req := base
		req.ToolChoice = choice
		stream, err := b.Stream(t.Context(), req)
		if err != nil {
			t.Fatal(err)
		}
		for _, err := range stream {
			if err != nil {
				t.Fatal(err)
			}
		}
	}
	if len(seen) != 2 {
		t.Fatalf("seen = %d, want 2", len(seen))
	}
	if _, present := seen[0]["tool_choice"]; present {
		t.Fatalf("auto request should omit tool_choice, got %#v", seen[0]["tool_choice"])
	}
	if seen[1]["tool_choice"] != "none" {
		t.Fatalf("none request tool_choice = %#v, want \"none\"", seen[1]["tool_choice"])
	}
	if tools, _ := seen[1]["tools"].([]any); len(tools) != 1 {
		t.Fatalf("tools should stay declared with tool_choice=none, got %#v", seen[1]["tools"])
	}
}
