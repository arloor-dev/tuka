package subagentrun

import (
	"context"
	"fmt"
	"time"

	"github.com/arloor/tuka/daemon/internal/agentworker"
	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/subagentvision"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/session"
)

// Bind creates a separate durable ADK session and records a content-free link
// in the parent before any automation runs. Cancelling a tool need not produce
// a parent FunctionResponse, so that response cannot be the only forward link.
func (r *Run) Bind(ctx agent.Context, sessions session.Service, appName string, details map[string]any) error {
	r.sessions, r.appName, r.userID = sessions, appName, ctx.UserID()
	r.link = map[string]any{
		"run_id": r.ID, "subagent_app_name": appName, "subagent_session_id": r.ID,
		"parent_app_name": ctx.AppName(), "parent_user_id": ctx.UserID(),
		"parent_session_id": ctx.SessionID(), "parent_invocation_id": ctx.InvocationID(),
		"parent_call_id": ctx.FunctionCallID(), "trace_path": r.Path,
		"screenshot_dir": r.ScreenshotDir, "started_at": time.Now().UTC(),
	}
	state := make(map[string]any, len(r.link)+len(details)+1)
	for k, v := range r.link {
		state[k] = v
	}
	for k, v := range details {
		state[k] = v
	}
	state["status"] = "running"
	_, err := sessions.Create(ctx, &session.CreateRequest{
		AppName: appName, UserID: r.userID, SessionID: r.ID,
		State: map[string]any{"subagent_run": state},
	})
	if err != nil {
		return fmt.Errorf("create subagent session: %w", err)
	}
	r.sessionStarted = true
	event := session.NewEvent(ctx, "metadata-subagent-run-"+r.ID)
	event.Author = ctx.AgentName()
	event.CustomMetadata = map[string]any{"subagent_run": r.link, "recorded_at": event.Timestamp}
	parent, err := sessions.Get(ctx, &session.GetRequest{NumRecentEvents: 1, AppName: ctx.AppName(), UserID: ctx.UserID(), SessionID: ctx.SessionID()})
	if err != nil {
		return fmt.Errorf("load parent session: %w", err)
	}
	// Anchor out-of-band bookkeeping to the current history version. Advancing
	// UpdateTime here would invalidate the live runner's session handle in ADK's
	// optimistic freshness check. The actual time remains in recorded_at.
	event.Timestamp = parent.Session.LastUpdateTime()
	if err := sessions.AppendEvent(ctx, parent.Session, event); err != nil {
		return fmt.Errorf("link parent session to subagent run: %w", err)
	}
	r.Record("session_link", r.link)
	return nil
}

// Input records request-only inputs which ADK callbacks otherwise do not add
// to history. Image references retain the exact processed dimensions and the
// durable original/crop path, without putting base64 images into JSONL.
func (r *Run) Input(ctx context.Context, kind string, value any) error {
	if !r.sessionStarted {
		return nil
	}
	sess := agentworker.ModelSession(ctx)
	if sess == nil || sess.ID() != r.ID {
		stored, err := r.sessions.Get(ctx, &session.GetRequest{NumRecentEvents: 1, AppName: r.appName, UserID: r.userID, SessionID: r.ID})
		if err != nil {
			return err
		}
		sess = stored.Session
	}
	// Updating the runner's session handle keeps these same-timestamp metadata
	// events visible to ADK's compaction freshness check on the next model call.
	event := session.NewEvent(ctx, "metadata-subagent-input-"+r.ID)
	event.Author = r.appName
	event.CustomMetadata = map[string]any{"run_id": r.ID, "recorded_at": event.Timestamp, kind: value}
	event.Timestamp = sess.LastUpdateTime()
	return r.sessions.AppendEvent(ctx, sess, event)
}

func (r *Run) Images(ctx context.Context, images []subagentvision.PreparedImage) error {
	refs := append([]subagentvision.PreparedImage(nil), images...)
	for i := range refs {
		refs[i].Data = nil
	}
	return r.Input(ctx, "images", refs)
}

// Finish uses a bounded uncancelled context for bookkeeping only; no more
// model or computer actions are allowed after the caller cancels.
func (r *Run) Finish(ctx context.Context, data map[string]any) error {
	if !r.sessionStarted {
		return nil
	}
	ctx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 5*time.Second)
	defer cancel()
	_, repairErr := tukaruntime.CloseInterruptedToolCalls(ctx, r.sessions, r.appName, r.userID, r.ID)
	stored, err := r.sessions.Get(ctx, &session.GetRequest{NumRecentEvents: 1, AppName: r.appName, UserID: r.userID, SessionID: r.ID})
	if err != nil {
		return err
	}
	state, err := stored.Session.State().Get("subagent_run")
	if err != nil {
		return err
	}
	metadata, ok := state.(map[string]any)
	if !ok {
		return fmt.Errorf("invalid subagent_run session state")
	}
	for k, v := range data {
		metadata[k] = v
	}
	metadata["finished_at"] = time.Now().UTC()
	if repairErr != nil {
		metadata["repair_error"] = repairErr.Error()
	}
	event := session.NewEvent(ctx, "metadata-subagent-end-"+r.ID)
	event.Author = r.appName
	event.Actions.StateDelta = map[string]any{"subagent_run": metadata}
	event.CustomMetadata = map[string]any{"run_id": r.ID, "status": data["status"]}
	if err := r.sessions.AppendEvent(ctx, stored.Session, event); err != nil {
		return err
	}
	return repairErr
}
