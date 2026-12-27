package api

import (
	"bytes"
	"database/sql"
	"encoding/json"
	"net/http"
	"slices"
	"strconv"
	"time"

	"github.com/arloor/tuka/daemon/internal/sessionrun"
)

func (s *Server) runStream(w http.ResponseWriter, r *http.Request) {
	user, ok := s.userID(w, r)
	if !ok {
		return
	}
	var cursor uint64
	if raw := r.URL.Query().Get("cursor"); raw != "" {
		n, e := strconv.ParseUint(raw, 10, 64)
		if e != nil {
			runError(w, sessionrun.Conflict("invalid_argument"))
			return
		}
		cursor = n
	}
	s.readRunStream(w, r, user, r.PathValue("sessionID"), cursor, true)
}

// Subscribe and copy under the same registry lock. A slow subscriber never
// owns a writer lock, and the durable identity is checked on both sides.
func (s *Server) readRunStream(w http.ResponseWriter, r *http.Request, user, sid string, cursor uint64, live bool) {
	q := r.URL.Query()
	id := q.Get("runId")
	k := s.runKey(user, sid)
	c := s.cfg.SessionRuns
	if c == nil || id == "" {
		runError(w, sessionrun.Stale)
		return
	}
	f, ok := w.(http.Flusher)
	if live && !ok {
		runError(w, sessionrun.Stale)
		return
	}
	if live {
		w.Header().Set("Content-Type", "text/event-stream")
		w.Header().Set("Cache-Control", "no-cache, no-transform")
	}
	announced, committed := false, false
	var tracked *activeRun
	var lastContinuation []byte
	for {
		snap, e := c.Stream(r.Context(), k, id)
		if e != nil && e != sql.ErrNoRows {
			if !live || !announced {
				runError(w, e)
			}
			return
		}
		reset := e != nil || q.Get("bootId") != s.bootID || snap.Active != id
		terminal := e == nil && q.Get("bootId") == s.bootID && snap.Phase == "terminal"
		var early []EarlyToolResult
		var changed <-chan struct{}
		events := []EventView{}
		next := cursor
		more := false
		closed := false
		if !reset || live && terminal {
			s.runs.mu.Lock()
			current := s.runs.runs[user+"\x00"+sid]
			if tracked == nil {
				if current != nil && current.id == id {
					tracked = current
				} else if live {
					tracked = s.runs.recent[id]
				}
			}
			if run := tracked; run != nil {
				closed = run.closed
				early = slices.Clone(run.earlyToolResults)
				if closed {
					changed = run.settled
				} else {
					if run.changed == nil {
						run.changed = make(chan struct{})
					}
					changed = run.changed
				}
				reset = cursor < run.base || cursor > run.base+uint64(len(run.events))
				if !reset {
					remaining := run.events[cursor-run.base:]
					more = len(remaining) > 128
					events = append(events, remaining[:min(len(remaining), 128)]...)
					next += uint64(len(events))
				}
			} else if live && terminal && announced {
				// A channel may settle before it ever registers a stream.
				reset = false
			} else if current != nil || snap.Phase != "admitting" && !live {
				reset = true
			}
			s.runs.mu.Unlock()
		}

		if reset {
			sessionrun.StreamReset(r.Context())
			events = []EventView{}
			next = 0
			more = false
		}
		if !s.allowWorkPaths(r.Context(), user) {
			for i, v := range events {
				events[i].Parts = slices.Clone(v.Parts)
				hideWorkPaths(&events[i])
			}
		}
		s.projectSubagentReceipts(user, sid, events)
		page := map[string]any{"runId": id, "bootId": s.bootID, "revision": snap.Revision, "events": events, "nextCursor": next, "running": !reset && !terminal, "hasMore": more, "resetRequired": reset}
		if !reset {
			page["earlyToolResults"] = early
			if !terminal && s.cfg.Steer != nil {
				page["pendingSteers"] = s.cfg.Steer.Pending(user, sid)
			}
		}
		if !live {
			if !reset {
				if e := s.addContinuation(r.Context(), page, user, sid); e != nil {
					runError(w, e)
					return
				}
			}
			if terminal && snap.Error != "" {
				page["error"] = ErrorView{Code: snap.Error, Message: "运行未正常完成"}
			}
			writeJSON(w, 200, page)
			return
		}
		if !reset && !announced && snap.Phase != "admitting" {
			if writeSSE(w, f, s.cfg.SSEWriteTimeout, "session", map[string]any{"runId": id, "sessionId": sid, "bootId": s.bootID, "historyEpoch": snap.Epoch}) != nil {
				return
			}
			announced = true
		}
		if reset {
			_ = writeSSE(w, f, s.cfg.SSEWriteTimeout, "reset", page)
			return
		}
		// During normal execution publish evidence immediately. Once closed,
		// drain every remaining page before publishing the final evidence.
		if !terminal && !closed && !committed && snap.Event != "" {
			if writeSSE(w, f, s.cfg.SSEWriteTimeout, "input_committed", map[string]any{"runId": id, "eventId": snap.Event, "revision": snap.Revision}) != nil {
				return
			}
			snap.InputVisible(r.Context())
			committed = true
		}
		for _, ev := range events {
			if writeSSE(w, f, s.cfg.SSEWriteTimeout, "event", ev) != nil {
				return
			}
		}
		cursor = next
		if more {
			continue
		}
		if terminal {
			if !committed && snap.Event != "" {
				if writeSSE(w, f, s.cfg.SSEWriteTimeout, "input_committed", map[string]any{"runId": id, "eventId": snap.Event, "revision": snap.Revision}) != nil {
					return
				}
				snap.InputVisible(r.Context())
			}
			kind := "done"
			if snap.Outcome == "error" || snap.Outcome == "needs_review" {
				kind = "error"
			}
			page["events"] = []EventView{}
			page["status"] = snap.Outcome
			page["code"] = snap.Error
			_ = writeSSE(w, f, s.cfg.SSEWriteTimeout, kind, page)
			return
		}
		cursorFrame := map[string]any{"nextCursor": next, "revision": snap.Revision}
		continuation := map[string]any{}
		if len(early) > 0 {
			continuation["earlyToolResults"] = early
		} else {
			continuation["earlyToolResults"] = []EarlyToolResult{}
		}
		if s.cfg.Steer != nil {
			continuation["pendingSteers"] = s.cfg.Steer.Pending(user, sid)
		}
		if s.cfg.Questions != nil {
			if q := s.cfg.Questions.PendingForSession(user, sid); q != nil {
				continuation["pendingQuestion"] = q
			}
		}
		// Only include continuation fields on initial cursor frame or when state
		// changes so high-rate token streaming does not emit redundant empty arrays.
		if rawCont, err := json.Marshal(continuation); err == nil && (lastContinuation == nil || !bytes.Equal(rawCont, lastContinuation)) {
			for k, v := range continuation {
				cursorFrame[k] = v
			}
			lastContinuation = rawCont
		}
		if writeSSE(w, f, s.cfg.SSEWriteTimeout, "cursor", cursorFrame) != nil {
			return
		}
		wait := 10 * time.Second
		if changed == nil || closed {
			wait = 100 * time.Millisecond
		}
		select {
		case <-r.Context().Done():
			return
		case <-changed:
		case <-time.After(wait):
		}
	}
}
