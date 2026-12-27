package api

import (
	"compress/gzip"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strconv"
	"strings"
	"sync"
)

const (
	gzipMinBytes             = 1024
	defaultBeforeEventsLimit = 60
	maxSessionWindowLimit    = 500
	maxToolPairNudgeBack     = 24
)

var gzipWriterPool = sync.Pool{
	New: func() any {
		writer, err := gzip.NewWriterLevel(io.Discard, 5)
		if err != nil {
			return gzip.NewWriter(io.Discard)
		}
		return writer
	},
}

func acceptsGzip(header string) bool {
	if header == "" {
		return false
	}
	for _, raw := range strings.Split(header, ",") {
		part := strings.TrimSpace(raw)
		if part == "" {
			continue
		}
		segments := strings.Split(part, ";")
		coding := strings.ToLower(strings.TrimSpace(segments[0]))
		if coding != "gzip" && coding != "*" {
			continue
		}
		quality := 1.0
		for _, param := range segments[1:] {
			kv := strings.SplitN(strings.TrimSpace(param), "=", 2)
			if len(kv) == 2 && strings.EqualFold(strings.TrimSpace(kv[0]), "q") {
				if parsed, err := strconv.ParseFloat(strings.TrimSpace(kv[1]), 64); err == nil {
					quality = parsed
				}
			}
		}
		if quality > 0 {
			return true
		}
	}
	return false
}

func shouldSkipGzipPath(path string) bool {
	return path == "/api/chat/events" ||
		path == "/api/chat/run_sse" || strings.HasSuffix(path, "/run-stream") ||
		strings.HasPrefix(path, "/api/chat/terminals/") ||
		strings.HasPrefix(path, "/api/chat/media/") ||
		path == "/api/chat/image_proxy" ||
		path == "/api/chat/workspace/file"
}

func isCompressibleContentType(contentType string) bool {
	mediaType := strings.ToLower(strings.TrimSpace(strings.Split(contentType, ";")[0]))
	switch mediaType {
	case "application/json",
		"text/plain",
		"text/markdown",
		"text/html",
		"text/css",
		"application/javascript",
		"text/javascript",
		"image/svg+xml":
		return true
	default:
		return strings.HasSuffix(mediaType, "+json")
	}
}

func appendVaryHeader(headers http.Header, value string) {
	for _, existing := range headers.Values("Vary") {
		for _, token := range strings.Split(existing, ",") {
			if strings.EqualFold(strings.TrimSpace(token), value) {
				return
			}
		}
	}
	headers.Add("Vary", value)
}

type gzipResponseWriter struct {
	w           http.ResponseWriter
	statusCode  int
	wroteHeader bool
	decided     bool
	useGzip     bool
	buf         []byte
	gz          *gzip.Writer
}

func (g *gzipResponseWriter) Header() http.Header {
	return g.w.Header()
}

func (g *gzipResponseWriter) Unwrap() http.ResponseWriter {
	return g.w
}

func (g *gzipResponseWriter) WriteHeader(code int) {
	if g.wroteHeader {
		return
	}
	g.statusCode = code
	g.wroteHeader = true
	if code < 200 || code >= 300 || code == http.StatusNoContent || code == http.StatusNotModified {
		g.decided = true
		g.useGzip = false
		g.w.WriteHeader(code)
	}
}

func (g *gzipResponseWriter) startDirect() {
	g.decided = true
	g.useGzip = false
	if g.statusCode == 0 {
		g.statusCode = http.StatusOK
	}
	g.w.WriteHeader(g.statusCode)
}

func (g *gzipResponseWriter) startGzip() {
	g.decided = true
	g.useGzip = true
	if g.statusCode == 0 {
		g.statusCode = http.StatusOK
	}
	headers := g.w.Header()
	appendVaryHeader(headers, "Accept-Encoding")
	headers.Set("Content-Encoding", "gzip")
	headers.Del("Content-Length")
	g.w.WriteHeader(g.statusCode)
	gz := gzipWriterPool.Get().(*gzip.Writer)
	gz.Reset(g.w)
	g.gz = gz
}

func (g *gzipResponseWriter) canCompress() bool {
	headers := g.w.Header()
	if headers.Get("Content-Encoding") != "" {
		return false
	}
	return isCompressibleContentType(headers.Get("Content-Type"))
}

func (g *gzipResponseWriter) Write(p []byte) (int, error) {
	if !g.wroteHeader {
		g.WriteHeader(http.StatusOK)
	}
	if g.decided {
		if g.useGzip {
			return g.gz.Write(p)
		}
		return g.w.Write(p)
	}
	if !g.canCompress() {
		g.startDirect()
		if len(g.buf) > 0 {
			if _, err := g.w.Write(g.buf); err != nil {
				return 0, err
			}
			g.buf = nil
		}
		return g.w.Write(p)
	}
	if len(g.buf)+len(p) < gzipMinBytes {
		g.buf = append(g.buf, p...)
		return len(p), nil
	}
	g.startGzip()
	if len(g.buf) > 0 {
		if _, err := g.gz.Write(g.buf); err != nil {
			return 0, err
		}
		g.buf = nil
	}
	return g.gz.Write(p)
}

func (g *gzipResponseWriter) Flush() {
	if !g.decided {
		if !g.wroteHeader {
			g.statusCode = http.StatusOK
			g.wroteHeader = true
		}
		g.startDirect()
		if len(g.buf) > 0 {
			_, _ = g.w.Write(g.buf)
			g.buf = nil
		}
	} else if g.useGzip && g.gz != nil {
		_ = g.gz.Flush()
	}
	if flusher, ok := g.w.(http.Flusher); ok {
		flusher.Flush()
	}
}

func (g *gzipResponseWriter) Close() {
	if g.useGzip && g.gz != nil {
		_ = g.gz.Close()
		g.gz.Reset(io.Discard)
		gzipWriterPool.Put(g.gz)
		g.gz = nil
		return
	}
	if !g.decided {
		if g.wroteHeader || len(g.buf) > 0 {
			g.startDirect()
			if len(g.buf) > 0 {
				_, _ = g.w.Write(g.buf)
				g.buf = nil
			}
		}
	}
}

func (s *Server) withGzipCompression(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method == http.MethodHead || r.Method == http.MethodOptions ||
			shouldSkipGzipPath(r.URL.Path) ||
			!acceptsGzip(r.Header.Get("Accept-Encoding")) {
			next.ServeHTTP(w, r)
			return
		}
		gw := &gzipResponseWriter{w: w}
		defer gw.Close()
		next.ServeHTTP(gw, r)
	})
}

func formatWeakETag(body []byte) string {
	sum := sha256.Sum256(body)
	return `W/"` + hex.EncodeToString(sum[:16]) + `"`
}

func normalizeETagToken(raw string) string {
	trimmed := strings.TrimSpace(raw)
	if strings.HasPrefix(trimmed, "W/") || strings.HasPrefix(trimmed, "w/") {
		trimmed = strings.TrimSpace(trimmed[2:])
	}
	return trimmed
}

func etagMatches(ifNoneMatch, etag string) bool {
	if strings.TrimSpace(ifNoneMatch) == "" || strings.TrimSpace(etag) == "" {
		return false
	}
	target := normalizeETagToken(etag)
	for _, candidate := range strings.Split(ifNoneMatch, ",") {
		c := strings.TrimSpace(candidate)
		if c == "*" || normalizeETagToken(c) == target {
			return true
		}
	}
	return false
}

func parsePositiveQueryInt(values url.Values, key string) (int, bool, error) {
	if !values.Has(key) {
		return 0, false, nil
	}
	raw := strings.TrimSpace(values.Get(key))
	if raw == "" {
		return 0, false, nil
	}
	parsed, err := strconv.Atoi(raw)
	if err != nil || parsed <= 0 {
		return 0, false, fmt.Errorf("%s 必须是正整数", key)
	}
	return parsed, true, nil
}

func parseNonNegativeQueryInt(values url.Values, key string) (int, bool, error) {
	if !values.Has(key) {
		return 0, false, nil
	}
	raw := strings.TrimSpace(values.Get(key))
	if raw == "" {
		return 0, false, nil
	}
	parsed, err := strconv.Atoi(raw)
	if err != nil || parsed < 0 {
		return 0, false, fmt.Errorf("%s 必须是非负整数", key)
	}
	return parsed, true, nil
}

func isUserAuthor(author string) bool {
	lower := strings.ToLower(strings.TrimSpace(author))
	return lower == "user" || lower == "human"
}

func toolCallKey(invocationID, callID string) string {
	return invocationID + "\x00" + callID
}

// nudgeWindowStartForToolPairs walks start backward by up to maxToolPairNudgeBack
// events so that tool_result parts at the beginning of events[start:end] remain
// paired with their matching tool_call parts.
func nudgeWindowStartForToolPairs(events []EventView, start, end int) int {
	if start <= 0 || start >= end {
		return start
	}
	minStart := max(0, start-maxToolPairNudgeBack)
	for start > minStart {
		calls := make(map[string]struct{})
		unmatched := make(map[string]struct{})
		for i := start; i < end; i++ {
			ev := events[i]
			for _, part := range ev.Parts {
				if part.CallID == "" {
					continue
				}
				key := toolCallKey(ev.InvocationID, part.CallID)
				switch part.Type {
				case "tool_call":
					calls[key] = struct{}{}
				case "tool_result":
					if _, ok := calls[key]; !ok {
						unmatched[key] = struct{}{}
					}
				}
			}
		}
		if len(unmatched) == 0 {
			break
		}
		// Check whether any event in [minStart, start) actually provides one of the unmatched calls.
		matchedIdx := -1
		for i := start - 1; i >= minStart; i-- {
			ev := events[i]
			for _, part := range ev.Parts {
				if part.Type == "tool_call" && part.CallID != "" {
					if _, needed := unmatched[toolCallKey(ev.InvocationID, part.CallID)]; needed {
						matchedIdx = i
						break
					}
				}
			}
			if matchedIdx >= 0 {
				break
			}
		}
		if matchedIdx < 0 {
			break
		}
		start = matchedIdx
	}
	return start
}

type sessionEventWindow struct {
	Events   []EventView
	Offset   int
	Total    int
	Windowed bool
}

func sliceSessionEvents(events []EventView, query url.Values) (sessionEventWindow, error) {
	total := len(events)
	tail, hasTail, err := parsePositiveQueryInt(query, "tail")
	if err != nil {
		return sessionEventWindow{}, err
	}
	before, hasBefore, err := parseNonNegativeQueryInt(query, "before")
	if err != nil {
		return sessionEventWindow{}, err
	}
	limit, hasLimit, err := parsePositiveQueryInt(query, "limit")
	if err != nil {
		return sessionEventWindow{}, err
	}
	if hasTail && hasBefore {
		return sessionEventWindow{}, fmt.Errorf("tail 与 before 不能同时使用")
	}
	if !hasTail && !hasBefore {
		return sessionEventWindow{
			Events:   events,
			Offset:   0,
			Total:    total,
			Windowed: false,
		}, nil
	}

	if hasBefore {
		if !hasLimit {
			limit = defaultBeforeEventsLimit
		}
		if limit > maxSessionWindowLimit {
			limit = maxSessionWindowLimit
		}
		end := min(before, total)
		start := max(0, end-limit)
		start = nudgeWindowStartForToolPairs(events, start, end)
		return sessionEventWindow{
			Events:   events[start:end],
			Offset:   start,
			Total:    total,
			Windowed: true,
		}, nil
	}

	// hasTail
	if tail > maxSessionWindowLimit {
		tail = maxSessionWindowLimit
	}
	start := max(0, total-tail)
	includeLastUser := false
	if raw := strings.TrimSpace(query.Get("includeLastUser")); raw != "" {
		if parsed, err := strconv.ParseBool(raw); err == nil {
			includeLastUser = parsed
		}
	}
	if includeLastUser && total > 0 {
		maxWithUser := max(tail*3, 120)
		if maxWithUser > maxSessionWindowLimit {
			maxWithUser = maxSessionWindowLimit
		}
		for i := total - 1; i >= 0; i-- {
			if isUserAuthor(events[i].Author) {
				if total-i <= maxWithUser && i < start {
					start = i
				}
				break
			}
		}
	}
	start = nudgeWindowStartForToolPairs(events, start, total)
	return sessionEventWindow{
		Events:   events[start:total],
		Offset:   start,
		Total:    total,
		Windowed: true,
	}, nil
}
