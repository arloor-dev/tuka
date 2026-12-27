package sessionrun

import (
	"context"
	"crypto/sha256"
	"database/sql"
	"encoding/json"
	"fmt"
	"strings"
	"time"
)

// Reserve an operation before crossing an in-memory or external boundary. A
// duplicate seeing pending must reconcile, never repeat the side effect.
func (c *Controller) Reserve(ctx context.Context, k Key, cmd Command) (Receipt, string, bool, error) {
	var zero Receipt
	age := time.Since(time.UnixMilli(cmd.Issued))
	if cmd.ID == "" || len(cmd.ID) > 128 || age > 7*24*time.Hour || age < -5*time.Minute || cmd.Namespace == "" || k.Session == "" {
		return zero, "", false, Conflict("invalid_argument")
	}
	raw, err := json.Marshal(cmd)
	if err != nil {
		return zero, "", false, err
	}
	digest := fmt.Sprintf("%s:%x", cmd.Action, sha256.Sum256(append([]byte(k.Session+"\x00"), raw...)))
	tx, err := c.DB.BeginTx(ctx, nil)
	if err != nil {
		return zero, "", false, err
	}
	defer tx.Rollback()
	r, old, err := receipt(tx, k, cmd.Namespace, cmd.ID)
	if err == nil {
		if old != digest {
			return zero, "", false, Conflict("idempotency_conflict")
		}
		return r, "", false, nil
	}
	if err != sql.ErrNoRows {
		return zero, "", false, err
	}
	s, err := c.read(tx, k)
	if err != nil {
		return zero, "", false, err
	}
	if s.Epoch != cmd.Epoch || s.Gate == "mutating" || s.Gate == "deleted" {
		return zero, "", false, Conflict("history_changed")
	}
	r = Receipt{Session: k.Session, ID: cmd.ID, Run: cmd.Target, State: "pending", Revision: s.Revision}
	text := cmd.Message
	switch cmd.Action {
	case "steer", "convert_to_steer":
		if s.Active == nil || cmd.Target != s.Active.ID || !s.Active.CanSteer {
			return zero, "", false, Stale
		}
		if s.Active.Item.ID != "" {
			var authority string
			if err = tx.QueryRow(`SELECT authority FROM tuka_run_items WHERE item=?`, s.Active.Item.ID).Scan(&authority); err != nil {
				return zero, "", false, err
			}
			if cmd.Authority != authority {
				return zero, "", false, Conflict("forbidden")
			}
		} else if strings.HasPrefix(cmd.Authority, "remote:") {
			return zero, "", false, Conflict("forbidden")
		}
		if cmd.Action == "convert_to_steer" {
			for _, item := range s.Queue {
				if item.ID != cmd.Item {
					continue
				}
				if item.State != "queued" || item.Version != cmd.Version {
					return zero, "", false, Conflict("item_claimed")
				}
				if item.Origin != "client" || item.Authority != cmd.Authority {
					return zero, "", false, Conflict("forbidden")
				}
				var input struct {
					Message, Mode string
					Images, Files []json.RawMessage
				}
				if json.Unmarshal(item.Payload, &input) != nil || len(input.Images)+len(input.Files) != 0 || input.Mode == "plan" {
					return zero, "", false, Conflict("invalid_argument")
				}
				text = input.Message
				r.Item = item.ID
			}
			if r.Item == "" {
				return zero, "", false, Conflict("item_claimed")
			}
			if _, err = tx.Exec(`UPDATE tuka_run_items SET state='converting',version=version+1 WHERE item=?`, r.Item); err != nil {
				return zero, "", false, err
			}
			if err = touch(tx, k); err != nil {
				return zero, "", false, err
			}
			r.Revision++
		}
		words := strings.Fields(text)
		if len(words) == 0 || len(text) > 65536 || words[0] == "/plan" || words[0] == "/approve" || words[0] == "/keep" {
			return zero, "", false, Conflict("invalid_argument")
		}
	case "cancel_question":
		if cmd.Question == "" {
			return zero, "", false, Conflict("invalid_argument")
		}
	case "rollback", "manual_compaction", "delete":
		if cmd.Revision != s.Revision {
			return zero, "", false, Conflict("stale_revision")
		}
	default:
		return zero, "", false, Conflict("invalid_argument")
	}
	if err = record(tx, k, cmd, digest, r); err != nil {
		return zero, "", false, err
	}
	return r, text, true, tx.Commit()
}

func (c *Controller) Resolve(ctx context.Context, k Key, cmd Command, r Receipt, result string) error {
	tx, e := c.DB.BeginTx(ctx, nil)
	if e != nil {
		return e
	}
	defer tx.Rollback()
	res, e := tx.Exec(`UPDATE tuka_run_operations SET result=?,run=? WHERE app=? AND user=? AND namespace=? AND op=? AND sid=? AND result='pending'`, result, r.Run, k.App, k.User, cmd.Namespace, cmd.ID, k.Session)
	if e != nil {
		return e
	}
	if n, _ := res.RowsAffected(); n != 1 {
		return Stale
	}
	if r.Item != "" && cmd.Action == "convert_to_steer" {
		state := "queued"
		if result == "steered" {
			state = "steered"
		}
		res, e = tx.Exec(`UPDATE tuka_run_items SET state=?,version=version+1,payload=CASE WHEN ?='steered' THEN NULL ELSE payload END WHERE item=? AND state='converting'`, state, state, r.Item)
		if e != nil {
			return e
		}
		if n, _ := res.RowsAffected(); n != 1 {
			return Stale
		}
		if e = touch(tx, k); e != nil {
			return e
		}
	}
	if e = tx.Commit(); e == nil {
		c.Notify()
	}
	return e
}
