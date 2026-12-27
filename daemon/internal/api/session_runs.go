package api

import (
	"context"
	"crypto/sha256"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"strings"
	"sync"
	"time"

	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/localmedia"
	"github.com/arloor/tuka/daemon/internal/sessionrun"
)

func (s *Server) runsEnabled() bool { return s.cfg.SessionRuns != nil && s.cfg.EnableSessionRuns }
func (s *Server) runKey(user, sid string) sessionrun.Key {
	return sessionrun.Key{App: s.cfg.AppName, User: user, Session: sid}
}
func (s *Server) mountSessionRuns(m *http.ServeMux) {
	if s.cfg.SessionRuns == nil {
		return
	}
	m.HandleFunc("POST /api/chat/submissions", s.submitRun)
	m.HandleFunc("GET /api/chat/pending-sessions", s.pendingSessions)
	m.HandleFunc("GET /api/chat/operations/{op}", s.operation)
	m.HandleFunc("POST /api/chat/operations/{op}/cancel", func(w http.ResponseWriter, r *http.Request) { s.runAction(w, r, "cancel_operation") })
	m.HandleFunc("GET /api/chat/sessions/{sessionID}/run-state", s.runState)
	m.HandleFunc("POST /api/chat/sessions/{sessionID}/queue-actions", func(w http.ResponseWriter, r *http.Request) { s.runAction(w, r, "") })
	m.HandleFunc("GET /api/chat/sessions/{sessionID}/run-stream", s.runStream)
}

// A restart may leave a paused first submission without an ADK session.
// Do not manufacture history or require the original device's operation ID
// to recover it. Return only the head and its CAS fields, never route data.
func (s *Server) pendingSessions(w http.ResponseWriter, r *http.Request) {
	user, ok := s.userID(w, r)
	if !ok {
		return
	}
	c := s.cfg.SessionRuns
	rows, err := c.Reader.QueryContext(r.Context(), `
		SELECT s.sid,s.revision,s.epoch,s.gate,s.pause,i.item,i.version,i.state,i.origin,i.authority,i.error,
		       CASE WHEN i.origin='client' THEN coalesce(substr(json_extract(i.payload,'$.message'),1,100),'') ELSE '' END
		FROM tuka_run_sessions s JOIN tuka_run_items i USING(app,user,sid)
		WHERE s.app=? AND s.user=? AND s.pause!='' AND s.active='' AND s.gate IN ('ready','needs_review')
		  AND i.state IN ('queued','blocked','needs_review','editing')
		  AND NOT EXISTS(SELECT 1 FROM sessions WHERE app_name=s.app AND user_id=s.user AND id=s.sid)
		  AND NOT EXISTS(SELECT 1 FROM tuka_run_items prior WHERE prior.app=s.app AND prior.user=s.user AND prior.sid=s.sid
		    AND prior.position<i.position AND prior.state IN ('queued','blocked','needs_review','editing','converting'))
		ORDER BY s.updated,s.sid`, s.cfg.AppName, user)
	if err != nil {
		runError(w, err)
		return
	}
	defer rows.Close()
	callerAuth := s.runAuthority(r, user)
	enabled := s.runsEnabled()
	out := []sessionrun.Snapshot{}
	for rows.Next() {
		snap := sessionrun.Snapshot{Boot: c.Boot, Instance: s.instanceID}
		var item sessionrun.Item
		var preview string
		if err := rows.Scan(&snap.Session, &snap.Revision, &snap.Epoch, &snap.Gate, &snap.Pause,
			&item.ID, &item.Version, &item.State, &item.Origin, &item.Authority, &item.Error, &preview); err != nil {
			runError(w, err)
			return
		}
		if preview != "" {
			item.Payload, _ = json.Marshal(map[string]string{"message": preview})
		}
		snap.Queue = []sessionrun.Item{item}
		snap.SetItemActions(callerAuth, enabled)
		out = append(out, snap)
	}
	if err := rows.Err(); err != nil {
		runError(w, err)
		return
	}
	w.Header().Set("Cache-Control", "private, no-store")
	writeJSON(w, 200, out)
}
func (s *Server) runAuthority(r *http.Request, user string) string {
	if AuthScopeFromContext(r.Context()) == ScopeRemoteClient {
		l, _ := r.Context().Value(leaseKey{}).(asyncLease)
		return "remote:" + l.ref
	}
	if s.canUseMCP(r, user) {
		return "local:mcp"
	}
	return "local"
}
func runError(w http.ResponseWriter, e error) {
	var conflict sessionrun.Conflict
	status := 409
	code := "unavailable"
	if errors.As(e, &conflict) {
		code = conflict.Error()
		switch code {
		case "disabled", "recovering":
			status = 503
		case "queue_full":
			status = 429
		case "invalid_argument":
			status = 400
		case "forbidden":
			status = 403
		}
	} else if errors.Is(e, sql.ErrNoRows) {
		status = 404
		code = "not_found"
	} else {
		status = 503
	}
	writeError(w, status, code, "会话操作未完成："+code)
}
func (s *Server) submitRun(w http.ResponseWriter, r *http.Request) {
	if !s.runsEnabled() {
		writeError(w, 503, "disabled", "共享队列未启用")
		return
	}
	user, ok := s.userID(w, r)
	if !ok {
		return
	}
	var in struct {
		RunInput
		ID     string `json:"operationId"`
		Issued int64  `json:"issuedAt"`
		Epoch  *int64 `json:"historyEpoch"`
	}
	if decodeJSON(r.Body, 128<<10, &in) != nil || in.Epoch == nil || len(in.Message) > maxMessageBytes || len(in.Images) > maxImagesPerTurn || len(in.Files) > maxFilesPerTurn || len(in.Files)+len(in.Images) > maxAttachmentsTurn || strings.TrimSpace(in.Message) == "" && len(in.Images)+len(in.Files) == 0 || in.Mode != "" && in.Mode != "auto" && in.Mode != "plan" {
		runError(w, sessionrun.Conflict("invalid_argument"))
		return
	}
	k := s.runKey(user, in.SessionID)
	ctx := r.Context()
	cmd := sessionrun.Command{ID: in.ID, Issued: in.Issued, Epoch: *in.Epoch, Namespace: "client", Authority: s.runAuthority(r, user)}
	raw, e := json.Marshal(in.RunInput)
	if e != nil {
		runError(w, e)
		return
	}
	submission := sessionrun.Submission{Command: cmd, Payload: raw, Origin: "client", New: k.Session == ""}
	if receipt, err := s.cfg.SessionRuns.Replay(ctx, k, submission); err == nil {
		s.writeRunReceipt(w, r, user, 202, receipt)
		return
	} else if !errors.Is(err, sql.ErrNoRows) {
		runError(w, err)
		return
	}
	if in.SessionID != "" {
		if !safeIdentity.MatchString(in.SessionID) {
			runError(w, sql.ErrNoRows)
			return
		}
		if _, e := s.recentSession(ctx, user, k.Session, 1); e != nil {
			s.writeSessionLookupError(w, "submit", e)
			return
		}
	}
	var total int64
	check := func(uri, mime string) bool {
		id, ok := localmedia.ParseReference(uri)
		if !ok || s.cfg.Media == nil {
			return false
		}
		f, m, e := s.cfg.Media.Open(ctx, id)
		if e != nil {
			return false
		}
		defer f.Close()
		if m.URI != uri || mime != "" && mime != m.MIMEType {
			return false
		}
		total += m.Size
		return true
	}
	for _, v := range in.Images {
		if v.Data != "" || !check(v.URL, v.MIMEType) {
			runError(w, sessionrun.Conflict("invalid_argument"))
			return
		}
	}
	for _, v := range in.Files {
		if !check(v.URL, v.MIMEType) {
			runError(w, sessionrun.Conflict("invalid_argument"))
			return
		}
	}
	submission.MediaBytes = total
	reply, e := s.cfg.SessionRuns.Submit(ctx, k, submission)
	if e != nil {
		runError(w, e)
		return
	}
	k.Session = reply.Session
	if k.Session != "" {
		s.runChanged(k)
	}
	s.writeRunReceipt(w, r, user, 202, reply)
}
func (s *Server) operation(w http.ResponseWriter, r *http.Request) {
	user, ok := s.userID(w, r)
	if !ok {
		return
	}
	reply, e := s.cfg.SessionRuns.Lookup(r.Context(), s.runKey(user, ""), "client", r.PathValue("op"))
	if e != nil {
		runError(w, e)
		return
	}
	s.writeRunReceipt(w, r, user, 200, reply)
}

// A durable allocation is not a navigable ADK session. Always verify the
// actual row, including after a crash between allocation and Sessions.Create.
func (s *Server) writeRunReceipt(w http.ResponseWriter, r *http.Request, user string, status int, reply sessionrun.Receipt) {
	var ready bool
	if reply.Session != "" && reply.State != "deleted" {
		if err := s.cfg.SessionRuns.Reader.QueryRowContext(r.Context(), `SELECT EXISTS(SELECT 1 FROM sessions WHERE app_name=? AND user_id=? AND id=?)`, s.cfg.AppName, user, reply.Session).Scan(&ready); err != nil {
			runError(w, err)
			return
		}
		if !ready && (reply.State == "accepted" || reply.State == "queued" || reply.State == "claimed") {
			reply.State = "preparing"
		}
	}
	writeJSON(w, status, struct {
		sessionrun.Receipt
		Ready bool `json:"sessionReady"`
	}{reply, ready})
}
func (s *Server) runAction(w http.ResponseWriter, r *http.Request, action string) {
	user, ok := s.userID(w, r)
	if !ok {
		return
	}
	var wire struct {
		sessionrun.Command
		Epoch *int64 `json:"historyEpoch"`
	}
	if decodeJSON(r.Body, 128<<10, &wire) != nil || action != "cancel_operation" && wire.Epoch == nil {
		runError(w, sessionrun.Conflict("invalid_argument"))
		return
	}
	cmd := wire.Command
	if wire.Epoch != nil {
		cmd.Epoch = *wire.Epoch
	}
	if action == "stop" && cmd.Question != "" {
		action = "cancel_question"
	}
	if action != "" {
		cmd.Action = action
	} else if cmd.Action == "cancel_operation" {
		runError(w, sessionrun.Conflict("invalid_argument"))
		return
	}
	cmd.Operation = r.PathValue("op")
	cmd.Namespace = "client"
	cmd.Authority = s.runAuthority(r, user)
	k := s.runKey(user, r.PathValue("sessionID"))
	if action != "cancel_operation" && !safeIdentity.MatchString(k.Session) {
		runError(w, sql.ErrNoRows)
		return
	}
	if !s.runsEnabled() && cmd.Action != "remove" && cmd.Action != "stop" && cmd.Action != "resolve_review" && cmd.Action != "cancel_operation" {
		writeError(w, 503, "disabled", "共享队列已冻结")
		return
	}
	if cmd.Action == "convert_to_steer" || cmd.Action == "cancel_question" || cmd.Action == "steer" {
		s.controlRun(w, r, k, cmd)
		return
	}
	if action != "cancel_operation" {
		if _, e := s.recentSession(r.Context(), user, k.Session, 1); e != nil {
			if snap, err := s.cfg.SessionRuns.Snapshot(r.Context(), k); err != nil || snap.Revision == 0 {
				runError(w, sql.ErrNoRows)
				return
			}
		}
	}
	reply, e := s.cfg.SessionRuns.Act(r.Context(), k, cmd)
	if e != nil {
		runError(w, e)
		return
	}
	k.Session = reply.Session
	if k.Session != "" {
		s.runChanged(k)
	}
	writeJSON(w, 200, reply)
}
func (s *Server) runState(w http.ResponseWriter, r *http.Request) {
	user, ok := s.userID(w, r)
	if !ok {
		return
	}
	k := s.runKey(user, r.PathValue("sessionID"))
	ctx := r.Context()
	snap, e := s.cfg.SessionRuns.Snapshot(ctx, k)
	if e != nil {
		runError(w, e)
		return
	}
	if snap.Gate == "deleted" {
		runError(w, sql.ErrNoRows)
		return
	}
	stored, e := s.recentSession(ctx, user, k.Session, 1)
	if e != nil && snap.Revision == 0 {
		s.writeSessionLookupError(w, "run state", e)
		return
	}
	if e == nil {
		if side := extractSideChatInfo(stored); side != nil {
			snap.Parent = side.ParentSessionID
		}
	}
	for i, item := range snap.Queue {
		if item.Origin != "client" && AuthScopeFromContext(ctx) == ScopeRemoteClient {
			snap.Queue[i].Payload = nil
			continue
		}
		if item.Origin != "client" {
			var v sessionrun.ChannelInput
			_ = json.Unmarshal(item.Payload, &v)
			snap.Queue[i].Payload, _ = json.Marshal(map[string]string{"message": v.Message})
		}
	}
	if s.cfg.Questions != nil {
		if q := s.cfg.Questions.PendingForSession(user, k.Session); q != nil {
			snap.Question = q.RequestID
			snap.Gate = "waiting_for_user"
		}
	}
	callerAuth := s.runAuthority(r, user)
	if snap.Active != nil {
		snap.Active.CanSteer = s.runsEnabled() && snap.Active.CanSteerFrom(callerAuth)
	}
	snap.SetItemActions(callerAuth, s.runsEnabled())
	if s.runsEnabled() && snap.Gate != "mutating" {
		snap.Allowed = append(snap.Allowed, "enqueue")
		if len(snap.Queue) > 0 {
			if snap.Pause == "" {
				snap.Allowed = append(snap.Allowed, "pause")
			} else if snap.Gate == "ready" && snap.Queue[0].State == "queued" {
				snap.Allowed = append(snap.Allowed, "resume")
			}
		}
		if snap.Active != nil && snap.Active.CanStop {
			snap.Allowed = append(snap.Allowed, "stop")
		}
		if snap.Active != nil && snap.Active.CanSteer && snap.Question == "" {
			snap.Allowed = append(snap.Allowed, "steer")
		}
	}
	snap.Instance = s.instanceID
	authHash := sha256.Sum256([]byte(callerAuth))
	tag := fmt.Sprintf(`"%s:%d:%d:%s:%x"`, snap.Boot, snap.Epoch, snap.Revision, snap.Question, authHash[:4])
	w.Header().Set("ETag", tag)
	w.Header().Set("Cache-Control", "private, no-cache")
	if r.Header.Get("If-None-Match") == tag {
		w.WriteHeader(http.StatusNotModified)
		return
	}
	writeJSON(w, 200, snap)
}
func (s *Server) runMetadata(payload map[string]any, a sessionrun.Attempt) {
	if a.ID == "" || s.cfg.SessionRuns == nil {
		return
	}
	payload["runId"], payload["kind"], payload["historyEpoch"], payload["bootId"] = a.ID, a.Kind, a.Epoch, s.bootID
	if st, e := s.cfg.SessionRuns.Stream(context.Background(), a.Key, a.ID); e == nil {
		payload["revision"] = st.Revision
		if st.Phase == "terminal" {
			payload["status"] = st.Outcome
		}
	}
}
func (s *Server) runChanged(k sessionrun.Key) {
	if !s.runsEnabled() || s.cfg.Events == nil {
		return
	}
	// Read only invalidation metadata; never materialize queued bodies or
	// project the latest ADK event to publish an invalidation.
	var revision, epoch, depth int64
	var active, kind, parent string
	err := s.cfg.SessionRuns.Reader.QueryRow(`SELECT s.revision,s.epoch,s.active,coalesce(a.kind,''),coalesce(json_extract(h.state,'$.side_chat.parentSessionId'),''),
 (SELECT count(*) FROM tuka_run_items i WHERE i.app=s.app AND i.user=s.user AND i.sid=s.sid AND i.state IN ('queued','editing','blocked','needs_review','converting'))
 FROM tuka_run_sessions s LEFT JOIN tuka_run_attempts a ON a.run=s.active LEFT JOIN sessions h ON h.app_name=s.app AND h.user_id=s.user AND h.id=s.sid WHERE s.app=? AND s.user=? AND s.sid=?`, k.App, k.User, k.Session).Scan(&revision, &epoch, &active, &kind, &parent, &depth)
	if err != nil {
		return
	}
	payload := map[string]any{"sessionId": k.Session, "revision": revision, "historyEpoch": epoch, "queueDepth": depth, "bootId": s.bootID}
	if active != "" {
		payload["runId"] = active
		payload["kind"] = kind
	}
	if parent != "" {
		payload["parentSessionId"] = parent
	}
	s.cfg.Events.PublishForUser(k.User, "session_run_changed", payload)
}
func (s *Server) finishAttempt(a sessionrun.Attempt, status, code string) bool {
	if v, ok := s.reservations.LoadAndDelete(a.ID); ok {
		v.(func(bool))(status == "deferred")
	}
	s.cfg.SessionRuns.Handles.Delete(a.ID)
	if err := s.cfg.SessionRuns.Finish(context.Background(), a, status, code); err != nil {
		s.cfg.Logger.Error("settle session run", "error", err)
		return false
	}
	s.runs.markSettled(a.ID)
	s.runChanged(a.Key)
	if a.Item.Origin != "" && a.Item.Origin != "client" && (a.Kind == "message" || a.Kind == "schedule") && status != "deferred" && s.cfg.Events != nil {
		payload := map[string]any{"sessionId": a.Session, "source": a.Item.Origin, "status": status}
		s.runMetadata(payload, a)
		s.cfg.Events.PublishForUser(a.User, "run_finished", payload)
	}
	if status != "deferred" {
		s.cfg.SessionRuns.Notify()
	}
	return true
}

// Called only after acquisition of the process-wide runner lock.
func (s *Server) StartSessionRuns(parent context.Context) (func(), error) {
	c := s.cfg.SessionRuns
	if c == nil {
		return func() {}, nil
	}
	if e := c.Recover(parent); e != nil {
		return nil, e
	}
	if !s.runsEnabled() {
		return func() {}, nil
	}
	ctx, cancel := context.WithCancel(parent)
	var workers sync.WaitGroup
	workers.Go(func() {
		tick := time.NewTicker(5 * time.Second)
		var retry <-chan time.Time
		var limitedUntil time.Time
		c.Notify()
		defer tick.Stop()
		for {
			select {
			case <-ctx.Done():
				return
			case <-tick.C:
				keys, e := c.Expire(ctx)
				if e != nil {
					s.cfg.Logger.Warn("expire queue edits", "error", e)
				}
				for _, k := range keys {
					s.runChanged(k)
				}
			case k := <-c.Changes:
				s.runChanged(k)
				continue
			case <-c.Wake:
			case <-retry:
				retry = nil
			}
			if c.Frozen.Load() || time.Now().Before(limitedUntil) {
				continue
			}
			keys, e := c.Ready(ctx)
			if e != nil {
				continue
			}
			for _, k := range keys {
				if ctx.Err() != nil {
					return
				}
				if s.sessionRunning(k.User, k.Session) {
					continue
				}
				if blocked, e := s.cfg.Questions.Blocked(ctx, k.User, k.Session); e != nil || blocked {
					continue
				}
				now := time.Now()
				release, wait, ok := s.admit.tryAcquire(now)
				if !ok {
					if len(s.admit.slots) < cap(s.admit.slots) {
						limitedUntil = now.Add(wait)
					}
					retry = time.After(wait)
					break
				}
				a, e := c.Claim(ctx, k, "message")
				if e != nil {
					release()
					s.admit.refund(now)
					continue
				}
				s.reservations.Store(a.ID, func(refund bool) {
					release()
					if refund {
						s.admit.refund(now)
					}
				})
				workers.Go(func() { s.executeItem(ctx, a) })
			}
		}
	})
	return func() { c.Frozen.Store(true); cancel(); workers.Wait() }, nil
}
func (s *Server) executeItem(ctx context.Context, a sessionrun.Attempt) {
	if a.Item.Origin != "client" && s.cfg.ExecuteChannel != nil {
		var in sessionrun.ChannelInput
		if a.Item.Origin != "schedule" && json.Unmarshal(a.Item.Payload, &in) == nil {
			for _, img := range in.Images {
				if img.File == nil || s.cfg.Media == nil {
					s.finishAttempt(a, "error", "media_missing")
					return
				}
				id, ok := localmedia.ParseReference(img.File.FileURI)
				if !ok {
					s.finishAttempt(a, "error", "media_missing")
					return
				}
				if file, _, err := s.cfg.Media.Open(ctx, id); err == nil {
					file.Close()
				} else {
					s.finishAttempt(a, "error", "media_missing")
					return
				}
			}
		}
		ctx, cancel := context.WithCancel(sessionrun.WithInput(WithAuthScope(ctx, ScopeRemoteClient), a))
		defer cancel()
		s.cfg.SessionRuns.Handles.Store(a.ID, cancel)
		if e := s.cfg.SessionRuns.Start(ctx, a); e != nil {
			s.finishAttempt(a, "cancelled", "")
			return
		}
		s.runChanged(a.Key)
		err := s.cfg.ExecuteChannel(ctx, a)
		outcome, code := "completed", ""
		if errors.Is(err, context.Canceled) || ctx.Err() != nil {
			outcome = "cancelled"
		} else if err == sessionrun.Conflict("session_busy") {
			outcome = "deferred"
		} else if err != nil {
			outcome = "error"
			code = "channel_failed"
			var ce sessionrun.Conflict
			if errors.As(err, &ce) {
				code = ce.Error()
			}
		} else if blocked, _ := s.cfg.Questions.Blocked(ctx, a.User, a.Session); blocked {
			outcome = "waiting_for_user"
		}
		s.finishAttempt(a, outcome, code)
		return
	}
	var input RunInput
	if a.Item.Origin != "client" || json.Unmarshal(a.Item.Payload, &input) != nil {
		s.finishAttempt(a, "error", "origin_unavailable")
		return
	}
	for _, v := range input.Images {
		if !s.readableMedia(ctx, v.URL) {
			s.finishAttempt(a, "error", "media_missing")
			return
		}
	}
	for _, v := range input.Files {
		if !s.readableMedia(ctx, v.URL) {
			s.finishAttempt(a, "error", "media_missing")
			return
		}
	}
	mcp := false
	switch a.Item.Authority {
	case "local", "local:mcp":
		ctx = WithAuthScope(ctx, ScopeLocalAdmin)
		mcp = a.Item.Authority == "local:mcp" && s.cfg.MCP != nil && !s.cfg.Headless && a.User == s.cfg.DefaultUserID
	default:
		ref, ok := strings.CutPrefix(a.Item.Authority, "remote:")
		if !ok || ref == "" {
			s.finishAttempt(a, "error", "lease_expired")
			return
		}
		s.paired.mu.Lock()
		var l asyncLease
		for _, v := range s.paired.leases {
			if v.ref == ref {
				l = v
				break
			}
		}
		s.paired.mu.Unlock()
		if l.done == nil {
			s.finishAttempt(a, "error", "lease_expired")
			return
		}
		ctx = context.WithValue(WithAuthScope(ctx, ScopeRemoteClient), leaseKey{}, l)
	}
	if a.Item.New {
		if _, e := s.recentSession(ctx, a.User, a.Session, 1); e == nil {
			a.Item.New = false
			input.SessionID = a.Session
		}
	}
	s.executeTurn(ctx, a.User, input, mcp, &a, nil)
}

func (s *Server) controlRun(w http.ResponseWriter, r *http.Request, k sessionrun.Key, cmd sessionrun.Command) {
	c := s.cfg.SessionRuns
	rec, text, first, e := c.Reserve(r.Context(), k, cmd)
	if e != nil {
		runError(w, e)
		return
	}
	if !first {
		if rec.State != "steered" && rec.State != "cancelled" {
			runError(w, sessionrun.Conflict(rec.State))
			return
		}
		writeJSON(w, 200, rec)
		return
	}
	result := "stale_run"
	var msg hitl.SteerMessage
	if cmd.Action == "cancel_question" {
		ok, err := s.cfg.Questions.CancelQuestion(r.Context(), k.User, k.Session, cmd.Question)
		if err != nil {
			result = "needs_review"
		} else if ok {
			result = "cancelled"
			s.wakeQuestions()
		}
	} else if s.cfg.Steer != nil {
		var notify func()
		var interrupt context.CancelCauseFunc
		s.runs.mu.Lock()
		run := s.runs.runs[k.User+"\x00"+k.Session]
		if run != nil && run.id == cmd.Target && !run.steerClosed && !run.disallowSteer {
			msg, notify, e = s.cfg.Steer.EnqueueDeferred(k.User, k.Session, text)
			if e == nil {
				result = "steered"
				interrupt = run.turnCancel
			} else {
				result = "invalid_argument"
			}
		}
		s.runs.mu.Unlock()
		if notify != nil {
			notify()
		}
		if interrupt != nil {
			interrupt(hitl.ErrSteerInterrupted)
		}
	}
	if err := c.Resolve(context.Background(), k, cmd, rec, result); err != nil {
		runError(w, err)
		return
	}
	s.runChanged(k)
	if result != "steered" && result != "cancelled" {
		runError(w, sessionrun.Conflict(result))
		return
	}
	rec.State = result
	if cmd.Action == "steer" {
		writeJSON(w, 202, map[string]any{"steer": msg, "receipt": rec})
		return
	}
	writeJSON(w, 200, rec)
}

func (s *Server) readableMedia(ctx context.Context, uri string) bool {
	if s.cfg.Media == nil {
		return false
	}
	f, obj, e := s.cfg.Media.Open(ctx, uri)
	if e != nil {
		return false
	}
	defer f.Close()
	return obj.URI == uri
}
