package tools

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"math/rand/v2"
	"mime"
	"net/http"
	"net/url"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/arloor/tuka/daemon/internal/model"
	"google.golang.org/adk/v2/agent"
	adktool "google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
)

const (
	defaultDeepSeekSearchBaseURL = "https://api.deepseek.com"
	deepSeekSearchProvider       = "deepseek_search"
	defaultDeepSeekSearchCount   = 10
	maxDeepSeekSearchCount       = 50
	maxDeepSeekSearchQueryChars  = 128
	defaultDeepSeekSearchTimeout = 20 * time.Second
)

// DeepSeekSearchInput is the tool input contract for DeepSeek's native standalone Search API.
type DeepSeekSearchInput struct {
	Query       string `json:"query" jsonschema:"Search query, 1 to 128 Unicode characters. Supports site:, -site:, quoted phrases, and date filters."`
	Count       *int   `json:"count,omitempty" jsonschema:"Maximum number of results, from 1 to 50; defaults to 10."`
	OriQuestion string `json:"ori_question,omitempty" jsonschema:"Optional original user question (up to 128 Unicode characters) to improve query intent understanding."`
}

type DeepSeekSearchResult struct {
	Title       string  `json:"title,omitempty"`
	URL         string  `json:"url"`
	Snippet     string  `json:"snippet,omitempty"`
	Summary     string  `json:"summary,omitempty"`
	Site        string  `json:"site,omitempty"`
	PublishedAt string  `json:"published_at,omitempty"`
	RerankScore float64 `json:"rerank_score,omitempty"`
	Authority   int     `json:"authority,omitempty"`
	Rank        int     `json:"rank"`
}

type DeepSeekSearchOutput struct {
	Results   []DeepSeekSearchResult `json:"results"`
	Provider  string                 `json:"provider"`
	RequestID string                 `json:"request_id,omitempty"`
}

// DeepSeekSearchConfig configures the standalone DeepSeek Search API client.
type DeepSeekSearchConfig struct {
	HTTPClient       *http.Client
	BaseURL          string
	Endpoint         string
	APIKey           string
	Timeout          time.Duration
	MaxResponseBytes int64
	MaxAttempts      int
	MaxConcurrent    int
}

type DeepSeekSearchService struct {
	client           *http.Client
	apiKey           string
	endpoint         string
	timeout          time.Duration
	maxResponseBytes int64
	maxAttempts      int
	semaphore        chan struct{}
}

// DeepSeekSearchEndpoint resolves the POST /v1/tools/search endpoint from a DeepSeek base URL.
func DeepSeekSearchEndpoint(baseURL string) (string, error) {
	raw := strings.TrimSpace(baseURL)
	if raw == "" {
		raw = defaultDeepSeekSearchBaseURL
	}
	parsed, err := url.Parse(raw)
	if err != nil || !parsed.IsAbs() || parsed.Host == "" || parsed.User != nil ||
		(parsed.Scheme != "http" && parsed.Scheme != "https") || parsed.RawQuery != "" || parsed.Fragment != "" {
		return "", toolError(ErrorInvalidArgument, "web_search", "DeepSeek search base URL is invalid", err)
	}
	trimmed := strings.TrimRight(parsed.String(), "/")
	trimmedPath := strings.TrimRight(parsed.Path, "/")
	if strings.HasSuffix(trimmedPath, "/v1") {
		return trimmed + "/tools/search", nil
	}
	return trimmed + "/v1/tools/search", nil
}

// NewDeepSeekSearchService constructs a concurrency-safe DeepSeek Search API client.
func NewDeepSeekSearchService(cfg DeepSeekSearchConfig) (*DeepSeekSearchService, error) {
	apiKey := strings.TrimSpace(cfg.APIKey)
	if apiKey == "" {
		return nil, toolError(ErrorAuthRequired, "web_search", "DeepSeek API key is not configured", nil)
	}
	endpoint := strings.TrimSpace(cfg.Endpoint)
	if endpoint == "" {
		var err error
		endpoint, err = DeepSeekSearchEndpoint(cfg.BaseURL)
		if err != nil {
			return nil, err
		}
	} else {
		parsed, err := url.Parse(endpoint)
		if err != nil || !parsed.IsAbs() || parsed.Host == "" || parsed.User != nil ||
			(parsed.Scheme != "http" && parsed.Scheme != "https") {
			return nil, toolError(ErrorInvalidArgument, "web_search", "DeepSeek search endpoint is invalid", err)
		}
		endpoint = parsed.String()
	}
	timeout := cfg.Timeout
	if timeout <= 0 {
		timeout = defaultDeepSeekSearchTimeout
	}
	maxResponseBytes := cfg.MaxResponseBytes
	if maxResponseBytes <= 0 {
		maxResponseBytes = defaultSearchResponseBytes
	}
	maxAttempts := cfg.MaxAttempts
	if maxAttempts <= 0 {
		maxAttempts = 2
	}
	if maxAttempts > 3 {
		return nil, toolError(ErrorInvalidArgument, "web_search", "max attempts exceeds hard limit", nil)
	}
	maxConcurrent := cfg.MaxConcurrent
	if maxConcurrent <= 0 {
		maxConcurrent = defaultSearchMaxConcurrent
	}
	if maxConcurrent > 64 {
		return nil, toolError(ErrorInvalidArgument, "web_search", "concurrency exceeds hard limit", nil)
	}
	return &DeepSeekSearchService{
		client:           secureSearchHTTPClient(cfg.HTTPClient),
		apiKey:           apiKey,
		endpoint:         endpoint,
		timeout:          timeout,
		maxResponseBytes: maxResponseBytes,
		maxAttempts:      maxAttempts,
		semaphore:        make(chan struct{}, maxConcurrent),
	}, nil
}

// NewDeepSeekSearchTool returns a web_search tool backed by DeepSeek's standalone Search API.
// It shares the exact FunctionDeclaration (name, description, parameter schema) with
// NewModelSearchTool so switching search implementations keeps the registered tool set identical.
func NewDeepSeekSearchTool(cfg DeepSeekSearchConfig) (adktool.Tool, error) {
	service, err := NewDeepSeekSearchService(cfg)
	if err != nil {
		return nil, err
	}
	return functiontool.New(functiontool.Config{
		Name:        webSearchToolName,
		Description: webSearchToolDescription,
	}, func(ctx agent.Context, input ModelSearchInput) (DeepSeekSearchOutput, error) {
		return service.Search(ctx, DeepSeekSearchInput{Query: input.Query})
	})
}

type normalizedDeepSeekSearchInput struct {
	query       string
	count       int
	oriQuestion string
}

func validateDeepSeekSearchInput(input DeepSeekSearchInput) (normalizedDeepSeekSearchInput, error) {
	query := strings.TrimSpace(input.Query)
	if query == "" || !utf8.ValidString(query) || utf8.RuneCountInString(query) > maxDeepSeekSearchQueryChars {
		return normalizedDeepSeekSearchInput{}, toolError(ErrorInvalidArgument, "web_search", "query must contain 1 to 128 Unicode characters", nil)
	}
	for _, r := range query {
		if r < 0x20 || r == 0x7f {
			return normalizedDeepSeekSearchInput{}, toolError(ErrorInvalidArgument, "web_search", "query contains control characters", nil)
		}
	}
	count := defaultDeepSeekSearchCount
	if input.Count != nil {
		count = *input.Count
	}
	if count < 1 || count > maxDeepSeekSearchCount {
		return normalizedDeepSeekSearchInput{}, toolError(ErrorInvalidArgument, "web_search", "count must be between 1 and 50", nil)
	}
	oriQuestion := cleanSingleLine(input.OriQuestion, maxDeepSeekSearchQueryChars)
	return normalizedDeepSeekSearchInput{
		query:       query,
		count:       count,
		oriQuestion: oriQuestion,
	}, nil
}

type deepSeekSearchAPIRequest struct {
	Query       string `json:"query"`
	Count       int    `json:"count"`
	OriQuestion string `json:"ori_question,omitempty"`
	NeedContent bool   `json:"need_content"`
}

type deepSeekSearchAPIResponse struct {
	Results []deepSeekSearchAPIItem `json:"results"`
}

type deepSeekSearchAPIItem struct {
	RerankScore float64 `json:"rerank_score"`
	Title       string  `json:"title"`
	URL         string  `json:"url"`
	SiteName    string  `json:"site_name"`
	Date        string  `json:"date"`
	Authority   int     `json:"authority"`
	Snippet     string  `json:"snippet"`
	Summary     string  `json:"summary"`
	Content     string  `json:"content"`
}

// Search queries DeepSeek's standalone Search API and normalizes the returned results.
func (s *DeepSeekSearchService) Search(ctx context.Context, input DeepSeekSearchInput) (DeepSeekSearchOutput, error) {
	normalized, err := validateDeepSeekSearchInput(input)
	if err != nil {
		return DeepSeekSearchOutput{}, err
	}
	ctx, cancel := context.WithTimeout(ctx, s.timeout)
	defer cancel()
	select {
	case s.semaphore <- struct{}{}:
		defer func() { <-s.semaphore }()
	case <-ctx.Done():
		return DeepSeekSearchOutput{}, contextToolError("web_search", ctx.Err())
	}

	payload := deepSeekSearchAPIRequest{
		Query:       normalized.query,
		Count:       normalized.count,
		OriQuestion: normalized.oriQuestion,
		NeedContent: false,
	}
	body, err := json.Marshal(payload)
	if err != nil {
		return DeepSeekSearchOutput{}, toolError(ErrorProtocol, "web_search", "could not encode DeepSeek search request", err)
	}

	var lastErr error
	for attempt := 0; attempt < s.maxAttempts; attempt++ {
		output, retryAfter, callErr := s.searchOnce(ctx, body, normalized.count)
		if callErr == nil {
			return output, nil
		}
		lastErr = callErr
		var typed *ToolError
		if !errors.As(callErr, &typed) || !typed.Retryable || attempt+1 >= s.maxAttempts {
			return DeepSeekSearchOutput{}, callErr
		}
		if retryAfter <= 0 {
			base := 100 * time.Millisecond * time.Duration(1<<attempt)
			retryAfter = base + time.Duration(rand.IntN(75))*time.Millisecond
		}
		if retryAfter > 2*time.Second {
			retryAfter = 2 * time.Second
		}
		timer := time.NewTimer(retryAfter)
		select {
		case <-timer.C:
		case <-ctx.Done():
			timer.Stop()
			return DeepSeekSearchOutput{}, contextToolError("web_search", ctx.Err())
		}
	}
	return DeepSeekSearchOutput{}, lastErr
}

func (s *DeepSeekSearchService) searchOnce(ctx context.Context, body []byte, limit int) (DeepSeekSearchOutput, time.Duration, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, s.endpoint, bytes.NewReader(body))
	if err != nil {
		return DeepSeekSearchOutput{}, 0, toolError(ErrorProtocol, "web_search", "could not construct DeepSeek search request", err)
	}
	req.Header.Set("Authorization", "Bearer "+s.apiKey)
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Accept", "application/json")
	req.Header.Set("User-Agent", model.DefaultUserAgent)

	resp, err := s.client.Do(req)
	if err != nil {
		return DeepSeekSearchOutput{}, 0, contextToolError("web_search", err)
	}
	defer func() { _ = resp.Body.Close() }()

	requestID := cleanSingleLine(firstHeader(resp.Header, "X-Request-Id", "X-Ds-Trace-Id", "X-Trace-Id"), 256)
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		httpErr := deepSeekSearchHTTPError(resp.StatusCode)
		if typed, ok := httpErr.(*ToolError); ok {
			typed.RequestID = requestID
		}
		return DeepSeekSearchOutput{}, parseRetryAfter(resp.Header.Get("Retry-After")), httpErr
	}
	if resp.ContentLength > s.maxResponseBytes {
		return DeepSeekSearchOutput{}, 0, toolError(ErrorOutputLimit, "web_search", "DeepSeek search response exceeded the byte limit", nil)
	}
	mediaType, _, err := mime.ParseMediaType(resp.Header.Get("Content-Type"))
	if err != nil || mediaType != "application/json" {
		return DeepSeekSearchOutput{}, 0, toolError(ErrorProtocol, "web_search", "DeepSeek search returned a non-JSON response", nil)
	}
	payloadBytes, overflow, err := readBounded(resp.Body, s.maxResponseBytes)
	if err != nil {
		return DeepSeekSearchOutput{}, 0, contextToolError("web_search", err)
	}
	if overflow {
		return DeepSeekSearchOutput{}, 0, toolError(ErrorOutputLimit, "web_search", "DeepSeek search response exceeded the byte limit", nil)
	}
	if !utf8.Valid(payloadBytes) {
		return DeepSeekSearchOutput{}, 0, toolError(ErrorProtocol, "web_search", "DeepSeek search returned invalid UTF-8 JSON", nil)
	}
	var payload deepSeekSearchAPIResponse
	decoder := json.NewDecoder(bytes.NewReader(payloadBytes))
	if err := decoder.Decode(&payload); err != nil {
		return DeepSeekSearchOutput{}, 0, toolError(ErrorProtocol, "web_search", "DeepSeek search returned malformed JSON", err)
	}
	if err := ensureJSONEOF(decoder); err != nil {
		return DeepSeekSearchOutput{}, 0, toolError(ErrorProtocol, "web_search", "DeepSeek search returned multiple JSON values", err)
	}
	return normalizeDeepSeekSearchResults(payload.Results, limit, requestID), 0, nil
}

func firstHeader(headers http.Header, keys ...string) string {
	for _, k := range keys {
		if v := strings.TrimSpace(headers.Get(k)); v != "" {
			return v
		}
	}
	return ""
}

func deepSeekSearchHTTPError(status int) error {
	switch status {
	case http.StatusBadRequest, http.StatusUnprocessableEntity:
		return toolError(ErrorInvalidArgument, "web_search", "DeepSeek rejected the search parameters", nil)
	case http.StatusUnauthorized:
		return toolError(ErrorAuthRequired, "web_search", "DeepSeek rejected the API key", nil)
	case http.StatusPaymentRequired:
		return toolError(ErrorPermissionDenied, "web_search", "DeepSeek account has insufficient balance", nil)
	case http.StatusForbidden:
		return toolError(ErrorPermissionDenied, "web_search", "DeepSeek search access is not permitted", nil)
	case http.StatusNotFound:
		return toolError(ErrorNotFound, "web_search", "DeepSeek search endpoint was not found", nil)
	case http.StatusTooManyRequests:
		return retryableToolError(ErrorRateLimited, "web_search", "DeepSeek search rate limit exceeded", status, nil)
	default:
		if status >= 500 && status <= 599 {
			return retryableToolError(ErrorUnavailable, "web_search", "DeepSeek search service is temporarily unavailable", status, nil)
		}
		return toolError(ErrorProtocol, "web_search", "DeepSeek search returned an unexpected HTTP status", nil)
	}
}

func normalizeDeepSeekSearchResults(items []deepSeekSearchAPIItem, limit int, requestID string) DeepSeekSearchOutput {
	output := DeepSeekSearchOutput{
		Results:   make([]DeepSeekSearchResult, 0, min(limit, len(items))),
		Provider:  deepSeekSearchProvider,
		RequestID: requestID,
	}
	seen := make(map[string]struct{}, len(items))
	outputBytes := len(output.Provider) + len(output.RequestID)
	for _, item := range items {
		canonicalURL, err := canonicalCandidateURL(item.URL)
		if err != nil {
			continue
		}
		if _, duplicate := seen[canonicalURL]; duplicate {
			continue
		}
		result := DeepSeekSearchResult{
			Title:       cleanSingleLine(item.Title, 512),
			URL:         canonicalURL,
			Snippet:     cleanSingleLine(item.Snippet, 1000),
			Summary:     cleanText(item.Summary, 2000),
			Site:        cleanSingleLine(item.SiteName, 256),
			PublishedAt: cleanSingleLine(item.Date, 128),
			RerankScore: item.RerankScore,
			Authority:   item.Authority,
			Rank:        len(output.Results) + 1,
		}
		resultBytes := len(result.Title) + len(result.URL) + len(result.Snippet) + len(result.Summary) + len(result.Site) + len(result.PublishedAt) + 48
		if outputBytes+resultBytes > maxSearchOutputBytes {
			break
		}
		seen[canonicalURL] = struct{}{}
		output.Results = append(output.Results, result)
		outputBytes += resultBytes
		if len(output.Results) >= limit {
			break
		}
	}
	return output
}
