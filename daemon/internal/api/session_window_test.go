package api

import (
	"compress/gzip"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"strings"
	"testing"
)

func TestSliceSessionEventsWindowingAndToolPairs(t *testing.T) {
	events := []EventView{
		{ID: "e0", Author: "user", Parts: []EventPart{{Type: "text", Text: "first"}}},
		{ID: "e1", InvocationID: "inv1", Author: "assistant", Parts: []EventPart{{Type: "tool_call", CallID: "c1", Name: "Read"}}},
		{ID: "e2", InvocationID: "inv1", Author: "assistant", Parts: []EventPart{{Type: "tool_result", CallID: "c1", Name: "Read"}}},
		{ID: "e3", Author: "assistant", Parts: []EventPart{{Type: "text", Text: "reply1"}}},
		{ID: "e4", Author: "user", Parts: []EventPart{{Type: "text", Text: "second"}}},
		{ID: "e5", InvocationID: "inv2", Author: "assistant", Parts: []EventPart{{Type: "tool_call", CallID: "c2", Name: "shell"}}},
		{ID: "e6", InvocationID: "inv2", Author: "assistant", Parts: []EventPart{{Type: "tool_result", CallID: "c2", Name: "shell"}}},
		{ID: "e7", Author: "assistant", Parts: []EventPart{{Type: "text", Text: "reply2"}}},
	}

	// Default (no params) returns full unwindowed slice.
	full, err := sliceSessionEvents(events, url.Values{})
	if err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	if full.Windowed || full.Offset != 0 || len(full.Events) != len(events) {
		t.Fatalf("unexpected full window: %+v", full)
	}

	// tail=2 lands on e6 (tool_result for c2), so it should nudge back to e5 (tool_call for c2).
	tailPaired, err := sliceSessionEvents(events, url.Values{"tail": {"2"}})
	if err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	if !tailPaired.Windowed || tailPaired.Offset != 5 || len(tailPaired.Events) != 3 || tailPaired.Events[0].ID != "e5" {
		t.Fatalf("expected nudged tail starting at e5 (offset 5), got offset=%d len=%d first=%v", tailPaired.Offset, len(tailPaired.Events), tailPaired.Events[0].ID)
	}

	// tail=2&includeLastUser=1 should include back to e4 (last user message).
	tailWithUser, err := sliceSessionEvents(events, url.Values{"tail": {"2"}, "includeLastUser": {"1"}})
	if err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	if !tailWithUser.Windowed || tailWithUser.Offset != 4 || len(tailWithUser.Events) != 4 || tailWithUser.Events[0].ID != "e4" {
		t.Fatalf("expected tail including last user e4 (offset 4), got offset=%d len=%d", tailWithUser.Offset, len(tailWithUser.Events))
	}

	// before=4&limit=2 lands on [e2, e3], where e2 is tool_result for c1 -> nudges back to e1.
	beforePage, err := sliceSessionEvents(events, url.Values{"before": {"4"}, "limit": {"2"}})
	if err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	if !beforePage.Windowed || beforePage.Offset != 1 || len(beforePage.Events) != 3 || beforePage.Events[0].ID != "e1" || beforePage.Events[2].ID != "e3" {
		t.Fatalf("expected before page [e1..e3] (offset 1), got offset=%d len=%d", beforePage.Offset, len(beforePage.Events))
	}

	// Mutual exclusion.
	if _, err := sliceSessionEvents(events, url.Values{"tail": {"2"}, "before": {"4"}}); err == nil {
		t.Fatalf("expected error when both tail and before are set")
	}
}

func TestGzipMiddlewareAndSessionETag304(t *testing.T) {
	largeBody := strings.Repeat(`{"key":"value","nested":"abcdefghijklmnopqrstuvwxyz"}`, 40)
	s := &Server{}
	handler := s.withGzipCompression(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/api/chat/sessions/big":
			etag := formatWeakETag([]byte(largeBody))
			w.Header().Set("ETag", etag)
			if etagMatches(r.Header.Get("If-None-Match"), etag) {
				w.WriteHeader(http.StatusNotModified)
				return
			}
			w.Header().Set("Content-Type", "application/json; charset=utf-8")
			w.WriteHeader(http.StatusOK)
			_, _ = w.Write([]byte(largeBody))
		case "/api/chat/events":
			w.Header().Set("Content-Type", "text/event-stream")
			w.WriteHeader(http.StatusOK)
			_, _ = w.Write([]byte("data: " + largeBody + "\n\n"))
		case "/api/chat/small":
			w.Header().Set("Content-Type", "application/json")
			w.WriteHeader(http.StatusOK)
			_, _ = w.Write([]byte(`{"ok":true}`))
		}
	}))

	// 1. Large JSON with Accept-Encoding: gzip -> compressed + ETag.
	req := httptest.NewRequest(http.MethodGet, "/api/chat/sessions/big", nil)
	req.Header.Set("Accept-Encoding", "gzip, deflate")
	rec := httptest.NewRecorder()
	handler.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("expected 200, got %d", rec.Code)
	}
	if rec.Header().Get("Content-Encoding") != "gzip" {
		t.Fatalf("expected gzip Content-Encoding, got %q", rec.Header().Get("Content-Encoding"))
	}
	etag := rec.Header().Get("ETag")
	if etag == "" {
		t.Fatalf("expected ETag header")
	}
	gr, err := gzip.NewReader(rec.Body)
	if err != nil {
		t.Fatalf("gzip reader failed: %v", err)
	}
	plain, err := io.ReadAll(gr)
	_ = gr.Close()
	if err != nil || string(plain) != largeBody {
		t.Fatalf("decompressed mismatch: err=%v len=%d", err, len(plain))
	}

	// 2. Conditional GET with matching If-None-Match -> 304 Not Modified, empty body, no gzip.
	req304 := httptest.NewRequest(http.MethodGet, "/api/chat/sessions/big", nil)
	req304.Header.Set("Accept-Encoding", "gzip")
	req304.Header.Set("If-None-Match", etag)
	rec304 := httptest.NewRecorder()
	handler.ServeHTTP(rec304, req304)
	if rec304.Code != http.StatusNotModified {
		t.Fatalf("expected 304, got %d", rec304.Code)
	}
	if rec304.Body.Len() != 0 {
		t.Fatalf("expected empty 304 body, got %d bytes", rec304.Body.Len())
	}

	// 3. SSE endpoint must never be gzipped.
	reqSSE := httptest.NewRequest(http.MethodGet, "/api/chat/events", nil)
	reqSSE.Header.Set("Accept-Encoding", "gzip")
	recSSE := httptest.NewRecorder()
	handler.ServeHTTP(recSSE, reqSSE)
	if recSSE.Header().Get("Content-Encoding") != "" {
		t.Fatalf("SSE must not be compressed, got %q", recSSE.Header().Get("Content-Encoding"))
	}

	// 4. Small JSON (<1KiB) stays uncompressed.
	reqSmall := httptest.NewRequest(http.MethodGet, "/api/chat/small", nil)
	reqSmall.Header.Set("Accept-Encoding", "gzip")
	recSmall := httptest.NewRecorder()
	handler.ServeHTTP(recSmall, reqSmall)
	if recSmall.Header().Get("Content-Encoding") != "" {
		t.Fatalf("small payload must not be compressed, got %q", recSmall.Header().Get("Content-Encoding"))
	}
	var parsed map[string]any
	if err := json.Unmarshal(recSmall.Body.Bytes(), &parsed); err != nil || parsed["ok"] != true {
		t.Fatalf("small payload corrupted: %s", recSmall.Body.String())
	}
}
