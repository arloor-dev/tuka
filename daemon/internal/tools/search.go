package tools

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"math/rand/v2"
	"mime"
	"net"
	"net/http"
	"net/url"
	"os"
	"strconv"
	"strings"
	"time"
	"unicode/utf8"

	"google.golang.org/adk/v2/agent"
	adktool "google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
)

const (
	searchEndpoint             = "https://open.feedcoopapi.com/search_api/web_search"
	searchProvider             = "volcengine_doubao_search_custom"
	defaultSearchLimit         = 5
	defaultSearchMaxConcurrent = 5
	maxSearchLimit             = 50
	maxSearchQueryChars        = 100
	defaultSearchResponseBytes = int64(2 << 20)
	maxSearchOutputBytes       = 128 << 10
)

// SearchInput is the stable public input contract for web_search.
type SearchInput struct {
	Query     string `json:"query" jsonschema:"Search query, 1 to 100 Unicode characters."`
	Limit     *int   `json:"limit,omitempty" jsonschema:"Maximum number of results, from 1 to 50; defaults to 5."`
	TimeRange string `json:"time_range,omitempty" jsonschema:"Optional OneDay, OneWeek, OneMonth, OneYear, or YYYY-MM-DD..YYYY-MM-DD publication range."`
}

type SearchResult struct {
	Title       string `json:"title,omitempty"`
	URL         string `json:"url"`
	Snippet     string `json:"snippet,omitempty"`
	Site        string `json:"site,omitempty"`
	PublishedAt string `json:"published_at,omitempty"`
	Rank        int    `json:"rank"`
}

type SearchOutput struct {
	Results   []SearchResult `json:"results"`
	Provider  string         `json:"provider"`
	RequestID string         `json:"request_id,omitempty"`
}

// SearchCredentialSource exists solely to make credential loading testable.
// Production construction uses only WEB_SEARCH_API_KEY and snapshots it at
// startup so rotation is accomplished by a rolling restart.
type SearchCredentialSource interface {
	LoadSearchAPIKey() (string, error)
}

type SearchCredentialSourceFunc func() (string, error)

func (f SearchCredentialSourceFunc) LoadSearchAPIKey() (string, error) { return f() }

// SearchServiceConfig controls deployment-owned budgets. None of these fields
// are exposed in the agent tool schema.
type SearchServiceConfig struct {
	HTTPClient       *http.Client
	CredentialSource SearchCredentialSource
	Endpoint         string
	Timeout          time.Duration
	MaxResponseBytes int64
	MaxAttempts      int
	MaxConcurrent    int
}

type SearchService struct {
	client           *http.Client
	apiKey           string
	endpoint         string
	timeout          time.Duration
	maxResponseBytes int64
	maxAttempts      int
	semaphore        chan struct{}
}

// NewSearchService constructs a concurrency-safe provider adapter. A custom
// endpoint and in-memory credential source are intended for hermetic tests.
func NewSearchService(cfg SearchServiceConfig) (*SearchService, error) {
	if cfg.CredentialSource == nil {
		return nil, toolError(ErrorAuthRequired, "web_search", "WEB_SEARCH_API_KEY is not configured", nil)
	}
	apiKey, err := cfg.CredentialSource.LoadSearchAPIKey()
	if err != nil || strings.TrimSpace(apiKey) == "" {
		return nil, toolError(ErrorAuthRequired, "web_search", "WEB_SEARCH_API_KEY is not configured", err)
	}
	endpoint := cfg.Endpoint
	if endpoint == "" {
		endpoint = searchEndpoint
	}
	parsedEndpoint, err := url.Parse(endpoint)
	if err != nil || !parsedEndpoint.IsAbs() || parsedEndpoint.User != nil || (parsedEndpoint.Scheme != "http" && parsedEndpoint.Scheme != "https") {
		return nil, toolError(ErrorInvalidArgument, "web_search", "search endpoint is invalid", nil)
	}
	timeout := cfg.Timeout
	if timeout <= 0 {
		timeout = 15 * time.Second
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
	client := secureSearchHTTPClient(cfg.HTTPClient)
	return &SearchService{
		client:           client,
		apiKey:           apiKey,
		endpoint:         parsedEndpoint.String(),
		timeout:          timeout,
		maxResponseBytes: maxResponseBytes,
		maxAttempts:      maxAttempts,
		semaphore:        make(chan struct{}, maxConcurrent),
	}, nil
}

func secureSearchHTTPClient(base *http.Client) *http.Client {
	if base == nil {
		base = &http.Client{Transport: &http.Transport{
			Proxy:                  nil,
			DialContext:            (&net.Dialer{Timeout: 5 * time.Second, KeepAlive: 30 * time.Second}).DialContext,
			DisableCompression:     true,
			ForceAttemptHTTP2:      true,
			MaxIdleConns:           32,
			MaxIdleConnsPerHost:    16,
			IdleConnTimeout:        60 * time.Second,
			TLSHandshakeTimeout:    5 * time.Second,
			ResponseHeaderTimeout:  10 * time.Second,
			MaxResponseHeaderBytes: 64 << 10,
		}}
	}
	clone := *base
	// Never forward the bearer credential to a redirected origin.
	clone.CheckRedirect = func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }
	return &clone
}

func envSearchCredential() SearchCredentialSource {
	return SearchCredentialSourceFunc(func() (string, error) {
		value, ok := os.LookupEnv("WEB_SEARCH_API_KEY")
		if !ok || strings.TrimSpace(value) == "" {
			return "", errors.New("environment variable is missing")
		}
		return value, nil
	})
}

// NewSearchTool returns a web_search tool ready for llmagent.Config.Tools.
func NewSearchTool() (adktool.Tool, error) {
	service, err := NewSearchService(SearchServiceConfig{CredentialSource: envSearchCredential()})
	if err != nil {
		return nil, err
	}
	return functiontool.New(functiontool.Config{
		Name: "web_search",
		Description: "Discover public web pages for a query. Returns candidate URLs and short provider snippets; " +
			"use web_fetch to read a result before treating it as evidence.",
	}, func(ctx agent.Context, input SearchInput) (SearchOutput, error) {
		return service.Search(ctx, input)
	})
}

type normalizedSearchInput struct {
	query     string
	limit     int
	timeRange string
}

func validateSearchInput(input SearchInput) (normalizedSearchInput, error) {
	query := strings.TrimSpace(input.Query)
	if query == "" || !utf8.ValidString(query) || utf8.RuneCountInString(query) > maxSearchQueryChars {
		return normalizedSearchInput{}, toolError(ErrorInvalidArgument, "web_search", "query must contain 1 to 100 characters", nil)
	}
	for _, r := range query {
		if r < 0x20 || r == 0x7f {
			return normalizedSearchInput{}, toolError(ErrorInvalidArgument, "web_search", "query contains control characters", nil)
		}
	}
	limit := defaultSearchLimit
	if input.Limit != nil {
		limit = *input.Limit
	}
	if limit < 1 || limit > maxSearchLimit {
		return normalizedSearchInput{}, toolError(ErrorInvalidArgument, "web_search", "limit must be between 1 and 50", nil)
	}
	timeRange := strings.TrimSpace(input.TimeRange)
	if timeRange != "" && !validTimeRange(timeRange) {
		return normalizedSearchInput{}, toolError(ErrorInvalidArgument, "web_search", "time_range is not supported", nil)
	}
	return normalizedSearchInput{query: query, limit: limit, timeRange: timeRange}, nil
}

func validTimeRange(value string) bool {
	switch value {
	case "OneDay", "OneWeek", "OneMonth", "OneYear":
		return true
	}
	parts := strings.Split(value, "..")
	if len(parts) != 2 {
		return false
	}
	start, errStart := time.Parse("2006-01-02", parts[0])
	end, errEnd := time.Parse("2006-01-02", parts[1])
	return errStart == nil && errEnd == nil && !end.Before(start)
}

type providerSearchRequest struct {
	Query      string               `json:"Query"`
	SearchType string               `json:"SearchType"`
	Count      int                  `json:"Count"`
	Filter     providerSearchFilter `json:"Filter"`
	TimeRange  string               `json:"TimeRange,omitempty"`
}

type providerSearchFilter struct {
	NeedContent bool `json:"NeedContent"`
	NeedURL     bool `json:"NeedUrl"`
}

type providerSearchResponse struct {
	ResponseMetadata providerResponseMetadata `json:"ResponseMetadata"`
	Result           *providerSearchResult    `json:"Result"`
}

type providerResponseMetadata struct {
	RequestID string                 `json:"RequestId"`
	Error     *providerResponseError `json:"Error"`
}

type providerResponseError struct {
	CodeN   int    `json:"CodeN"`
	Code    string `json:"Code"`
	Message string `json:"Message"`
}

type providerSearchResult struct {
	WebResults []providerWebResult `json:"WebResults"`
	LogID      string              `json:"LogId"`
}

type providerWebResult struct {
	SortID      int     `json:"SortId"`
	Title       string  `json:"Title"`
	SiteName    string  `json:"SiteName"`
	URL         string  `json:"Url"`
	Snippet     string  `json:"Snippet"`
	PublishTime string  `json:"PublishTime"`
	RankScore   float64 `json:"RankScore"`
}

// Search calls the provider and normalizes only Result.WebResults.
func (s *SearchService) Search(ctx context.Context, input SearchInput) (SearchOutput, error) {
	normalized, err := validateSearchInput(input)
	if err != nil {
		return SearchOutput{}, err
	}
	ctx, cancel := context.WithTimeout(ctx, s.timeout)
	defer cancel()
	select {
	case s.semaphore <- struct{}{}:
		defer func() { <-s.semaphore }()
	case <-ctx.Done():
		return SearchOutput{}, contextToolError("web_search", ctx.Err())
	}

	requestPayload := providerSearchRequest{
		Query:      normalized.query,
		SearchType: "web",
		Count:      normalized.limit,
		Filter: providerSearchFilter{
			NeedContent: false,
			NeedURL:     true,
		},
		TimeRange: normalized.timeRange,
	}
	body, err := json.Marshal(requestPayload)
	if err != nil {
		return SearchOutput{}, toolError(ErrorProtocol, "web_search", "could not encode provider request", err)
	}

	var lastErr error
	for attempt := 0; attempt < s.maxAttempts; attempt++ {
		output, retryAfter, err := s.searchOnce(ctx, body, normalized.limit)
		if err == nil {
			return output, nil
		}
		lastErr = err
		var typed *ToolError
		if !errors.As(err, &typed) || !typed.Retryable || attempt+1 >= s.maxAttempts {
			return SearchOutput{}, err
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
			return SearchOutput{}, contextToolError("web_search", ctx.Err())
		}
	}
	return SearchOutput{}, lastErr
}

func (s *SearchService) searchOnce(ctx context.Context, body []byte, limit int) (SearchOutput, time.Duration, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, s.endpoint, bytes.NewReader(body))
	if err != nil {
		return SearchOutput{}, 0, toolError(ErrorProtocol, "web_search", "could not construct provider request", err)
	}
	req.Header.Set("Authorization", "Bearer "+s.apiKey)
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Accept", "application/json")
	resp, err := s.client.Do(req)
	if err != nil {
		return SearchOutput{}, 0, contextToolError("web_search", err)
	}
	defer func() { _ = resp.Body.Close() }()

	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		httpErr := searchHTTPError(resp.StatusCode)
		if typed, ok := httpErr.(*ToolError); ok {
			typed.RequestID = cleanSingleLine(resp.Header.Get("X-Tt-Logid"), 256)
		}
		return SearchOutput{}, parseRetryAfter(resp.Header.Get("Retry-After")), httpErr
	}
	if resp.ContentLength > s.maxResponseBytes {
		return SearchOutput{}, 0, toolError(ErrorOutputLimit, "web_search", "provider response exceeded the byte limit", nil)
	}
	mediaType, _, err := mime.ParseMediaType(resp.Header.Get("Content-Type"))
	if err != nil || mediaType != "application/json" {
		return SearchOutput{}, 0, toolError(ErrorProtocol, "web_search", "provider returned a non-JSON response", nil)
	}
	payloadBytes, overflow, err := readBounded(resp.Body, s.maxResponseBytes)
	if err != nil {
		return SearchOutput{}, 0, contextToolError("web_search", err)
	}
	if overflow {
		return SearchOutput{}, 0, toolError(ErrorOutputLimit, "web_search", "provider response exceeded the byte limit", nil)
	}
	if !utf8.Valid(payloadBytes) {
		return SearchOutput{}, 0, toolError(ErrorProtocol, "web_search", "provider returned invalid UTF-8 JSON", nil)
	}
	var payload providerSearchResponse
	decoder := json.NewDecoder(bytes.NewReader(payloadBytes))
	if err := decoder.Decode(&payload); err != nil {
		return SearchOutput{}, 0, toolError(ErrorProtocol, "web_search", "provider returned malformed JSON", err)
	}
	if err := ensureJSONEOF(decoder); err != nil {
		return SearchOutput{}, 0, toolError(ErrorProtocol, "web_search", "provider returned multiple JSON values", err)
	}
	requestID := cleanSingleLine(payload.ResponseMetadata.RequestID, 256)
	if payload.ResponseMetadata.Error != nil {
		return SearchOutput{}, 0, providerBusinessError(payload.ResponseMetadata.Error, requestID)
	}
	if payload.Result == nil {
		return SearchOutput{}, 0, toolError(ErrorProtocol, "web_search", "provider response omitted Result", nil)
	}
	if requestID == "" {
		requestID = cleanSingleLine(payload.Result.LogID, 256)
	}
	if requestID == "" {
		requestID = cleanSingleLine(resp.Header.Get("X-Tt-Logid"), 256)
	}
	return normalizeSearchResults(payload.Result.WebResults, limit, requestID), 0, nil
}

func searchHTTPError(status int) error {
	switch status {
	case http.StatusBadRequest:
		return toolError(ErrorInvalidArgument, "web_search", "provider rejected the request", nil)
	case http.StatusUnauthorized:
		return toolError(ErrorAuthRequired, "web_search", "provider rejected WEB_SEARCH_API_KEY", nil)
	case http.StatusForbidden:
		return toolError(ErrorPermissionDenied, "web_search", "search service access is not permitted", nil)
	case http.StatusNotFound:
		return toolError(ErrorNotFound, "web_search", "search endpoint was not found", nil)
	case http.StatusTooManyRequests:
		return retryableToolError(ErrorRateLimited, "web_search", "provider rate limit exceeded", status, nil)
	default:
		if status >= 500 && status <= 599 {
			return retryableToolError(ErrorUnavailable, "web_search", "provider is temporarily unavailable", status, nil)
		}
		return toolError(ErrorProtocol, "web_search", "provider returned an unexpected HTTP status", nil)
	}
}

func providerBusinessError(value *providerResponseError, requestID string) error {
	code := strings.TrimSpace(value.Code)
	var result *ToolError
	switch {
	case value.CodeN == 10400 || value.CodeN == 10402 || code == "10400" || code == "10402":
		result = toolError(ErrorInvalidArgument, "web_search", "provider rejected the search parameters", nil)
	case value.CodeN == 10401 || code == "10401":
		result = toolError(ErrorAuthRequired, "web_search", "provider rejected WEB_SEARCH_API_KEY", nil)
	case value.CodeN == 10403 || value.CodeN == 10406 || value.CodeN == 10409 || value.CodeN == 10410 || value.CodeN == 10412 ||
		code == "10403" || code == "10406" || code == "10409" || code == "10410" || code == "10412":
		result = toolError(ErrorPermissionDenied, "web_search", "search entitlement or quota is unavailable", nil)
	case value.CodeN == 700429 || code == "700429" || code == "rate_limit_exceeded":
		result = retryableToolError(ErrorRateLimited, "web_search", "provider rate limit exceeded", 0, nil)
	case value.CodeN == 10500 || code == "10500":
		result = retryableToolError(ErrorUnavailable, "web_search", "provider is temporarily unavailable", 0, nil)
	default:
		result = toolError(ErrorProtocol, "web_search", "provider returned an unrecognized business error", nil)
	}
	result.RequestID = requestID
	return result
}

func normalizeSearchResults(items []providerWebResult, limit int, requestID string) SearchOutput {
	output := SearchOutput{Results: make([]SearchResult, 0, min(limit, len(items))), Provider: searchProvider, RequestID: requestID}
	seen := make(map[string]struct{}, len(items))
	outputBytes := len(output.Provider) + len(output.RequestID)
	for index, item := range items {
		canonicalURL, err := canonicalCandidateURL(item.URL)
		if err != nil {
			continue
		}
		if _, duplicate := seen[canonicalURL]; duplicate {
			continue
		}
		rank := item.SortID
		if rank <= 0 {
			rank = index + 1
		}
		result := SearchResult{
			Title:       cleanSingleLine(item.Title, 512),
			URL:         canonicalURL,
			Snippet:     cleanSingleLine(item.Snippet, 2000),
			Site:        cleanSingleLine(item.SiteName, 256),
			PublishedAt: cleanSingleLine(item.PublishTime, 128),
			Rank:        rank,
		}
		resultBytes := len(result.Title) + len(result.URL) + len(result.Snippet) + len(result.Site) + len(result.PublishedAt) + 32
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

func parseRetryAfter(value string) time.Duration {
	value = strings.TrimSpace(value)
	if seconds, err := strconv.Atoi(value); err == nil && seconds >= 0 {
		return time.Duration(seconds) * time.Second
	}
	if when, err := http.ParseTime(value); err == nil {
		if delay := time.Until(when); delay > 0 {
			return delay
		}
	}
	return 0
}

func readBounded(reader io.Reader, limit int64) ([]byte, bool, error) {
	if limit < 1 {
		return nil, false, fmt.Errorf("invalid read limit")
	}
	data, err := io.ReadAll(io.LimitReader(reader, limit+1))
	if err != nil {
		return nil, false, err
	}
	if int64(len(data)) > limit {
		return data[:limit], true, nil
	}
	return data, false, nil
}

func ensureJSONEOF(decoder *json.Decoder) error {
	var extra any
	err := decoder.Decode(&extra)
	if errors.Is(err, io.EOF) {
		return nil
	}
	if err == nil {
		return errors.New("unexpected second JSON value")
	}
	return err
}

func cleanSingleLine(value string, maxRunes int) string {
	return strings.Join(strings.Fields(cleanText(value, maxRunes)), " ")
}

func cleanText(value string, maxRunes int) string {
	value = strings.TrimSpace(strings.Map(func(r rune) rune {
		if r == '\n' || r == '\t' || r >= 0x20 && r != 0x7f {
			return r
		}
		return -1
	}, value))
	return truncateRunes(value, maxRunes)
}

func truncateRunes(value string, maximum int) string {
	if maximum < 0 || utf8.RuneCountInString(value) <= maximum {
		return value
	}
	runes := []rune(value)
	return string(runes[:maximum])
}
