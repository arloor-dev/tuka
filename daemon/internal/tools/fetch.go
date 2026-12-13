package tools

import (
	"bytes"
	"compress/gzip"
	"context"
	"crypto/sha256"
	"crypto/tls"
	"crypto/x509"
	"encoding/hex"
	"errors"
	"mime"
	"net"
	"net/http"
	"net/netip"
	"net/url"
	"strconv"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/arloor/tuka/daemon/internal/hostenv"
	"golang.org/x/net/html"
	"golang.org/x/net/html/charset"
	"google.golang.org/adk/v2/agent"
	adktool "google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
)

const (
	defaultFetchMaxChars     = 50_000
	maxFetchChars            = 200_000
	defaultFetchWireBytes    = int64(10 << 20)
	defaultFetchDecodedBytes = int64(16 << 20)
	hardFetchWireBytes       = int64(10 << 20)
	hardFetchDecodedBytes    = int64(16 << 20)
)

type WebFetchInput struct {
	Offset      int    `json:"offset,omitempty" jsonschema:"Zero-based character offset into extracted text; defaults to 0. Use next_offset to continue reading. Pages may change between requests."`
	Refresh     bool   `json:"refresh,omitempty" jsonschema:"Bypass and invalidate cached pages for this URL to fetch current content; defaults to false."`
	URL         string `json:"url" jsonschema:"Absolute public HTTP(S) URL to fetch without credentials."`
	ExtractMode string `json:"extract_mode,omitempty" jsonschema:"Extraction mode: markdown or text; defaults to markdown."`
	MaxChars    *int   `json:"max_chars,omitempty" jsonschema:"Maximum returned characters, from 1 to 200000; defaults to 50000."`
}

type Redirect struct {
	From       string `json:"from"`
	To         string `json:"to"`
	StatusCode int    `json:"status_code,omitempty"`
	Kind       string `json:"kind"`
}

type WebFetchOutput struct {
	Offset           int        `json:"offset"`
	NextOffset       *int       `json:"next_offset,omitempty"`
	TotalChars       int        `json:"total_chars"`
	RequestedURL     string     `json:"requested_url"`
	URL              string     `json:"url"`
	StatusCode       int        `json:"status_code"`
	MediaType        string     `json:"media_type"`
	Title            string     `json:"title,omitempty"`
	Content          string     `json:"content"`
	Truncated        bool       `json:"truncated"`
	TruncationReason string     `json:"truncation_reason,omitempty"`
	ContentSHA256    string     `json:"content_sha256"`
	RetrievedAt      string     `json:"retrieved_at"`
	Redirects        []Redirect `json:"redirects,omitempty"`
	FromCache        bool       `json:"from_cache,omitempty"`
}

// DialContextFunc is injectable for hermetic tests. Production uses a
// net.Dialer and is always handed an IP from the validated DNS answer set.
type DialContextFunc func(ctx context.Context, network, address string) (net.Conn, error)

type FetchServiceConfig struct {
	Resolver        DNSResolver
	DialContext     DialContextFunc
	TLSRootCAs      *x509.CertPool
	Timeout         time.Duration
	ConnectTimeout  time.Duration
	ResponseTimeout time.Duration
	MaxWireBytes    int64
	MaxDecodedBytes int64
	MaxRedirects    int
	MaxConcurrent   int
	CacheCapacity   int
	CacheTTL        time.Duration
	DisableCache    bool
	Now             func() time.Time
	// ProxyFunc selects the outbound proxy for each request hop; a nil result
	// means a direct connection with the DNS-pinned dialer. The default reads
	// HTTP_PROXY/HTTPS_PROXY/ALL_PROXY/NO_PROXY dynamically from the process
	// environment (with OS system proxy fallback in local desktop mode). The
	// proxy is deployment configuration and is never accepted from the model.
	ProxyFunc func(*url.URL) (*url.URL, error)
}

type FetchService struct {
	resolver        DNSResolver
	dialContext     DialContextFunc
	tlsRootCAs      *x509.CertPool
	timeout         time.Duration
	responseTimeout time.Duration
	maxWireBytes    int64
	maxDecodedBytes int64
	maxRedirects    int
	semaphore       chan struct{}
	cache           *fetchCache
	now             func() time.Time
	proxyFunc       func(*url.URL) (*url.URL, error)
	requestHeaders  http.Header
}

func NewFetchService(cfg FetchServiceConfig) (*FetchService, error) {
	resolver := cfg.Resolver
	if resolver == nil {
		resolver = defaultResolver{resolver: net.DefaultResolver}
	}
	connectTimeout := cfg.ConnectTimeout
	if connectTimeout <= 0 {
		connectTimeout = 5 * time.Second
	}
	dialContext := cfg.DialContext
	if dialContext == nil {
		dialContext = (&net.Dialer{Timeout: connectTimeout, KeepAlive: -1}).DialContext
	}
	timeout := cfg.Timeout
	if timeout <= 0 {
		timeout = 30 * time.Second
	}
	if timeout > 60*time.Second {
		return nil, toolError(ErrorInvalidArgument, "web_fetch", "timeout exceeds hard limit", nil)
	}
	responseTimeout := cfg.ResponseTimeout
	if responseTimeout <= 0 {
		responseTimeout = 10 * time.Second
	}
	maxWireBytes := cfg.MaxWireBytes
	if maxWireBytes <= 0 {
		maxWireBytes = defaultFetchWireBytes
	}
	if maxWireBytes > hardFetchWireBytes {
		return nil, toolError(ErrorInvalidArgument, "web_fetch", "wire byte limit exceeds hard limit", nil)
	}
	maxDecodedBytes := cfg.MaxDecodedBytes
	if maxDecodedBytes <= 0 {
		maxDecodedBytes = defaultFetchDecodedBytes
	}
	if maxDecodedBytes > hardFetchDecodedBytes {
		return nil, toolError(ErrorInvalidArgument, "web_fetch", "decoded byte limit exceeds hard limit", nil)
	}
	maxRedirects := cfg.MaxRedirects
	if maxRedirects == 0 {
		maxRedirects = 10
	}
	if maxRedirects < 0 || maxRedirects > 20 {
		return nil, toolError(ErrorInvalidArgument, "web_fetch", "redirect limit is invalid", nil)
	}
	maxConcurrent := cfg.MaxConcurrent
	if maxConcurrent <= 0 {
		maxConcurrent = 8
	}
	if maxConcurrent > 64 {
		return nil, toolError(ErrorInvalidArgument, "web_fetch", "concurrency exceeds hard limit", nil)
	}
	now := cfg.Now
	if now == nil {
		now = time.Now
	}
	proxyFunc := cfg.ProxyFunc
	if proxyFunc == nil {
		proxyFunc = hostenv.ProxyURL
	}
	cacheCapacity := cfg.CacheCapacity
	if cacheCapacity == 0 {
		cacheCapacity = 128
	}
	if cacheCapacity < 0 || cacheCapacity > 1024 {
		return nil, toolError(ErrorInvalidArgument, "web_fetch", "cache capacity is invalid", nil)
	}
	cacheTTL := cfg.CacheTTL
	if cacheTTL <= 0 {
		cacheTTL = 15 * time.Minute
	}
	var cache *fetchCache
	if !cfg.DisableCache {
		cache = newFetchCache(cacheCapacity, cacheTTL, now)
	}
	return &FetchService{
		resolver:        resolver,
		dialContext:     dialContext,
		tlsRootCAs:      cfg.TLSRootCAs,
		timeout:         timeout,
		responseTimeout: responseTimeout,
		maxWireBytes:    maxWireBytes,
		maxDecodedBytes: maxDecodedBytes,
		maxRedirects:    maxRedirects,
		semaphore:       make(chan struct{}, maxConcurrent),
		cache:           cache,
		now:             now,
		proxyFunc:       proxyFunc,
	}, nil
}

// NewFetchTool returns a web_fetch tool ready for llmagent.Config.Tools.
func NewFetchTool() (adktool.Tool, error) {
	service, err := NewFetchService(FetchServiceConfig{})
	if err != nil {
		return nil, err
	}
	return functiontool.New(functiontool.Config{
		Name: "web_fetch",
		Description: "Fetch one public HTTP(S) page with no authentication or browser execution. " +
			"Returns bounded markdown or text plus the final URL, redirects, MIME type, and content hash. " +
			"Markdown mode keeps page images as ![alt](absolute URL). " +
			"Fetching image, audio, video, archive, executable, or PDF URLs directly is not supported.",
	}, func(ctx agent.Context, input WebFetchInput) (WebFetchOutput, error) {
		return service.Fetch(ctx, input)
	})
}

type normalizedFetchInput struct {
	target   validatedURL
	mode     string
	maxChars int
}

func validateFetchInput(input WebFetchInput) (normalizedFetchInput, error) {
	target, err := validateFetchURL(input.URL)
	if err != nil {
		return normalizedFetchInput{}, err
	}
	mode := strings.TrimSpace(strings.ToLower(input.ExtractMode))
	if mode == "" {
		mode = "markdown"
	}
	if mode != "markdown" && mode != "text" {
		return normalizedFetchInput{}, toolError(ErrorInvalidArgument, "web_fetch", "extract_mode must be markdown or text", nil)
	}
	maxChars := defaultFetchMaxChars
	if input.MaxChars != nil {
		maxChars = *input.MaxChars
	}
	if maxChars < 1 || maxChars > maxFetchChars {
		return normalizedFetchInput{}, toolError(ErrorInvalidArgument, "web_fetch", "max_chars must be between 1 and 200000", nil)
	}
	return normalizedFetchInput{target: target, mode: mode, maxChars: maxChars}, nil
}

func (s *FetchService) Fetch(ctx context.Context, input WebFetchInput) (WebFetchOutput, error) {
	if input.Offset < 0 {
		return WebFetchOutput{}, toolError(ErrorInvalidArgument, "web_fetch", "offset must be non-negative", nil)
	}
	normalized, err := validateFetchInput(input)
	if err != nil {
		return WebFetchOutput{}, err
	}
	requestedURL := normalized.target.url.String()
	cacheKey := requestedURL + "\x00" + normalized.mode + "\x00" + strconv.Itoa(normalized.maxChars) + "\x00" + strconv.Itoa(input.Offset) + "\x00" + fetchPolicyVersion
	if input.Refresh {
		s.cache.invalidateURL(requestedURL)
	}
	if result, ok := s.cache.get(cacheKey); ok && !input.Refresh {
		return result, nil
	}
	ctx, cancel := context.WithTimeout(ctx, s.timeout)
	defer cancel()
	select {
	case s.semaphore <- struct{}{}:
		defer func() { <-s.semaphore }()
	case <-ctx.Done():
		return WebFetchOutput{}, contextToolError("web_fetch", ctx.Err())
	}

	current := normalized.target
	visited := map[string]struct{}{current.url.String(): {}}
	redirects := make([]Redirect, 0, s.maxRedirects)
	hops := 0
	for {
		resp, err := s.get(ctx, current)
		if err != nil {
			return WebFetchOutput{}, err
		}
		if isRedirectStatus(resp.StatusCode) {
			location := strings.TrimSpace(resp.Header.Get("Location"))
			_ = resp.Body.Close()
			if location == "" {
				return WebFetchOutput{}, toolError(ErrorRedirect, "web_fetch", "redirect response omitted Location", nil)
			}
			if hops >= s.maxRedirects {
				return WebFetchOutput{}, toolError(ErrorRedirect, "web_fetch", "redirect limit exceeded", nil)
			}
			next, err := resolveRedirect(current, location)
			if err != nil {
				return WebFetchOutput{}, err
			}
			if current.url.Scheme == "https" && next.url.Scheme == "http" {
				return WebFetchOutput{}, toolError(ErrorRedirect, "web_fetch", "HTTPS downgrade is not allowed", nil)
			}
			if _, duplicate := visited[next.url.String()]; duplicate {
				return WebFetchOutput{}, toolError(ErrorRedirect, "web_fetch", "redirect loop detected", nil)
			}
			visited[next.url.String()] = struct{}{}
			redirects = append(redirects, Redirect{From: current.url.String(), To: next.url.String(), StatusCode: resp.StatusCode, Kind: "http"})
			current = next
			hops++
			continue
		}
		if err := fetchStatusError(resp.StatusCode); err != nil {
			_ = resp.Body.Close()
			return WebFetchOutput{}, err
		}

		decoded, mediaType, err := s.readAndDecode(resp)
		if err != nil {
			_ = resp.Body.Close()
			return WebFetchOutput{}, err
		}
		_ = resp.Body.Close()
		var document *html.Node
		if isHTMLMediaType(mediaType) {
			document, err = html.Parse(bytes.NewReader(decoded))
			if err != nil {
				return WebFetchOutput{}, toolError(ErrorExtract, "web_fetch", "HTML parser failed", err)
			}
			if target, ok := findMetaRefresh(document); ok {
				if hops >= s.maxRedirects {
					return WebFetchOutput{}, toolError(ErrorRedirect, "web_fetch", "redirect limit exceeded", nil)
				}
				next, err := resolveRedirect(current, target)
				if err != nil {
					return WebFetchOutput{}, err
				}
				if current.url.Scheme == "https" && next.url.Scheme == "http" {
					return WebFetchOutput{}, toolError(ErrorRedirect, "web_fetch", "HTTPS downgrade is not allowed", nil)
				}
				if _, duplicate := visited[next.url.String()]; duplicate {
					return WebFetchOutput{}, toolError(ErrorRedirect, "web_fetch", "redirect loop detected", nil)
				}
				visited[next.url.String()] = struct{}{}
				redirects = append(redirects, Redirect{From: current.url.String(), To: next.url.String(), Kind: "meta_refresh"})
				current = next
				hops++
				continue
			}
		}

		title, content, err := extractFetchedContent(document, decoded, mediaType, current.url, normalized.mode)
		if err != nil {
			return WebFetchOutput{}, err
		}
		content = strings.TrimSpace(content)
		if content == "" {
			return WebFetchOutput{}, toolError(ErrorNotFound, "web_fetch", "page contains no extractable text", nil)
		}
		totalChars := utf8.RuneCountInString(content)
		if input.Offset > totalChars {
			return WebFetchOutput{}, toolError(ErrorInvalidArgument, "web_fetch", "offset exceeds extracted text length", nil)
		}
		if input.Offset > 0 {
			content = string([]rune(content)[input.Offset:])
		}
		truncated := totalChars-input.Offset > normalized.maxChars
		if truncated {
			content = truncateRunes(content, normalized.maxChars)
		}
		hash := sha256.Sum256([]byte(content))
		result := WebFetchOutput{
			Offset:        input.Offset,
			TotalChars:    totalChars,
			RequestedURL:  requestedURL,
			URL:           current.url.String(),
			StatusCode:    resp.StatusCode,
			MediaType:     mediaType,
			Title:         truncateRunes(cleanSingleLine(title, 512), 512),
			Content:       content,
			Truncated:     truncated,
			ContentSHA256: hex.EncodeToString(hash[:]),
			RetrievedAt:   s.now().UTC().Format(time.RFC3339Nano),
			Redirects:     redirects,
		}
		if truncated {
			result.TruncationReason = "max_chars"
			next := input.Offset + normalized.maxChars
			result.NextOffset = &next
		}
		if s.cache != nil {
			ttl := fetchCacheTTL(resp.Header, s.cache.ttl)
			if ttl > 0 {
				s.cache.put(cacheKey, result, ttl)
			} else {
				s.cache.invalidateURL(requestedURL)
			}
		}
		return result, nil
	}
}

func resolveRedirect(current validatedURL, location string) (validatedURL, error) {
	if location == "" || len(location) > maxURLBytes || hasUnsafeURLRune(location) {
		return validatedURL{}, toolError(ErrorRedirect, "web_fetch", "redirect target is invalid", nil)
	}
	reference, err := url.Parse(location)
	if err != nil {
		return validatedURL{}, toolError(ErrorRedirect, "web_fetch", "redirect target is invalid", nil)
	}
	resolved := current.url.ResolveReference(reference)
	next, err := validateFetchURL(resolved.String())
	if err == nil {
		return next, nil
	}
	var typed *ToolError
	if errors.As(err, &typed) && typed.Code == ErrorPermissionDenied {
		return validatedURL{}, err
	}
	return validatedURL{}, toolError(ErrorRedirect, "web_fetch", "redirect target is invalid", err)
}

// get issues one hop of the fetch. When the deployment environment routes the
// target through a proxy, DNS resolution and egress happen at the proxy, so
// the pinned-IP policy cannot apply there; literal non-public IP targets stay
// rejected, and every redirect hop re-runs the same URL validation and proxy
// decision. Direct connections keep the validated-DNS pinned dialer.
func (s *FetchService) get(ctx context.Context, target validatedURL) (*http.Response, error) {
	proxyURL, err := s.proxyFunc(target.url)
	if err != nil {
		return nil, toolError(ErrorInvalidArgument, "web_fetch", "proxy configuration is invalid", err)
	}
	if proxyURL != nil {
		if literal, parseErr := netip.ParseAddr(target.hostname); parseErr == nil && !isPublicIP(literal.Unmap()) {
			return nil, toolError(ErrorPermissionDenied, "web_fetch", "target address is not public", nil)
		}
		return s.doGET(ctx, target, http.ProxyURL(proxyURL), s.dialContext)
	}
	ips, err := resolvePublicIPs(ctx, s.resolver, target.hostname)
	if err != nil {
		return nil, err
	}
	return s.doGET(ctx, target, nil, s.pinnedDialContext(target, ips))
}

func (s *FetchService) doGET(ctx context.Context, target validatedURL, proxy func(*http.Request) (*url.URL, error), dial DialContextFunc) (*http.Response, error) {
	transport := &http.Transport{
		Proxy:                  proxy,
		DialContext:            dial,
		DisableCompression:     true,
		DisableKeepAlives:      true,
		ForceAttemptHTTP2:      true,
		TLSHandshakeTimeout:    5 * time.Second,
		ResponseHeaderTimeout:  s.responseTimeout,
		MaxResponseHeaderBytes: 64 << 10,
		TLSClientConfig: &tls.Config{
			MinVersion: tls.VersionTLS12,
			RootCAs:    s.tlsRootCAs,
		},
	}
	defer transport.CloseIdleConnections()
	client := &http.Client{
		Transport: transport,
		CheckRedirect: func(*http.Request, []*http.Request) error {
			return http.ErrUseLastResponse
		},
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, target.url.String(), nil)
	if err != nil {
		return nil, toolError(ErrorProtocol, "web_fetch", "could not construct GET request", err)
	}
	// Compression is an internal, bounded transport capability. No
	// caller-provided header, Cookie, or authorization is accepted; any proxy
	// comes from the deployment environment, never from the model.
	for name, values := range s.requestHeaders {
		req.Header[name] = append([]string(nil), values...)
	}
	req.Header.Set("Accept-Encoding", "gzip")
	resp, err := client.Do(req)
	if err != nil {
		return nil, contextToolError("web_fetch", err)
	}
	return resp, nil
}

func (s *FetchService) pinnedDialContext(target validatedURL, ips []netip.Addr) DialContextFunc {
	return func(ctx context.Context, network, address string) (net.Conn, error) {
		host, port, err := net.SplitHostPort(address)
		if err != nil || !strings.EqualFold(strings.TrimSuffix(host, "."), target.hostname) || port != target.port {
			return nil, errors.New("transport attempted an unvalidated destination")
		}
		var lastErr error
		for _, ip := range ips {
			if !isPublicIP(ip) {
				return nil, errors.New("validated address set changed unexpectedly")
			}
			conn, err := s.dialContext(ctx, network, net.JoinHostPort(ip.String(), target.port))
			if err == nil {
				return conn, nil
			}
			lastErr = err
		}
		if lastErr == nil {
			lastErr = errors.New("no validated addresses")
		}
		return nil, lastErr
	}
}

func (s *FetchService) readAndDecode(resp *http.Response) ([]byte, string, error) {
	decoded, err := s.readBody(resp)
	if err != nil {
		return nil, "", err
	}
	mediaType, contentType, err := classifyMediaType(resp.Header.Get("Content-Type"), decoded)
	if err != nil {
		return nil, "", err
	}
	utf8Body, err := decodeToUTF8(decoded, contentType, s.maxDecodedBytes)
	if err != nil {
		return nil, "", err
	}
	return utf8Body, mediaType, nil
}

// readBody reads the bounded wire body and removes the transport content
// encoding, without interpreting the media type.
func (s *FetchService) readBody(resp *http.Response) ([]byte, error) {
	if resp.ContentLength > s.maxWireBytes {
		return nil, toolError(ErrorOutputLimit, "web_fetch", "response Content-Length exceeds the byte limit", nil)
	}
	wire, overflow, err := readBounded(resp.Body, s.maxWireBytes)
	if err != nil {
		return nil, contextToolError("web_fetch", err)
	}
	if overflow {
		return nil, toolError(ErrorOutputLimit, "web_fetch", "response body exceeds the wire byte limit", nil)
	}
	encoding := strings.ToLower(strings.TrimSpace(resp.Header.Get("Content-Encoding")))
	switch encoding {
	case "", "identity":
		if int64(len(wire)) > s.maxDecodedBytes {
			return nil, toolError(ErrorOutputLimit, "web_fetch", "response body exceeds the decoded byte limit", nil)
		}
		return wire, nil
	case "gzip":
		reader, err := gzip.NewReader(bytes.NewReader(wire))
		if err != nil {
			return nil, toolError(ErrorUnsupportedEncoding, "web_fetch", "gzip response is malformed", err)
		}
		decoded, overflow, err := readBounded(reader, s.maxDecodedBytes)
		closeErr := reader.Close()
		if err != nil || closeErr != nil {
			return nil, toolError(ErrorUnsupportedEncoding, "web_fetch", "gzip response could not be decoded", errors.Join(err, closeErr))
		}
		if overflow {
			return nil, toolError(ErrorOutputLimit, "web_fetch", "decompressed response exceeds the byte limit", nil)
		}
		return decoded, nil
	default:
		return nil, toolError(ErrorUnsupportedEncoding, "web_fetch", "content encoding is not supported", nil)
	}
}

func classifyMediaType(header string, body []byte) (string, string, error) {
	if len(body) >= 5 && bytes.Equal(body[:5], []byte("%PDF-")) {
		return "", "", toolError(ErrorUnsupportedMedia, "web_fetch", "PDF extraction is not supported", nil)
	}
	contentType := strings.TrimSpace(header)
	declared := ""
	if contentType != "" {
		var err error
		declared, _, err = mime.ParseMediaType(contentType)
		if err != nil {
			return "", "", toolError(ErrorProtocol, "web_fetch", "Content-Type is malformed", err)
		}
		declared = strings.ToLower(declared)
	}
	sniffed, _, _ := mime.ParseMediaType(http.DetectContentType(firstBytes(body, 512)))
	sniffed = strings.ToLower(sniffed)
	if declared == "" || declared == "application/octet-stream" {
		declared = sniffed
		contentType = declared
	}
	if isUnsupportedMediaType(declared) {
		return "", "", toolError(ErrorUnsupportedMedia, "web_fetch", "response media type is not supported", nil)
	}
	if !isSupportedTextMediaType(declared) {
		return "", "", toolError(ErrorUnsupportedMedia, "web_fetch", "response media type is not supported", nil)
	}
	if isClearlyBinarySniff(sniffed) {
		return "", "", toolError(ErrorProtocol, "web_fetch", "response MIME conflicts with its content", nil)
	}
	return declared, contentType, nil
}

func decodeToUTF8(body []byte, contentType string, limit int64) ([]byte, error) {
	if _, params, err := mime.ParseMediaType(contentType); err == nil {
		if label := strings.TrimSpace(params["charset"]); label != "" {
			if encoding, _ := charset.Lookup(label); encoding == nil {
				return nil, toolError(ErrorUnsupportedEncoding, "web_fetch", "declared character encoding is not supported", nil)
			}
		}
	}
	reader, err := charset.NewReader(bytes.NewReader(body), contentType)
	if err != nil {
		return nil, toolError(ErrorUnsupportedEncoding, "web_fetch", "declared character encoding is not supported", err)
	}
	decoded, overflow, err := readBounded(reader, limit)
	if err != nil {
		return nil, toolError(ErrorUnsupportedEncoding, "web_fetch", "character decoding failed", err)
	}
	if overflow {
		return nil, toolError(ErrorOutputLimit, "web_fetch", "character decoding exceeded the byte limit", nil)
	}
	if !utf8.Valid(decoded) {
		return nil, toolError(ErrorUnsupportedEncoding, "web_fetch", "decoded text is not valid UTF-8", nil)
	}
	return decoded, nil
}

func firstBytes(value []byte, maximum int) []byte {
	if len(value) <= maximum {
		return value
	}
	return value[:maximum]
}

func isHTMLMediaType(value string) bool {
	return value == "text/html" || value == "application/xhtml+xml"
}

func isSupportedTextMediaType(value string) bool {
	if strings.HasPrefix(value, "application/") && (strings.HasSuffix(value, "+json") || strings.HasSuffix(value, "+xml")) {
		return true
	}
	switch value {
	case "text/html", "application/xhtml+xml", "text/plain", "text/markdown", "text/x-markdown", "text/csv", "text/tab-separated-values", "application/json", "application/xml", "text/xml":
		return true
	default:
		return false
	}
}

func isUnsupportedMediaType(value string) bool {
	return strings.HasPrefix(value, "image/") || strings.HasPrefix(value, "audio/") || strings.HasPrefix(value, "video/") ||
		value == "application/pdf" || value == "application/zip" || value == "application/gzip" || value == "application/x-rar-compressed" ||
		value == "application/x-7z-compressed" || value == "application/x-tar" || value == "application/vnd.microsoft.portable-executable" ||
		value == "application/x-executable"
}

func isClearlyBinarySniff(value string) bool {
	return strings.HasPrefix(value, "image/") || strings.HasPrefix(value, "audio/") || strings.HasPrefix(value, "video/") ||
		value == "application/pdf" || value == "application/zip" || value == "application/gzip" || value == "application/octet-stream"
}

func extractFetchedContent(document *html.Node, body []byte, mediaType string, base *url.URL, mode string) (string, string, error) {
	if isHTMLMediaType(mediaType) {
		title, content := extractHTML(document, base, mode)
		return title, content, nil
	}
	if !isSupportedTextMediaType(mediaType) {
		return "", "", toolError(ErrorUnsupportedMedia, "web_fetch", "response media type is not supported", nil)
	}
	return "", normalizePlainText(string(body)), nil
}

func fetchStatusError(status int) error {
	if status >= 200 && status <= 299 {
		return nil
	}
	switch status {
	case http.StatusUnauthorized, http.StatusForbidden:
		return toolError(ErrorPermissionDenied, "web_fetch", "origin denied anonymous access", nil)
	case http.StatusNotFound, http.StatusGone:
		return toolError(ErrorNotFound, "web_fetch", "page was not found", nil)
	case http.StatusTooManyRequests:
		return retryableToolError(ErrorRateLimited, "web_fetch", "origin rate limit exceeded", status, nil)
	default:
		if status >= 500 && status <= 599 {
			return retryableToolError(ErrorUnavailable, "web_fetch", "origin is temporarily unavailable", status, nil)
		}
		return toolError(ErrorProtocol, "web_fetch", "origin returned an unsupported HTTP status", nil)
	}
}

func isRedirectStatus(status int) bool {
	switch status {
	case http.StatusMovedPermanently, http.StatusFound, http.StatusSeeOther, http.StatusTemporaryRedirect, http.StatusPermanentRedirect:
		return true
	default:
		return false
	}
}

// Cache directives may shorten, but never extend, the local freshness budget.
func fetchCacheTTL(header http.Header, ttl time.Duration) time.Duration {
	for _, value := range header.Values("Cache-Control") {
		for _, directive := range strings.Split(value, ",") {
			parts := strings.SplitN(strings.TrimSpace(directive), "=", 2)
			switch strings.ToLower(parts[0]) {
			case "no-store", "no-cache", "private":
				return 0
			case "max-age":
				if len(parts) != 2 {
					return 0
				}
				seconds, err := strconv.ParseInt(strings.Trim(parts[1], "\" "), 10, 64)
				if err != nil || seconds <= 0 {
					return 0
				}
				if seconds < int64(ttl/time.Second) {
					ttl = time.Duration(seconds) * time.Second
				}
			}
		}
	}
	if age, err := strconv.ParseInt(header.Get("Age"), 10, 64); err == nil && age > 0 {
		if age >= int64(ttl/time.Second) {
			return 0
		}
		ttl -= time.Duration(age) * time.Second
	}
	return ttl
}
