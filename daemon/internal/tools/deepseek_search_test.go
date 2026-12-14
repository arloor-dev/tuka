package tools

import (
	"context"
	"encoding/json"
	"errors"
	"iter"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/genai"
)

func TestDeepSeekSearchEndpointResolution(t *testing.T) {
	tests := []struct {
		name    string
		baseURL string
		want    string
		wantErr bool
	}{
		{name: "empty defaults to official", baseURL: "", want: "https://api.deepseek.com/v1/tools/search"},
		{name: "root host", baseURL: "https://api.deepseek.com", want: "https://api.deepseek.com/v1/tools/search"},
		{name: "root host trailing slash", baseURL: "https://api.deepseek.com/", want: "https://api.deepseek.com/v1/tools/search"},
		{name: "with v1 suffix", baseURL: "https://api.deepseek.com/v1", want: "https://api.deepseek.com/v1/tools/search"},
		{name: "with v1 trailing slash", baseURL: "https://api.deepseek.com/v1/", want: "https://api.deepseek.com/v1/tools/search"},
		{name: "custom proxy path", baseURL: "https://proxy.example/deepseek", want: "https://proxy.example/deepseek/v1/tools/search"},
		{name: "custom proxy with v1", baseURL: "https://proxy.example/deepseek/v1", want: "https://proxy.example/deepseek/v1/tools/search"},
		{name: "rejects query string", baseURL: "https://api.deepseek.com?a=1", wantErr: true},
		{name: "rejects userinfo", baseURL: "https://user:pass@api.deepseek.com", wantErr: true},
		{name: "rejects file scheme", baseURL: "file:///etc/passwd", wantErr: true},
	}
	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			got, err := DeepSeekSearchEndpoint(tc.baseURL)
			if tc.wantErr {
				if err == nil {
					t.Fatalf("expected error for %q, got %q", tc.baseURL, got)
				}
				return
			}
			if err != nil {
				t.Fatalf("DeepSeekSearchEndpoint(%q): %v", tc.baseURL, err)
			}
			if got != tc.want {
				t.Fatalf("DeepSeekSearchEndpoint(%q) = %q, want %q", tc.baseURL, got, tc.want)
			}
		})
	}
}

func TestDeepSeekSearchContractAndNormalization(t *testing.T) {
	const canary = "sk-deepseek-secret-canary"
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost {
			t.Errorf("method = %q, want POST", r.Method)
		}
		if r.URL.Path != "/v1/tools/search" {
			t.Errorf("path = %q, want /v1/tools/search", r.URL.Path)
		}
		if got := r.Header.Get("Authorization"); got != "Bearer "+canary {
			t.Errorf("Authorization = %q", got)
		}
		var body map[string]any
		if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
			t.Fatalf("decode request: %v", err)
		}
		if body["query"] != "DeepSeek V4" || body["count"] != float64(5) || body["ori_question"] != "When was DeepSeek V4 released?" || body["need_content"] != false {
			t.Errorf("unexpected request body: %#v", body)
		}
		w.Header().Set("Content-Type", "application/json")
		w.Header().Set("X-Request-Id", "ds-req-42")
		_, _ = w.Write([]byte(`{
			"results": [
				{
					"rerank_score": 2.45,
					"title": " DeepSeek V4 Release ",
					"url": "HTTP://Example.COM:80/v4#frag",
					"site_name": " Example News ",
					"date": "2026-10-17T08:00:00Z",
					"authority": 4,
					"snippet": " short\nsnippet ",
					"summary": " detailed summary for llm ",
					"content": ""
				},
				{
					"rerank_score": 2.0,
					"title": "Duplicate",
					"url": "http://example.com/v4"
				},
				{
					"rerank_score": 1.9,
					"title": "Unsafe",
					"url": "file:///etc/passwd"
				},
				{
					"rerank_score": 1.8,
					"title": "Second",
					"url": "https://deepseek.com/news?ref=1#top",
					"site_name": null,
					"date": null,
					"authority": 3,
					"snippet": "second snippet",
					"summary": "second summary"
				}
			]
		}`))
	}))
	defer server.Close()

	service, err := NewDeepSeekSearchService(DeepSeekSearchConfig{
		HTTPClient:  server.Client(),
		BaseURL:     server.URL,
		APIKey:      canary,
		MaxAttempts: 1,
	})
	if err != nil {
		t.Fatalf("NewDeepSeekSearchService: %v", err)
	}
	out, err := service.Search(context.Background(), DeepSeekSearchInput{
		Query:       " DeepSeek V4 ",
		Count:       intPointer(5),
		OriQuestion: " When was DeepSeek V4 released? ",
	})
	if err != nil {
		t.Fatalf("Search: %v", err)
	}
	if out.Provider != deepSeekSearchProvider || out.RequestID != "ds-req-42" {
		t.Fatalf("metadata = %#v", out)
	}
	if len(out.Results) != 2 {
		t.Fatalf("results len = %d, want 2: %#v", len(out.Results), out.Results)
	}
	first := out.Results[0]
	if first.Rank != 1 || first.URL != "http://example.com/v4" || first.Title != "DeepSeek V4 Release" ||
		first.Site != "Example News" || first.PublishedAt != "2026-10-17T08:00:00Z" ||
		first.Snippet != "short snippet" || first.Summary != "detailed summary for llm" ||
		first.RerankScore != 2.45 || first.Authority != 4 {
		t.Errorf("first result = %#v", first)
	}
	second := out.Results[1]
	if second.Rank != 2 || second.URL != "https://deepseek.com/news?ref=1" || second.Site != "" || second.PublishedAt != "" {
		t.Errorf("second result = %#v", second)
	}
}

func TestDeepSeekSearchTypedErrorsAndNoSecretLeak(t *testing.T) {
	const canary = "sk-do-not-leak-deepseek"
	tests := []struct {
		name        string
		status      int
		body        string
		contentType string
		want        ErrorCode
	}{
		{name: "unauthorized", status: http.StatusUnauthorized, body: `{"error":"bad key"}`, want: ErrorAuthRequired},
		{name: "payment required", status: http.StatusPaymentRequired, body: `{"error":"insufficient balance"}`, want: ErrorPermissionDenied},
		{name: "unprocessable", status: http.StatusUnprocessableEntity, body: `{"error":"bad query"}`, want: ErrorInvalidArgument},
		{name: "rate limited", status: http.StatusTooManyRequests, body: `{"error":"rate limit"}`, want: ErrorRateLimited},
		{name: "server error", status: http.StatusInternalServerError, body: `{"error":"boom"}`, want: ErrorUnavailable},
		{name: "non json", status: http.StatusOK, contentType: "text/html", body: "<html>secret</html>", want: ErrorProtocol},
		{name: "malformed json", status: http.StatusOK, contentType: "application/json", body: `{`, want: ErrorProtocol},
	}
	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
				if tc.contentType != "" {
					w.Header().Set("Content-Type", tc.contentType)
				}
				w.WriteHeader(tc.status)
				_, _ = w.Write([]byte(tc.body))
			}))
			defer server.Close()
			service, err := NewDeepSeekSearchService(DeepSeekSearchConfig{
				HTTPClient:  server.Client(),
				BaseURL:     server.URL,
				APIKey:      canary,
				MaxAttempts: 1,
			})
			if err != nil {
				t.Fatalf("NewDeepSeekSearchService: %v", err)
			}
			_, err = service.Search(context.Background(), DeepSeekSearchInput{Query: "test"})
			if code, ok := ErrorCodeOf(err); !ok || code != tc.want {
				t.Fatalf("error = %v, code = %q, want %q", err, code, tc.want)
			}
			if strings.Contains(err.Error(), canary) || (tc.body != "" && strings.Contains(err.Error(), tc.body)) {
				t.Fatalf("error leaked secret/body: %v", err)
			}
		})
	}
}

func TestDeepSeekSearchValidationAndToolDeclaration(t *testing.T) {
	for _, tc := range []struct {
		name  string
		input DeepSeekSearchInput
	}{
		{name: "empty query", input: DeepSeekSearchInput{}},
		{name: "whitespace query", input: DeepSeekSearchInput{Query: "   "}},
		{name: "too long query", input: DeepSeekSearchInput{Query: strings.Repeat("字", 129)}},
		{name: "control char query", input: DeepSeekSearchInput{Query: "hello\x00world"}},
		{name: "zero count", input: DeepSeekSearchInput{Query: "ok", Count: intPointer(0)}},
		{name: "too large count", input: DeepSeekSearchInput{Query: "ok", Count: intPointer(51)}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			_, err := validateDeepSeekSearchInput(tc.input)
			if code, ok := ErrorCodeOf(err); !ok || code != ErrorInvalidArgument {
				t.Fatalf("error = %v, code = %q, want invalid_argument", err, code)
			}
		})
	}

	normalized, err := validateDeepSeekSearchInput(DeepSeekSearchInput{
		Query:       strings.Repeat("字", 128),
		OriQuestion: strings.Repeat("问", 200),
	})
	if err != nil {
		t.Fatalf("128-rune query rejected: %v", err)
	}
	if normalized.count != defaultDeepSeekSearchCount {
		t.Fatalf("default count = %d, want %d", normalized.count, defaultDeepSeekSearchCount)
	}
	if len([]rune(normalized.oriQuestion)) != maxDeepSeekSearchQueryChars {
		t.Fatalf("oriQuestion rune len = %d, want %d", len([]rune(normalized.oriQuestion)), maxDeepSeekSearchQueryChars)
	}

	searchTool, err := NewDeepSeekSearchTool(DeepSeekSearchConfig{APIKey: "sk-schema-canary"})
	if err != nil {
		t.Fatalf("NewDeepSeekSearchTool: %v", err)
	}
	if searchTool.Name() != "web_search" {
		t.Fatalf("tool name = %q, want web_search", searchTool.Name())
	}
	declarer, ok := searchTool.(interface{ Declaration() *genai.FunctionDeclaration })
	if !ok {
		t.Fatal("tool does not expose a function declaration")
	}
	schema, err := json.Marshal(declarer.Declaration().ParametersJsonSchema)
	if err != nil {
		t.Fatalf("marshal schema: %v", err)
	}
	if strings.Contains(strings.ToLower(string(schema)), "sk-schema-canary") || strings.Contains(strings.ToLower(string(schema)), "api_key") {
		t.Fatalf("schema leaked secret: %s", schema)
	}
}

func TestDeepSeekSearchRetriesTransientErrorAndDoesNotFollowRedirect(t *testing.T) {
	var calls int
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		calls++
		if calls == 1 {
			w.WriteHeader(http.StatusTooManyRequests)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"results":[]}`))
	}))
	defer server.Close()

	service, err := NewDeepSeekSearchService(DeepSeekSearchConfig{
		HTTPClient:  server.Client(),
		BaseURL:     server.URL,
		APIKey:      "sk-test",
		Timeout:     2 * time.Second,
		MaxAttempts: 2,
	})
	if err != nil {
		t.Fatal(err)
	}
	out, err := service.Search(context.Background(), DeepSeekSearchInput{Query: "retry me"})
	if err != nil {
		t.Fatalf("Search: %v", err)
	}
	if calls != 2 || len(out.Results) != 0 {
		t.Fatalf("calls=%d out=%#v", calls, out)
	}

	redirectTargetHit := false
	redirectTarget := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		redirectTargetHit = true
		w.WriteHeader(http.StatusOK)
	}))
	defer redirectTarget.Close()

	redirector := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		http.Redirect(w, r, redirectTarget.URL, http.StatusTemporaryRedirect)
	}))
	defer redirector.Close()

	redirectSvc, err := NewDeepSeekSearchService(DeepSeekSearchConfig{
		HTTPClient:  redirector.Client(),
		BaseURL:     redirector.URL,
		APIKey:      "sk-test",
		MaxAttempts: 1,
	})
	if err != nil {
		t.Fatal(err)
	}
	_, err = redirectSvc.Search(context.Background(), DeepSeekSearchInput{Query: "redirect"})
	var typed *ToolError
	if !errors.As(err, &typed) || typed.Code != ErrorProtocol {
		t.Fatalf("expected protocol error on redirect, got %v", err)
	}
	if redirectTargetHit {
		t.Fatal("redirect target was contacted; Authorization header could leak")
	}
}

type stubDeclarationLLM struct{}

func (stubDeclarationLLM) Name() string { return "stub" }
func (stubDeclarationLLM) GenerateContent(context.Context, *adkmodel.LLMRequest, bool) iter.Seq2[*adkmodel.LLMResponse, error] {
	return func(func(*adkmodel.LLMResponse, error) bool) {}
}

func TestDeepSeekNativeAndModelSearchToolDeclarationsAreIdentical(t *testing.T) {
	nativeTool, err := NewDeepSeekSearchTool(DeepSeekSearchConfig{APIKey: "sk-fixture"})
	if err != nil {
		t.Fatalf("NewDeepSeekSearchTool: %v", err)
	}
	hostedTool, err := NewModelSearchTool(stubDeclarationLLM{})
	if err != nil {
		t.Fatalf("NewModelSearchTool: %v", err)
	}
	type declarer interface{ Declaration() *genai.FunctionDeclaration }
	nativeDecl := nativeTool.(declarer).Declaration()
	hostedDecl := hostedTool.(declarer).Declaration()
	if nativeDecl.Name != hostedDecl.Name {
		t.Fatalf("name mismatch: native=%q hosted=%q", nativeDecl.Name, hostedDecl.Name)
	}
	if nativeDecl.Description != hostedDecl.Description {
		t.Fatalf("description mismatch:\n  native=%q\n  hosted=%q", nativeDecl.Description, hostedDecl.Description)
	}
	nativeSchema, err := json.Marshal(nativeDecl.ParametersJsonSchema)
	if err != nil {
		t.Fatalf("marshal native schema: %v", err)
	}
	hostedSchema, err := json.Marshal(hostedDecl.ParametersJsonSchema)
	if err != nil {
		t.Fatalf("marshal hosted schema: %v", err)
	}
	if string(nativeSchema) != string(hostedSchema) {
		t.Fatalf("parameter schema mismatch:\n  native=%s\n  hosted=%s", nativeSchema, hostedSchema)
	}
}
