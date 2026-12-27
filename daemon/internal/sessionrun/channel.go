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

type ChannelEnqueueResult struct {
	SessionID         string
	QueueDepth        int
	Running, Paused   bool
	PauseReason, Gate string
	Deduplicated      bool
}

type ChannelStopResult string

const (
	StopResultNone        ChannelStopResult = "none"
	StopResultStopped     ChannelStopResult = "stopped"
	StopResultOtherOrigin ChannelStopResult = "other_origin"
)

func (in ChannelInput) validRoute(origin string) bool {
	return in.Account != "" && in.Peer != "" && (origin == "weixin" || origin == "feishu" && in.Chat != "")
}

func (c *Controller) channelChanged(k Key) {
	select {
	case c.Changes <- k:
	default:
	}
	c.Notify()
}

func (c *Controller) EnqueueChannel(ctx context.Context, k Key, origin string, in ChannelInput) (ChannelEnqueueResult, error) {
	var result ChannelEnqueueResult
	if in.SourceID == "" || !in.validRoute(origin) || k.Session == "" {
		return result, Conflict("invalid_argument")
	}
	raw, e := json.Marshal(in)
	if e != nil {
		return result, e
	}
	start := time.Now()
	tx, e := c.DB.BeginTx(ctx, nil)
	if e != nil {
		return result, e
	}
	defer tx.Rollback()
	cmd := Command{Action: "submit", ID: fmt.Sprintf("%x", sha256.Sum256([]byte(in.SourceID))), Issued: start.UnixMilli(), Namespace: origin + ":" + in.Account, Authority: in.route(origin)}
	// Redelivery can arrive after /use or with a different reply context.
	old, _, e := receipt(tx, k, cmd.Namespace, cmd.ID)
	if e == nil {
		return ChannelEnqueueResult{SessionID: old.Session, Deduplicated: true}, nil
	}
	if e != sql.ErrNoRows {
		return result, e
	}
	snap, e := c.read(tx, k)
	if e != nil {
		return result, e
	}
	cmd.Epoch = snap.Epoch
	if _, e = c.applyTx(tx, k, Submission{Command: cmd, Payload: raw, Origin: origin}); e != nil {
		return result, e
	}
	if e = tx.Commit(); e != nil {
		return result, e
	}
	duration(ctx, "submit_to_durable", time.Since(start))
	c.channelChanged(k)
	reason := channelPause(snap)
	return ChannelEnqueueResult{SessionID: k.Session, QueueDepth: len(snap.Queue) + 1, Running: snap.Active != nil, Paused: reason != "", PauseReason: reason, Gate: snap.Gate}, nil
}

func channelPause(s Snapshot) string {
	if s.Gate != "ready" {
		return s.Gate
	}
	if len(s.Queue) > 0 && s.Queue[0].State != "queued" {
		return s.Queue[0].State
	}
	return s.Pause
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
func (c *Controller) StopChannel(ctx context.Context, k Key, origin string, in ChannelInput) (ChannelStopResult, error) {
	if !in.validRoute(origin) {
		return StopResultNone, Conflict("invalid_argument")
	}
	s, e := c.Snapshot(ctx, k)
	if e != nil || s.Active == nil {
		return StopResultNone, e
	}
	if s.Active.Item.Origin != origin || s.Active.Item.Authority != in.route(origin) {
		return StopResultOtherOrigin, nil
	}
	_, e = c.Act(ctx, k, Command{Namespace: origin + ":" + in.Account, ID: "stop:" + s.Active.ID, Issued: time.Now().UnixMilli(), Action: "stop", Target: s.Active.ID, Epoch: s.Epoch})
	if e == Stale {
		return StopResultNone, nil
	}
	if e == Conflict("idempotency_conflict") {
		return StopResultStopped, nil
	}
	if e != nil {
		return StopResultNone, e
	}
	c.channelChanged(k)
	return StopResultStopped, nil
}

// Only expose previews belonging to this exact account, peer and thread.
func (c *Controller) ChannelQueueSummary(ctx context.Context, k Key, origin string, in ChannelInput) (Snapshot, error) {
	if !in.validRoute(origin) {
		return Snapshot{}, Conflict("invalid_argument")
	}
	s, e := c.Snapshot(ctx, k)
	if e != nil {
		return Snapshot{}, e
	}
	route := in.route(origin)
	s.Pause = channelPause(s)
	visible := []Item{}
	for _, item := range s.Queue {
		if item.Origin == origin && item.Authority == route {
			var preview struct {
				Message string `json:"message"`
			}
			_ = json.Unmarshal(item.Payload, &preview)
			item.Payload, _ = json.Marshal(preview)
			item.Authority = ""
			visible = append(visible, item)
		}
	}
	s.Queue = visible
	s.LastError = nil
	s.Priority = ""
	if s.Active != nil && (s.Active.Item.Origin != origin || s.Active.Item.Authority != route) {
		s.Active = nil
	}
	return s, nil
}

func (c *Controller) ResumeChannel(ctx context.Context, k Key, origin string, in ChannelInput) (bool, string, error) {
	if !in.validRoute(origin) {
		return false, "", Conflict("invalid_argument")
	}
	s, e := c.Snapshot(ctx, k)
	if e != nil {
		return false, "", e
	}
	if s.Gate != "ready" {
		return false, s.Gate, nil
	}
	if len(s.Queue) == 0 {
		return false, "empty", nil
	}
	route := in.route(origin)
	// Resume releases the whole runnable prefix. Never unpause another sender.
	for n, item := range s.Queue {
		if n > 0 && item.State != "queued" {
			break
		}
		if item.Origin != origin || item.Authority != route {
			return false, "other_origin", nil
		}
		if item.State != "queued" {
			return false, item.State, nil
		}
	}
	if s.Pause == "" {
		return false, "not_paused", nil
	}
	_, e = c.Act(ctx, k, Command{Namespace: origin + ":" + in.Account, ID: fmt.Sprintf("resume:%x:%d", sha256.Sum256([]byte(k.Session)), s.Revision), Issued: time.Now().UnixMilli(), Action: "resume", Revision: s.Revision, Epoch: s.Epoch})
	if e != nil {
		return false, "", e
	}
	c.channelChanged(k)
	return true, "", nil
}

func (c *Controller) ClearChannelQueue(ctx context.Context, k Key, origin string, in ChannelInput) (int, error) {
	if !in.validRoute(origin) {
		return 0, Conflict("invalid_argument")
	}
	tx, e := c.DB.BeginTx(ctx, nil)
	if e != nil {
		return 0, e
	}
	defer tx.Rollback()
	s, e := c.read(tx, k)
	if e != nil {
		return 0, e
	}
	if s.Gate == "mutating" || s.Gate == "deleted" {
		return 0, Conflict("session_busy")
	}
	route := in.route(origin)
	removed := 0
	for _, item := range s.Queue {
		if item.Origin != origin || item.Authority != route {
			continue
		}
		action := "remove"
		switch item.State {
		case "queued", "blocked":
		case "needs_review":
			action = "resolve_review"
		default:
			continue
		}
		if e = change(tx, k, s, Command{Action: action, Item: item.ID, Version: item.Version}, &Receipt{}); e != nil {
			return 0, e
		}
		removed++
	}
	if removed == 0 {
		return 0, nil
	}
	if e = touch(tx, k); e != nil {
		return 0, e
	}
	if e = tx.Commit(); e != nil {
		return 0, e
	}
	c.channelChanged(k)
	return removed, nil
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
