package sessionrun

import (
	"context"
	"database/sql"
	"encoding/json"
	"strings"
	"time"

	"github.com/google/uuid"
)

func change(tx *sql.Tx, k Key, s Snapshot, cmd Command, r *Receipt) error {
	if cmd.Action == "cancel_operation" && s.Active != nil && s.Active.Item.ID == cmd.Item {
		cmd.Action = "stop"
		cmd.Target = s.Active.ID
	}
	var e error
	switch cmd.Action {
	case "stop":
		if s.Active != nil && s.Active.ID == cmd.Target && s.Active.Phase == "stopping" {
			r.Run = cmd.Target
			r.State = "stopping"
			return nil
		}
		if s.Active == nil || s.Active.ID != cmd.Target {
			return Stale
		}
		r.Run = cmd.Target
		r.State = "stopping"
		_, e = tx.Exec(`UPDATE tuka_run_attempts SET phase='stopping' WHERE run=?`, cmd.Target)
		if e != nil {
			return e
		}
		_, e = tx.Exec(`UPDATE tuka_run_sessions SET pause='stopped',priority='' WHERE app=? AND user=? AND sid=?`, k.App, k.User, k.Session)
	case "pause", "resume":
		if cmd.Revision != s.Revision {
			return Conflict("stale_revision")
		}
		reason := "manual"
		if cmd.Action == "resume" {
			if s.Gate != "ready" || len(s.Queue) > 0 && s.Queue[0].State != "queued" {
				return Conflict("review_required")
			}
			reason = ""
		}
		_, e = tx.Exec(`UPDATE tuka_run_sessions SET pause=?,priority='' WHERE app=? AND user=? AND sid=?`, reason, k.App, k.User, k.Session)
	default:
		var item Item
		for _, i := range s.Queue {
			if i.ID == cmd.Item {
				item = i
				break
			}
		}
		if item.ID == "" {
			if cmd.Action == "cancel_operation" {
				r.State = "already_terminal"
				return nil
			}
			return Conflict("item_claimed")
		}
		if cmd.Action != "cancel_operation" && cmd.Version != item.Version {
			return Conflict("stale_revision")
		}
		if item.State == "converting" {
			return Conflict("item_claimed")
		}
		if item.State == "editing" && cmd.Action != "save_edit" && cmd.Action != "abort_edit" {
			return Conflict("item_claimed")
		}
		if item.State == "needs_review" && cmd.Action != "resolve_review" {
			return Conflict("review_required")
		}
		var editor string
		var expiry int64
		switch cmd.Action {
		case "remove", "cancel_operation", "resolve_review":
			if cmd.Action == "resolve_review" {
				if item.State != "needs_review" {
					return Conflict("invalid_argument")
				}
				_, e = tx.Exec(`UPDATE tuka_run_sessions SET gate='ready' WHERE app=? AND user=? AND sid=? AND gate='needs_review' AND NOT EXISTS(SELECT 1 FROM tuka_run_items WHERE app=? AND user=? AND sid=? AND state='needs_review' AND item!=?)`, k.App, k.User, k.Session, k.App, k.User, k.Session, item.ID)
				if e != nil {
					return e
				}
			}
			item.State = "cancelled"
			item.Payload = nil
		case "begin_edit", "save_edit", "abort_edit":
			if item.Origin != "client" || item.Authority != cmd.Authority {
				return Conflict("forbidden")
			}
			if cmd.Action == "begin_edit" {
				editor = cmd.ID
				expiry = time.Now().Add(15 * time.Minute).UnixMilli()
				item.State = "editing"
			} else {
				if item.State != "editing" {
					return Conflict("item_claimed")
				}
				var valid bool
				if e = tx.QueryRow(`SELECT editor=? AND expiry>? FROM tuka_run_items WHERE item=?`, cmd.EditID, time.Now().UnixMilli(), item.ID).Scan(&valid); e != nil {
					return e
				}
				if !valid {
					return Conflict("stale_revision")
				}
				if cmd.Action == "save_edit" {
					if strings.TrimSpace(cmd.Message) == "" || len(cmd.Message) > 65536 {
						return Conflict("invalid_argument")
					}
					var obj map[string]json.RawMessage
					if e = json.Unmarshal(item.Payload, &obj); e != nil {
						return e
					}
					obj["message"], _ = json.Marshal(cmd.Message)
					item.Payload, e = json.Marshal(obj)
					if e != nil {
						return e
					}
					item.Error = ""
				}
				item.State = "queued"
				if item.Error != "" {
					item.State = "blocked"
				}
			}
		case "retry_previous_model":
			if item.Origin != "client" || item.Authority != cmd.Authority {
				return Conflict("forbidden")
			}
			if item.State != "blocked" || item.Error != "model_switch_context_exceeded" {
				return Conflict("invalid_argument")
			}
			var obj map[string]json.RawMessage
			if e = json.Unmarshal(item.Payload, &obj); e != nil {
				return e
			}
			delete(obj, "chatModel")
			item.Payload, e = json.Marshal(obj)
			if e != nil {
				return e
			}
			item.State = "queued"
			item.Error = ""
		case "retry_blocked", "take_over":
			if item.State != "blocked" {
				return Conflict("invalid_argument")
			}
			if item.Error == "lease_expired" || cmd.Action == "take_over" {
				// Never replace a remote ceiling with local authority. A fresh
				// remote lease will be checked again just before execution.
				if cmd.Action != "take_over" || item.Error != "lease_expired" ||
					!item.canTakeOver(cmd.Authority) {
					return Conflict("forbidden")
				}
				item.Authority = cmd.Authority
			}
			item.State = "queued"
			item.Error = ""
		case "send_now":
			if cmd.Revision != s.Revision || s.Active != nil || s.Gate != "ready" || s.Priority != "" {
				return Conflict("session_busy")
			}
			for _, i := range s.Queue {
				if i.State != "queued" {
					return Conflict("item_claimed")
				}
				if i.ID == item.ID {
					break
				}
			}
			_, e = tx.Exec(`UPDATE tuka_run_sessions SET priority=? WHERE app=? AND user=? AND sid=?`, item.ID, k.App, k.User, k.Session)
			return e
		default:
			return Conflict("invalid_argument")
		}
		if s.Priority == item.ID {
			_, e = tx.Exec(`UPDATE tuka_run_sessions SET priority='' WHERE app=? AND user=? AND sid=?`, k.App, k.User, k.Session)
			if e != nil {
				return e
			}
		}
		_, e = tx.Exec(`UPDATE tuka_run_items SET state=?,payload=?,error=?,authority=?,version=version+1,editor=?,expiry=? WHERE item=?`, item.State, []byte(item.Payload), item.Error, item.Authority, editor, expiry, item.ID)
	}
	return e
}
func (c *Controller) Ready(ctx context.Context) ([]Key, error) {
	rows, e := c.Reader.QueryContext(ctx, `SELECT app,user,sid FROM tuka_run_sessions s WHERE gate='ready' AND eligible<=? AND active='' AND (pause='' OR priority!='') AND (SELECT state FROM tuka_run_items i WHERE i.app=s.app AND i.user=s.user AND i.sid=s.sid AND `+pending+` ORDER BY position LIMIT 1)='queued' ORDER BY served,updated,sid`, time.Now().UnixMilli())
	if e != nil {
		return nil, e
	}
	defer rows.Close()
	var keys []Key
	for rows.Next() {
		var k Key
		if e = rows.Scan(&k.App, &k.User, &k.Session); e != nil {
			return nil, e
		}
		keys = append(keys, k)
	}
	return keys, rows.Err()
}

// Claim also admits immediate-only legacy and maintenance turns without a FIFO item.
func (c *Controller) Claim(ctx context.Context, k Key, kind string, expected ...Command) (Attempt, error) {
	a := Attempt{Key: k, ID: uuid.NewString(), Kind: kind, Phase: "admitting"}
	tx, e := c.DB.BeginTx(ctx, nil)
	if e != nil {
		return a, e
	}
	defer tx.Rollback()
	if _, e = tx.Exec(`INSERT OR IGNORE INTO tuka_run_sessions(app,user,sid) VALUES(?,?,?)`, k.App, k.User, k.Session); e != nil {
		return a, e
	}
	s, e := c.read(tx, k)
	if e != nil {
		return a, e
	}
	if c.Frozen.Load() {
		return a, Conflict("recovering")
	}
	if len(expected) > 0 && expected[0].ID != "" && (expected[0].Epoch != s.Epoch || expected[0].Revision != s.Revision) {
		return a, Conflict("stale_revision")
	}
	a.Epoch = s.Epoch
	if s.Active != nil || s.Gate != "ready" && !(kind == "resume" && s.Gate == "waiting_for_user") {
		return a, Conflict("session_busy")
	}
	if kind == "resume" {
		e = tx.QueryRow(`SELECT item,event FROM tuka_run_items WHERE app=? AND user=? AND sid=? AND state='waiting_for_user' ORDER BY position DESC LIMIT 1`, k.App, k.User, k.Session).Scan(&a.Item.ID, &a.Item.Event)
		if e != nil && e != sql.ErrNoRows {
			return a, e
		}
	}
	if kind == "message" {
		if len(s.Queue) == 0 || s.Pause != "" && s.Priority == "" {
			return a, Conflict("session_busy")
		}
		for _, item := range s.Queue {
			if item.State != "queued" {
				return a, Conflict("session_busy")
			}
			if s.Priority == "" || s.Priority == item.ID {
				a.Item = item
				if item.Origin == "schedule" {
					a.Kind = "schedule"
				}
				break
			}
		}
		if a.Item.ID == "" {
			return a, Conflict("item_claimed")
		}
		if _, e = tx.Exec(`UPDATE tuka_run_items SET state='claimed',version=version+1 WHERE item=?`, a.Item.ID); e != nil {
			return a, e
		}
		if _, e = tx.Exec(`UPDATE tuka_run_operations SET run=? WHERE item=? AND result='accepted'`, a.ID, a.Item.ID); e != nil {
			return a, e
		}
	} else if len(s.Queue) > 0 && kind != "resume" && !(kind == "manual_compaction" && s.Pause != "") {
		return a, Conflict("session_busy")
	}
	_, e = tx.Exec(`INSERT INTO tuka_run_attempts(app,user,sid,run,item,epoch,kind,phase,boot,started) VALUES(?,?,?,?,?,?,?,?,?,?)`, k.App, k.User, k.Session, a.ID, a.Item.ID, a.Epoch, a.Kind, a.Phase, c.Boot, time.Now().UnixMilli())
	if e != nil {
		return a, e
	}
	_, e = tx.Exec(`UPDATE tuka_run_sessions SET active=?,served=(SELECT coalesce(max(served),0)+1 FROM tuka_run_sessions),eligible=0,priority=CASE WHEN priority=? THEN '' ELSE priority END WHERE app=? AND user=? AND sid=?`, a.ID, a.Item.ID, k.App, k.User, k.Session)
	if e != nil {
		return a, e
	}
	if e = touch(tx, k); e != nil {
		return a, e
	}
	if e = tx.Commit(); e != nil {
		return a, e
	}
	a.ClaimedAt = time.Now()
	if a.Item.QueuedAt > 0 {
		duration(ctx, "queue_wait", a.ClaimedAt.Sub(time.UnixMilli(a.Item.QueuedAt)))
		if s.LastFinish >= a.Item.QueuedAt {
			duration(ctx, "finish_to_claim", a.ClaimedAt.Sub(time.UnixMilli(s.LastFinish)))
		}
	}
	return a, nil
}
func (c *Controller) Start(ctx context.Context, a Attempt) error {
	tx, e := c.DB.BeginTx(ctx, nil)
	if e != nil {
		return e
	}
	defer tx.Rollback()
	res, e := tx.Exec(`UPDATE tuka_run_attempts SET phase='running' WHERE run=? AND epoch=? AND boot=? AND phase='admitting' AND EXISTS(SELECT 1 FROM tuka_run_sessions WHERE active=? AND epoch=? AND gate NOT IN ('mutating','deleted'))`, a.ID, a.Epoch, c.Boot, a.ID, a.Epoch)
	if e != nil {
		return e
	}
	if n, _ := res.RowsAffected(); n != 1 {
		return Stale
	}
	if e = touch(tx, a.Key); e != nil {
		return e
	}
	if e = tx.Commit(); e == nil && !a.ClaimedAt.IsZero() {
		duration(ctx, "claim_to_start", time.Since(a.ClaimedAt))
	}
	return e
}
func (c *Controller) Finish(ctx context.Context, a Attempt, outcome, code string) error {
	tx, e := c.DB.BeginTx(ctx, nil)
	if e != nil {
		return e
	}
	defer tx.Rollback()
	var phase, event string
	e = tx.QueryRow(`SELECT phase,event FROM tuka_run_attempts WHERE run=? AND epoch=? AND boot=? AND phase!='terminal'`, a.ID, a.Epoch, c.Boot).Scan(&phase, &event)
	if e == sql.ErrNoRows {
		count(ctx, "stale_finish", 1)
		return Stale
	}
	if e != nil {
		return e
	}
	if a.Kind == "resume" {
		event = a.Item.Event
	}
	unknown, e := tx.Exec(`UPDATE tuka_run_deliveries SET state='delivery_unknown' WHERE run=? AND state='sending'`, a.ID)
	if e != nil {
		return e
	}
	if phase == "stopping" {
		outcome = "cancelled"
	}
	state := outcome
	pause := ""
	gate := "ready"
	if outcome == "waiting_for_user" {
		gate = outcome
	}
	if outcome == "cancelled" && phase != "stopping" {
		pause = "stopped"
	}
	if outcome == "error" {
		pause = "error"
		state = "failed"
		if event == "" && a.Item.ID != "" {
			switch {
			case a.Item.Origin == "schedule" && code == "schedule_failed":
				// The scheduler already settled the occurrence.
				pause = ""
			case phase != "running" || PrecommitRejection(code):
				state = "blocked"
			default:
				outcome = "needs_review"
			}
		}
	}
	if outcome == "deferred" {
		state = "queued"
		if event != "" {
			state = "needs_review"
			outcome = state
		}
	}
	if a.Item.ID != "" && outcome == "completed" && event == "" {
		state = "needs_review"
		outcome = state
	}
	if outcome == "needs_review" {
		state = outcome
		gate = outcome
		pause = outcome
	}
	if a.Item.ID != "" {
		_, e = tx.Exec(`UPDATE tuka_run_items SET state=?,error=?,previous_model=?,version=version+1,payload=CASE WHEN ? IN ('queued','blocked','needs_review') AND event='' THEN payload ELSE NULL END WHERE item=?`, state, code, a.PreviousModel, state, a.Item.ID)
		if e != nil {
			return e
		}
	}
	_, e = tx.Exec(`UPDATE tuka_run_attempts SET phase='terminal',outcome=?,error=?,finished=? WHERE run=?`, outcome, code, time.Now().UnixMilli(), a.ID)
	if e != nil {
		return e
	}
	var eligible int64
	if outcome == "deferred" {
		eligible = time.Now().Add(2 * time.Second).UnixMilli()
	}
	now := time.Now().UnixMilli()
	res, e := tx.Exec(`UPDATE tuka_run_sessions SET active='',last_finish=CASE WHEN last_finish>=? THEN last_finish+1 ELSE ? END,eligible=?,gate=CASE WHEN gate='mutating' THEN gate ELSE ? END,pause=CASE WHEN ?='' THEN pause ELSE ? END WHERE app=? AND user=? AND sid=? AND active=? AND epoch=?`, now, now, eligible, gate, pause, pause, a.App, a.User, a.Session, a.ID, a.Epoch)
	if e != nil {
		return e
	}
	if n, _ := res.RowsAffected(); n != 1 {
		return Stale
	}
	if e = touch(tx, a.Key); e != nil {
		return e
	}
	if e = tx.Commit(); e != nil {
		return e
	}
	if outcome == "needs_review" {
		count(ctx, "needs_review", 1)
	}
	n, _ := unknown.RowsAffected()
	count(ctx, "delivery_unknown", n)
	return nil
}

// PrecommitRejection identifies explicit refusals. Finish still checks durable
// input evidence before permitting any retry.
func PrecommitRejection(code string) bool {
	switch code {
	case "model_switch_context_exceeded", "forbidden", "origin_unavailable", "media_missing",
		"reply_unavailable", "invalid_argument", "unsupported_capability", "model_unavailable",
		"no_models_configured", "model_locked", "project_locked", "rate_limited", "upstream_error", "timeout":
		return true
	}
	return false
}
