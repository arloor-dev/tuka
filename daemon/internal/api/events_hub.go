package api

import (
	"context"
	"encoding/json"
	"fmt"
	"maps"
	"net/http"
	"strings"
	"sync"
	"time"

	"github.com/arloor/tuka/daemon/internal/asynctask"
)

// GlobalEvent is one real-time notification pushed over GET /api/chat/events
// so the desktop sidebar, status bar, and notifications stay synchronized with
// background Feishu runs, title updates, and scheduled tasks.
type GlobalEvent struct {
	Type      string         `json:"type"`
	Timestamp string         `json:"timestamp"`
	Payload   map[string]any `json:"payload,omitempty"`
}

type eventSubscriber struct {
	ch     chan GlobalEvent
	scope  AuthScope
	userID string
}

// EventHub fans out GlobalEvent messages to connected SSE clients.
type EventHub struct {
	mu      sync.Mutex
	nextID  int
	clients map[int]eventSubscriber
}

// NewEventHub creates an empty SSE broadcast hub.
func NewEventHub() *EventHub {
	return &EventHub{clients: make(map[int]eventSubscriber)}
}

// Publish broadcasts one event to all current subscribers without blocking.
func (h *EventHub) Publish(eventType string, payload map[string]any) {
	h.publish(eventType, payload, false, "")
}

// PublishLocalAdmin broadcasts one event only to local-admin subscribers without blocking.
func (h *EventHub) PublishLocalAdmin(eventType string, payload map[string]any) {
	h.publish(eventType, payload, true, "")
}

// PublishForUser sends one event only to subscribers for the given user.
func (h *EventHub) PublishForUser(userID, eventType string, payload map[string]any) {
	if strings.TrimSpace(userID) == "" {
		return
	}
	h.publish(eventType, payload, false, userID)
}

func (h *EventHub) PublishAsyncTask(user, event string, v asynctask.View) {
	h.PublishForUser(user, event, map[string]any{"sessionId": v.SessionID, "task": v})
}

func (h *EventHub) PublishSubagentTask(user string, payload map[string]any) {
	h.PublishForUser(user, "subagent_task_updated", payload)
}

func (h *EventHub) PublishInlineShellOutput(user string, v asynctask.View) {
	h.PublishForUser(user, "shell_task_output_available", map[string]any{
		"sessionId":    v.SessionID,
		"invocationId": v.InvocationID,
		"callId":       v.CallID,
		"status":       v.Status,
		"startedAt":    v.Started,
		"stdoutBytes":  v.Stdout,
		"stderrBytes":  v.Stderr,
	})
}

func (h *EventHub) publish(eventType string, payload map[string]any, localAdminOnly bool, userID string) {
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
	for _, sub := range h.clients {
		if (localAdminOnly && sub.scope != ScopeLocalAdmin) || (userID != "" && sub.userID != userID) {
			continue
		}
		select {
		case sub.ch <- evt:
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
	for _, sub := range h.clients {
		close(sub.ch)
	}
	h.clients = nil
}

func (h *EventHub) subscribe() (int, <-chan GlobalEvent) {
	return h.subscribeWithScope(ScopeLocalAdmin, "")
}

func (h *EventHub) subscribeWithScope(scope AuthScope, userID string) (int, <-chan GlobalEvent) {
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
	h.clients[id] = eventSubscriber{ch: ch, scope: scope, userID: userID}
	return id, ch
}

func (h *EventHub) unsubscribe(id int) {
	h.mu.Lock()
	defer h.mu.Unlock()
	if sub, ok := h.clients[id]; ok {
		delete(h.clients, id)
		close(sub.ch)
	}
}

func (s *Server) streamGlobalEvents(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok {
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
	// Clients repair their snapshot as soon as headers arrive. Subscribe
	// first so updates cannot fall between that snapshot and the first frame.
	id, ch := s.cfg.Events.subscribeWithScope(AuthScopeFromContext(request.Context()), userID)
	defer s.cfg.Events.unsubscribe(id)
	w.Header().Set("Content-Type", "text/event-stream; charset=utf-8")
	w.Header().Set("Cache-Control", "no-cache, no-transform")
	w.Header().Set("Connection", "keep-alive")
	w.WriteHeader(http.StatusOK)
	flusher.Flush()

	// Send initial snapshot of Feishu status immediately upon connecting.
	if s.cfg.FeishuStatus != nil {
		state, errMsg := s.cfg.FeishuStatus()
		_ = writeGlobalSSE(w, flusher, GlobalEvent{
			Type:      "feishu_status",
			Timestamp: time.Now().UTC().Format(time.RFC3339Nano),
			Payload:   map[string]any{"state": state, "error": errMsg},
		})
	}

	notificationTitles := request.Header.Get("X-Tuka-Notification-Titles") == "1"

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
			if notificationTitles {
				evt = s.withNotificationTitle(request.Context(), userID, evt)
			}
			if err := writeGlobalSSE(w, flusher, evt); err != nil {
				return
			}
		}
	}
}

func (s *Server) withNotificationTitle(ctx context.Context, userID string, evt GlobalEvent) GlobalEvent {
	sid, _ := evt.Payload["sessionId"].(string)
	if sid == "" || s.cfg.SessionLookup == nil {
		return evt
	}
	switch evt.Type {
	case "run_finished":
		if evt.Payload["source"] == "manual_compaction" || evt.Payload["status"] == "cancelled" {
			return evt
		}
	case "user_question_requested":
	default:
		return evt
	}
	ctx, cancel := context.WithTimeout(ctx, 200*time.Millisecond)
	defer cancel()
	title, err := s.cfg.SessionLookup.Title(ctx, s.cfg.AppName, userID, sid)
	if err == nil && strings.TrimSpace(title) != "" {
		// EventHub shares the original map with every subscriber.
		evt.Payload = maps.Clone(evt.Payload)
		evt.Payload["sessionTitle"] = title
	}
	return evt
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
