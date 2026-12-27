package sessionrun

import (
	"context"
	"crypto/sha256"
	"database/sql"
	"encoding/json"
	"fmt"
	"time"

	"google.golang.org/genai"
)

// ChannelInput contains only stable routing references, never an SDK event,
// account credentials, inline media, or a transient reply token.
type ChannelInput struct {
	Message                                         string `json:"message"`
	Account, Peer, Chat, ChatType, Thread, SourceID string
	WorkspaceFile, FileDigest                       string
	Images                                          []ChannelImage
}
type ChannelImage struct {
	File          *genai.FileData
	Width, Height int
}

func (c *Controller) Seen(ctx context.Context, k Key, origin, account, id string) (bool, error) {
	_, e := c.Lookup(ctx, k, origin+":"+account, fmt.Sprintf("%x", sha256.Sum256([]byte(id))))
	if e == sql.ErrNoRows {
		return false, nil
	}
	return e == nil, e
}
func (c *Controller) EnqueueChannel(ctx context.Context, k Key, origin string, in ChannelInput) error {
	if in.SourceID == "" || in.Account == "" || k.Session == "" {
		return Conflict("invalid_argument")
	}
	snap, e := c.Snapshot(ctx, k)
	if e != nil {
		return e
	}
	raw, e := json.Marshal(in)
	if e != nil {
		return e
	}
	ns := origin + ":" + in.Account
	cmd := Command{ID: fmt.Sprintf("%x", sha256.Sum256([]byte(in.SourceID))), Issued: time.Now().UnixMilli(), Epoch: snap.Epoch, Namespace: ns, Authority: in.route(origin)}
	_, e = c.Submit(ctx, k, Submission{Command: cmd, Payload: raw, Origin: origin})
	if e == nil {
		select {
		case c.Changes <- k:
		default:
		}
	}
	if e == Conflict("idempotency_conflict") {
		return nil
	}
	return e
}
func Current(ctx context.Context) (Attempt, bool) {
	f, ok := ctx.Value(fenceKey{}).(*fence)
	if !ok {
		return Attempt{}, false
	}
	return f.a, true
}

// TakeCommand reserves the inbound ID before executing a command. A repeated
// /stop must not apply to the next turn, even if delivery of its reply failed.
func (c *Controller) TakeCommand(ctx context.Context, k Key, origin, account, id string) (bool, error) {
	if id == "" {
		return false, Conflict("invalid_argument")
	}
	res, e := c.DB.ExecContext(ctx, `INSERT OR IGNORE INTO tuka_run_operations VALUES(?,?,?,?,?,'','','','command',?)`, k.App, k.User, origin+":"+account, fmt.Sprintf("%x", sha256.Sum256([]byte(id))), "command", time.Now().UnixMilli())
	if e != nil {
		return false, e
	}
	n, e := res.RowsAffected()
	return n == 1, e
}
func (in ChannelInput) route(origin string) string {
	b, _ := json.Marshal([]string{origin, in.Account, in.Peer, in.Chat, in.Thread})
	return fmt.Sprintf("%x", sha256.Sum256(b))
}

// StopChannel compares the immutable original route, including the sender in a
// group thread. A session may be shared across multiple channels or devices.
func (c *Controller) StopChannel(ctx context.Context, k Key, origin string, in ChannelInput) (bool, error) {
	s, e := c.Snapshot(ctx, k)
	if e != nil || s.Active == nil || s.Active.Item.Origin != origin {
		return false, e
	}
	var route string
	if e = c.Reader.QueryRowContext(ctx, `SELECT authority FROM tuka_run_items WHERE item=? AND app=? AND user=? AND sid=?`, s.Active.Item.ID, k.App, k.User, k.Session).Scan(&route); e != nil {
		return false, e
	}
	if route != in.route(origin) {
		return false, nil
	}
	_, e = c.Act(ctx, k, Command{Namespace: origin + ":" + in.Account, ID: "stop:" + s.Active.ID, Issued: time.Now().UnixMilli(), Action: "stop", Target: s.Active.ID, Epoch: s.Epoch})
	if e == Stale {
		return false, nil
	}
	if e == Conflict("idempotency_conflict") {
		return true, nil
	}
	return e == nil, e
}

// An empty channel placeholder can already own a durable message even before
// the ADK event exists. Never redirect a later /new back to that placeholder.
func (c *Controller) ReusablePlaceholder(ctx context.Context, k Key) bool {
	if c == nil {
		return true
	}
	s, err := c.Snapshot(ctx, k)
	return err == nil && s.Active == nil && len(s.Queue) == 0 && s.Gate == "ready"
}
