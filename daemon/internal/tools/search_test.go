package tools

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"google.golang.org/genai"
)

func intPointer(value int) *int { return &value }

func TestSearchServiceProviderContractAndNormalization(t *testing.T) {
	const canary = "canary-search-secret"
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		if request.Method != http.MethodPost {
			t.Errorf("method = %q, want POST", request.Method)
		}
		if request.URL.Path != "/search_api/web_search" {
			t.Errorf("path = %q", request.URL.Path)
		}
		if got := request.Header.Get("Authorization"); got != "Bearer "+canary {
			t.Errorf("Authorization = %q", got)
		}
		if got := request.Header.Get("Cookie"); got != "" {
			t.Errorf("unexpected Cookie %q", got)
		}
		var body map[string]any
		if err := json.NewDecoder(request.Body).Decode(&body); err != nil {
			t.Fatalf("decode request: %v", err)
		}
		if body["Query"] != "北京 攻略" || body["SearchType"] != "web" || body["Count"] != float64(3) || body["TimeRange"] != "OneYear" {
			t.Errorf("unexpected provider request: %#v", body)
		}
		filter, ok := body["Filter"].(map[string]any)
		if !ok || filter["NeedContent"] != false || filter["NeedUrl"] != true {
			t.Errorf("unexpected Filter: %#v", body["Filter"])
		}
		writer.Header().Set("Content-Type", "application/json")
		_, _ = writer.Write([]byte(`{
          "ResponseMetadata":{"RequestId":" req-123 "},
          "Result":{"LogId":"fallback","WebResults":[
            {"SortId":7,"Title":" First title ","SiteName":" Site ","Url":"HTTP://Example.COM:80/a#fragment","Snippet":" hello\n world ","PublishTime":"2026-08-07T10:00:00+08:00"},
            {"SortId":8,"Title":"duplicate","Url":"http://example.com/a"},
            {"SortId":9,"Title":"bad","Url":"file:///etc/passwd"},
            {"SortId":11,"Title":"Second","Url":"https://example.com/b?q=1#x","Snippet":"two"}
          ]}
        }`))
	}))
	defer server.Close()

	service, err := NewSearchService(SearchServiceConfig{
		HTTPClient:       server.Client(),
		CredentialSource: SearchCredentialSourceFunc(func() (string, error) { return canary, nil }),
		Endpoint:         server.URL + "/search_api/web_search",
		MaxAttempts:      1,
	})
	if err != nil {
		t.Fatalf("NewSearchService: %v", err)
	}
	if got := cap(service.semaphore); got != defaultSearchMaxConcurrent {
		t.Fatalf("default max concurrency = %d, want %d", got, defaultSearchMaxConcurrent)
	}
	output, err := service.Search(context.Background(), SearchInput{Query: " 北京 攻略 ", Limit: intPointer(3), TimeRange: "OneYear"})
	if err != nil {
		t.Fatalf("Search: %v", err)
	}
	if output.Provider != searchProvider || output.RequestID != "req-123" {
		t.Fatalf("metadata = %#v", output)
	}
	if len(output.Results) != 2 {
		t.Fatalf("results = %#v", output.Results)
	}
	first := output.Results[0]
	if first.URL != "http://example.com/a" || first.Rank != 7 || first.Title != "First title" || first.Snippet != "hello world" || first.Site != "Site" {
		t.Errorf("first result = %#v", first)
	}
	if output.Results[1].URL != "https://example.com/b?q=1" || output.Results[1].Rank != 11 {
		t.Errorf("second result = %#v", output.Results[1])
	}
}

func TestSearchServiceTypedErrorsAndNoSecretLeak(t *testing.T) {
	const canary = "do-not-leak-this-secret"
	tests := []struct {
		name        string
		status      int
		body        string
		contentType string
		want        ErrorCode
	}{
		{name: "unauthorized", status: http.StatusUnauthorized, want: ErrorAuthRequired},
		{name: "rate limited", status: http.StatusTooManyRequests, want: ErrorRateLimited},
		{name: "malformed json", status: http.StatusOK, contentType: "application/json", body: `{`, want: ErrorProtocol},
		{name: "business quota", status: http.StatusOK, contentType: "application/json", body: `{"ResponseMetadata":{"Error":{"Code":"10412"}},"Result":null}`, want: ErrorPermissionDenied},
		{name: "oversize", status: http.StatusOK, contentType: "application/json", body: strings.Repeat("x", 256), want: ErrorOutputLimit},
	}
	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
				if test.contentType != "" {
					writer.Header().Set("Content-Type", test.contentType)
				}
				writer.WriteHeader(test.status)
				_, _ = writer.Write([]byte(test.body))
			}))
			defer server.Close()
			maxBytes := int64(2 << 20)
			if test.name == "oversize" {
				maxBytes = 32
			}
			service, err := NewSearchService(SearchServiceConfig{
				HTTPClient:       server.Client(),
				CredentialSource: SearchCredentialSourceFunc(func() (string, error) { return canary, nil }),
				Endpoint:         server.URL,
				MaxAttempts:      1,
				MaxResponseBytes: maxBytes,
			})
			if err != nil {
				t.Fatalf("NewSearchService: %v", err)
			}
			_, err = service.Search(context.Background(), SearchInput{Query: "test"})
			if code, ok := ErrorCodeOf(err); !ok || code != test.want {
				t.Fatalf("error = %v, code = %q, want %q", err, code, test.want)
			}
			if strings.Contains(err.Error(), canary) || strings.Contains(err.Error(), test.body) && test.body != "" {
				t.Fatalf("error leaked secret/body: %v", err)
			}
		})
	}
}

func TestSearchValidationAndEnvironmentCredential(t *testing.T) {
	for _, test := range []struct {
		name  string
		input SearchInput
	}{
		{name: "empty query", input: SearchInput{}},
		{name: "long query", input: SearchInput{Query: strings.Repeat("界", 101)}},
		{name: "zero limit", input: SearchInput{Query: "x", Limit: intPointer(0)}},
		{name: "large limit", input: SearchInput{Query: "x", Limit: intPointer(51)}},
		{name: "bad range", input: SearchInput{Query: "x", TimeRange: "Yesterday"}},
		{name: "reversed range", input: SearchInput{Query: "x", TimeRange: "2026-02-02..2026-01-01"}},
	} {
		t.Run(test.name, func(t *testing.T) {
			_, err := validateSearchInput(test.input)
			if code, ok := ErrorCodeOf(err); !ok || code != ErrorInvalidArgument {
				t.Fatalf("error = %v, code = %q", err, code)
			}
		})
	}

	t.Setenv("WEB_SEARCH_API_KEY", "")
	_, err := NewSearchTool()
	if code, ok := ErrorCodeOf(err); !ok || code != ErrorAuthRequired {
		t.Fatalf("missing credential error = %v", err)
	}
	t.Setenv("WEB_SEARCH_API_KEY", "schema-canary")
	searchTool, err := NewSearchTool()
	if err != nil {
		t.Fatalf("NewSearchTool: %v", err)
	}
	if searchTool.Name() != "web_search" {
		t.Fatalf("tool name = %q", searchTool.Name())
	}
	declarer, ok := searchTool.(interface {
		Declaration() *genai.FunctionDeclaration
	})
	if !ok {
		t.Fatal("tool does not expose a function declaration")
	}
	schema, err := json.Marshal(declarer.Declaration().ParametersJsonSchema)
	if err != nil {
		t.Fatalf("marshal schema: %v", err)
	}
	for _, forbidden := range []string{"schema-canary", "api_key", "authorization", "cookie", "proxy", "provider_body"} {
		if strings.Contains(strings.ToLower(string(schema)), forbidden) {
			t.Errorf("schema contains forbidden value %q: %s", forbidden, schema)
		}
	}
}

func TestSearchRetriesAreBoundedByContext(t *testing.T) {
	var calls int
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
		calls++
		writer.WriteHeader(http.StatusInternalServerError)
	}))
	defer server.Close()
	service, err := NewSearchService(SearchServiceConfig{
		HTTPClient:       server.Client(),
		CredentialSource: SearchCredentialSourceFunc(func() (string, error) { return "test", nil }),
		Endpoint:         server.URL,
		Timeout:          2 * time.Second,
		MaxAttempts:      2,
	})
	if err != nil {
		t.Fatal(err)
	}
	_, err = service.Search(context.Background(), SearchInput{Query: "test"})
	if calls != 2 {
		t.Fatalf("calls = %d, want 2", calls)
	}
	var typed *ToolError
	if !errors.As(err, &typed) || typed.Code != ErrorUnavailable || !typed.Retryable {
		t.Fatalf("error = %#v", err)
	}
}

func TestSearchRetriesSymbolicProviderRateLimit(t *testing.T) {
	var calls int
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, _ *http.Request) {
		calls++
		writer.Header().Set("Content-Type", "application/json")
		if calls == 1 {
			_, _ = writer.Write([]byte(`{
              "ResponseMetadata":{
                "RequestId":"rate-limited-request",
                "Error":{"CodeN":700429,"Code":"rate_limit_exceeded","Message":"rate limit exceeded"}
              }
            }`))
			return
		}
		_, _ = writer.Write([]byte(`{
          "ResponseMetadata":{"RequestId":"successful-retry"},
          "Result":{"WebResults":[]}
        }`))
	}))
	defer server.Close()

	service, err := NewSearchService(SearchServiceConfig{
		HTTPClient:       server.Client(),
		CredentialSource: SearchCredentialSourceFunc(func() (string, error) { return "test", nil }),
		Endpoint:         server.URL,
		Timeout:          2 * time.Second,
		MaxAttempts:      2,
	})
	if err != nil {
		t.Fatal(err)
	}
	output, err := service.Search(context.Background(), SearchInput{Query: "test"})
	if err != nil {
		t.Fatalf("Search: %v", err)
	}
	if calls != 2 {
		t.Fatalf("calls = %d, want 2", calls)
	}
	if output.RequestID != "successful-retry" {
		t.Fatalf("request ID = %q, want successful-retry", output.RequestID)
	}
}

func FuzzSearchTimeRange(f *testing.F) {
	f.Add("OneDay")
	f.Add("2025-01-01..2026-01-01")
	f.Add("not-a-range")
	f.Fuzz(func(t *testing.T, value string) {
		_ = validTimeRange(value)
	})
}
