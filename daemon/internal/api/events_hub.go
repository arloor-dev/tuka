package api

import (
	"encoding/json"
	"fmt"
	"net/http"
	"sync"
	"time"
)

// GlobalEvent is one real-time notification pushed over GET /api/chat/events
// so the desktop sidebar, status bar, and notifications stay synchronized with
// background Feishu runs, title updates, and scheduled tasks.
type GlobalEvent struct {
	Type      string         `json:"type"`
	Timestamp string         `json:"timestamp"`
	Payload   map[string]any `json:"payload,omitempty"`
}

// EventHub fans out GlobalEvent messages to connected desktop SSE clients.
type EventHub struct {
	mu      sync.Mutex
	nextID  int
	clients map[int]chan GlobalEvent
}

// NewEventHub creates an empty SSE broadcast hub.
func NewEventHub() *EventHub {
	return &EventHub{clients: make(map[int]chan GlobalEvent)}
}

// Publish broadcasts one event to all current subscribers without blocking.
func (h *EventHub) Publish(eventType string, payload map[string]any) {
	if h == nil {
		return
	}
	evt := GlobalEvent{
		Type:      eventType,
		Timestamp: time.Now().UTC().Format(time.RFC3339Nano),
		Payload:   payload,
	}
	h.mu.Lock()
	defer h.mu.Unlock()
	for _, ch := range h.clients {
		select {
		case ch <- evt:
		default:
		}
	}
}

// Close disconnects all subscribers and prevents new subscriptions.
func (h *EventHub) Close() {
	if h == nil {
		return
	}
	h.mu.Lock()
	defer h.mu.Unlock()
	for _, ch := range h.clients {
		close(ch)
	}
	h.clients = nil
}

func (h *EventHub) subscribe() (int, <-chan GlobalEvent) {
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.clients == nil {
		ch := make(chan GlobalEvent)
		close(ch)
		return 0, ch
	}
	h.nextID++
	id := h.nextID
	ch := make(chan GlobalEvent, 64)
	h.clients[id] = ch
	return id, ch
}

func (h *EventHub) unsubscribe(id int) {
	h.mu.Lock()
	defer h.mu.Unlock()
	if ch, ok := h.clients[id]; ok {
		delete(h.clients, id)
		close(ch)
	}
}

func (s *Server) streamGlobalEvents(w http.ResponseWriter, request *http.Request) {
	if _, ok := s.userID(w, request); !ok {
		return
	}
	if s.cfg.Events == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "事件流未启用")
		return
	}
	flusher, ok := w.(http.Flusher)
	if !ok {
		writeError(w, http.StatusInternalServerError, "unavailable", "不支持流式响应")
		return
	}
	w.Header().Set("Content-Type", "text/event-stream; charset=utf-8")
	w.Header().Set("Cache-Control", "no-cache, no-transform")
	w.Header().Set("Connection", "keep-alive")
	w.WriteHeader(http.StatusOK)

	// Send initial snapshot of Feishu status immediately upon connecting.
	if s.cfg.FeishuStatus != nil {
		state, errMsg := s.cfg.FeishuStatus()
		_ = writeGlobalSSE(w, flusher, GlobalEvent{
			Type:      "feishu_status",
			Timestamp: time.Now().UTC().Format(time.RFC3339Nano),
			Payload:   map[string]any{"state": state, "error": errMsg},
		})
	}

	id, ch := s.cfg.Events.subscribe()
	defer s.cfg.Events.unsubscribe(id)

	keepalive := time.NewTicker(25 * time.Second)
	defer keepalive.Stop()
	for {
		select {
		case <-request.Context().Done():
			return
		case <-keepalive.C:
			if _, err := fmt.Fprint(w, ": ping\n\n"); err != nil {
				return
			}
			flusher.Flush()
		case evt, open := <-ch:
			if !open {
				return
			}
			if err := writeGlobalSSE(w, flusher, evt); err != nil {
				return
			}
		}
	}
}

func writeGlobalSSE(w http.ResponseWriter, flusher http.Flusher, evt GlobalEvent) error {
	encoded, err := json.Marshal(evt)
	if err != nil {
		return err
	}
	if _, err := fmt.Fprintf(w, "event: %s\ndata: %s\n\n", evt.Type, encoded); err != nil {
		return err
	}
	flusher.Flush()
	return nil
}
