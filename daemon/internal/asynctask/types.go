// Package asynctask owns bounded, process-local background execution. Only the
// chat runner can export notices into ADK history, never a worker goroutine.
package asynctask

import (
	"context"
	"errors"
	"maps"
	"slices"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/google/uuid"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/session"
)

const CodingSessionApp = "tuka_coding_subagent"

func IsSubagentTool(tool string) bool {
	return tool == "browser_agent" || tool == "computer_agent" || tool == "coding_agent"
}

type Owner struct{ App, User, Session, Agent, Branch, IsolationScope string }
type Origin struct {
	Remote  bool
	Lease   string          `json:"-"`
	Revoked <-chan struct{} `json:"-"`
}
type View struct {
	Usage            *contracts.SubagentUsage `json:"usage,omitempty"`
	ScreenshotCount  int                      `json:"screenshotCount,omitempty"`
	ID               string                   `json:"taskId"`
	SessionID        string                   `json:"sessionId"`
	InvocationID     string                   `json:"invocationId"`
	CallID           string                   `json:"callId"`
	Tool             string                   `json:"tool"`
	Status           string                   `json:"status"`
	Revision         int64                    `json:"revision"`
	Started          int64                    `json:"startedAt"`
	Finished         int64                    `json:"finishedAt,omitempty"`
	Stdout           int64                    `json:"stdoutBytes"`
	Stderr           int64                    `json:"stderrBytes"`
	Action           string                   `json:"action,omitempty"`
	Command          string                   `json:"command,omitempty"`
	WorkingDirectory string                   `json:"workingDirectory,omitempty"`
	TimeoutSeconds   int                      `json:"timeoutSeconds,omitempty"`
	Step             int                      `json:"step,omitempty"`
	Exit             *int                     `json:"exitCode,omitempty"`
	Summary          string                   `json:"summary,omitempty"`
	StopReason       string                   `json:"stopReason,omitempty"`
	Expired          bool                     `json:"outputExpired,omitempty"`
}
type Result struct {
	Status, Summary, StopReason string
	Exit                        *int
	Export, Public              map[string]any
}
type Notice struct {
	ID       string `json:"id"`
	Kind     string `json:"kind"`
	AckEvent string `json:"ackEvent,omitempty"`
	Delivery string `json:"delivery,omitempty"`
	Ack      bool   `json:"acked,omitempty"`
}
type record struct {
	SubagentSessionID string `json:"subagentSessionId,omitempty"`
	Shots             []shot
	StepRecords       []contracts.SubagentStepRecord `json:"stepRecords,omitempty"`
	Compaction        *contracts.SubagentCompaction  `json:"compaction,omitempty"`
	UIResult          map[string]any                 `json:"uiResult,omitempty"`
	View
	Owner                                                   Owner
	Origin                                                  Origin
	Lineage, RunID, UserEvent, Anchor, Receipt, Fingerprint string
	Background                                              bool
	Notices                                                 []Notice
	Export                                                  map[string]any
	Saved                                                   [2]Buffer
	Checkpoint                                              string
	RemindedInput                                           string         `json:"remindedInput,omitempty"`
	StdoutPath                                              string         `json:"stdoutPath,omitempty"`
	StderrPath                                              string         `json:"stderrPath,omitempty"`
	StdoutLogTruncated                                      bool           `json:"stdoutLogTruncated,omitempty"`
	StderrLogTruncated                                      bool           `json:"stderrLogTruncated,omitempty"`
	LogStartOffset                                          [2]int64       `json:"logStartOffset,omitempty"`
	LogResumes                                              [2][]logResume `json:"logResumes,omitempty"`
	LogsExpired                                             bool           `json:"logsExpired,omitempty"`
}
type task struct {
	logBytes [2]int64 // rebuilt from disk on recovery
	record
	err     error
	capture *Capture
	cancel  context.CancelCauseFunc
	done    chan struct{}
}

var ErrMissing = errors.New("task not found")
var ErrDenied = errors.New("background tool not available for this client, mode or agent")
var ErrOutputExpired = errors.New("output_expired")

type Run struct {
	M             *Manager
	Owner         Owner
	ID            string
	Origin        Origin
	Enabled, Plan bool
	history       historyIndex
}
type runKey struct{}

func WithRun(ctx context.Context, r *Run) context.Context { return context.WithValue(ctx, runKey{}, r) }
func Current(ctx context.Context) *Run                    { r, _ := ctx.Value(runKey{}).(*Run); return r }
func (m *Manager) Bind(ctx context.Context, owner Owner, origin Origin, enabled, plan bool) (context.Context, *Run) {
	r := &Run{M: m, Owner: owner, Origin: origin, ID: uuid.NewString(), Enabled: enabled, Plan: plan}
	return WithRun(ctx, r), r
}
func (r *Run) Allows(ic agent.InvocationContext) bool {
	if r == nil || ic == nil || ic.Agent() == nil || ic.Session() == nil {
		return false
	}
	s := ic.Session()
	return r.Owner == (Owner{s.AppName(), s.UserID(), s.ID(), ic.Agent().Name(), ic.Branch(), ic.IsolationScope()})
}
func Caller(c agent.Context, write bool) (*Run, error) {
	r := Current(c)
	if r == nil || !r.Enabled || write && r.Plan || !r.Allows(c.WithICDelta(nil)) {
		return nil, ErrDenied
	}
	return r, nil
}
func CanStart(c agent.Context) bool {
	_, err := Caller(c, true)
	return err == nil
}
func LatestInput(s session.Session) string {
	e := s.Events()
	for i := e.Len() - 1; i >= 0; i-- {
		v := e.At(i)
		if userInput(v) {
			return v.ID
		}
	}
	return ""
}
func anchor(c agent.Context, name string) (string, string) {
	s := c.WithICDelta(nil).Session()
	events := s.Events()
	for i := events.Len() - 1; i >= 0 && i >= events.Len()-16; i-- {
		e := events.At(i)
		if e == nil || e.Partial || e.Content == nil || e.InvocationID != c.InvocationID() || e.Author != c.AgentName() || e.Branch != "" || e.IsolationScope != "" {
			continue
		}
		found := false
		for _, p := range e.Content.Parts {
			if p != nil && p.FunctionCall != nil && p.FunctionCall.ID == c.FunctionCallID() {
				if found || p.FunctionCall.Name != name {
					return "", ""
				}
				found = true
			}
		}
		if found {
			return e.ID, LatestInput(s)
		}
	}
	return "", ""
}
func IsReceipt(result map[string]any) bool {
	if result == nil || result["task_id"] == nil {
		return false
	}
	if bg, _ := result["background"].(bool); bg {
		if completed, ok := result["completed"].(bool); ok && !completed {
			return true
		}
	}
	// Backwards compatibility for historical sessions created before the redesign.
	return result["notification"] == "automatic"
}
func (t *task) elapsedMS() int64 {
	if t.Finished > 0 {
		return max(0, t.Finished-t.Started)
	}
	return max(0, time.Now().UnixMilli()-t.Started)
}
func (t *task) receipt(reason string) map[string]any {
	status := t.Status
	if status == "reserved" {
		status = "queued"
	}
	out := map[string]any{
		"task_id":    t.ID,
		"status":     status,
		"background": true,
		"completed":  false,
		"reason":     reason,
		"elapsed_ms": t.elapsedMS(),
		"revision":   t.Revision,
	}
	if t.SubagentSessionID != "" {
		out["subagent_session_id"] = t.SubagentSessionID
	}
	if t.Tool == "shell" {
		out["stdout_bytes"] = t.Stdout
		out["stderr_bytes"] = t.Stderr
		if tail, _, _ := t.tailText(0, 1024); tail != "" {
			out["stdout_tail"] = tail
		}
		if tail, _, _ := t.tailText(1, 1024); tail != "" {
			out["stderr_tail"] = tail
		}
		t.addLogFields(out, true, true)
		out["note"] = "Command is still running in background. It will NOT wake an idle session after your turn ends. Call await_task(task_ids=[...]) when you need its final result, inspect the log files for a long-running service, or call cancel_task(task_id=...) to stop it."
		return out
	}
	if t.Step > 0 {
		out["step"] = t.Step
	}
	if t.Action != "" {
		out["action"] = t.Action
	}
	if t.ScreenshotCount > 0 {
		out["screenshot_count"] = t.ScreenshotCount
	}
	out["note"] = "Subagent is still running in background. It will NOT wake an idle session after your turn ends. Call await_task(task_ids=[...]) when you need its final result and screenshots, or call cancel_task(task_id=...) to stop it."
	return out
}
func (t *task) addLogFields(row map[string]any, stdout, stderr bool) {
	if t.LogsExpired {
		row["logs_expired"] = true
		return
	}
	truncated := [2]bool{t.StdoutLogTruncated, t.StderrLogTruncated}
	if t.capture != nil {
		t.capture.mu.Lock()
		truncated = t.capture.logTruncated
		t.capture.mu.Unlock()
	}
	if stdout && t.StdoutPath != "" {
		row["stdout_path"] = t.StdoutPath
		if truncated[0] {
			row["stdout_log_truncated"] = true
		}
	}
	if stderr && t.StderrPath != "" {
		row["stderr_path"] = t.StderrPath
		if truncated[1] {
			row["stderr_log_truncated"] = true
		}
	}
}

func (t *task) tailText(streamIdx, limit int) (text string, total int64, truncated bool) {
	if limit <= 0 || t.Expired {
		return "", 0, false
	}
	var b Buffer
	if t.capture != nil {
		t.capture.mu.Lock()
		defer t.capture.mu.Unlock() // Buffer.Bytes aliases the live ring until read completes.
		b = t.capture.streams[streamIdx]
	} else {
		b = t.Saved[streamIdx]
	}
	if b.Total == 0 || len(b.Bytes) == 0 {
		return "", b.Total, false
	}
	chunk, err := b.read(nil, limit, !t.active())
	if err != nil {
		return "", b.Total, false
	}
	return chunk.Text, chunk.Total, chunk.From > 0 || chunk.Truncated
}
func (t *task) subagentResult() map[string]any {
	result := maps.Clone(t.Export)
	if result == nil {
		result = map[string]any{}
	}
	if t.Usage != nil {
		result["usage"] = *t.Usage
	}
	t.addScreenshots(result)
	return result
}

func (t *task) buildSubagentUIResult(res Result, runErr error) map[string]any {
	out := maps.Clone(res.Export)
	if out == nil {
		out = map[string]any{}
	}
	delete(out, "notification")
	out["task_id"] = t.ID
	out["revision"] = t.Revision
	out["background"] = true
	out["completed"] = true
	out["status"] = t.Status
	if t.Step > 0 {
		if existing, ok := out["steps"].(float64); !ok || int(existing) < t.Step {
			out["steps"] = t.Step
		}
	}
	if _, ok := out["step_records"]; !ok && len(t.StepRecords) > 0 {
		out["step_records"] = slices.Clone(t.StepRecords)
	}
	if _, ok := out["screenshots"]; !ok && len(t.Shots) > 0 {
		paths := make([]string, 0, len(t.Shots))
		for _, s := range t.Shots {
			if s.Path != "" {
				paths = append(paths, s.Path)
			}
		}
		if len(paths) > 0 {
			out["screenshots"] = paths
		}
	}
	if _, ok := out["usage"]; !ok && t.Usage != nil {
		out["usage"] = *t.Usage
	}
	if _, ok := out["compaction"]; !ok && t.Compaction != nil {
		out["compaction"] = *t.Compaction
	}
	if s, _ := out["stop_reason"].(string); s == "" && t.StopReason != "" {
		out["stop_reason"] = t.StopReason
	}
	if t.Status == "cancelled" {
		if s, _ := out["stop_reason"].(string); s == "" {
			out["stop_reason"] = "cancelled"
		}
	}
	if t.Status == "timed_out" {
		if _, ok := out["partial"]; !ok {
			out["partial"] = true
		}
		if s, _ := out["stop_reason"].(string); s == "" {
			out["stop_reason"] = "timeout"
		}
	}
	if t.Status == "partial" {
		out["partial"] = true
	}
	if t.Status == "failed" || (runErr != nil && t.Status != "cancelled" && t.Status != "partial" && t.Status != "timed_out" && t.StopReason != "human_takeover") {
		if errText, _ := out["error"].(string); errText == "" {
			if runErr != nil {
				out["error"] = runErr.Error()
			} else if t.Summary != "" {
				out["error"] = t.Summary
			} else {
				out["error"] = "子代理执行失败"
			}
		}
	}
	if t.Status == "interrupted" {
		if errText, _ := out["error"].(string); errText == "" {
			if sumText, _ := out["summary"].(string); sumText == "" {
				if t.StopReason == "daemon_restarted" {
					out["error"] = "服务重启导致后台子代理中断"
				} else {
					out["error"] = "后台子代理已中断"
				}
			}
		}
	}
	return out
}

func (t *task) activeSubagentUIResult() map[string]any {
	status := t.Status
	if status == "reserved" {
		status = "queued"
	}
	step := t.Step
	action := t.Action
	steps := slices.Clone(t.StepRecords)
	shots := slices.Clone(t.Shots)
	usage := t.Usage
	compaction := cloneCompaction(t.Compaction)
	if t.capture != nil {
		t.capture.mu.Lock()
		step = t.capture.step
		action = t.capture.action
		steps = slices.Clone(t.capture.stepRecords)
		shots = slices.Clone(t.capture.shots)
		if t.capture.usage != nil {
			u := *t.capture.usage
			usage = &u
		}
		if t.capture.compaction != nil {
			compaction = cloneCompaction(t.capture.compaction)
		}
		t.capture.mu.Unlock()
	}
	out := map[string]any{
		"task_id":    t.ID,
		"background": true,
		"completed":  false,
		"revision":   t.Revision,
		"status":     status,
	}
	if t.SubagentSessionID != "" {
		out["subagent_session_id"] = t.SubagentSessionID
	}
	if step > 0 {
		out["steps"] = step
	}
	if action != "" {
		out["action"] = action
	}
	if len(steps) > 0 {
		out["step_records"] = steps
	}
	if len(shots) > 0 {
		paths := make([]string, 0, len(shots))
		for _, s := range shots {
			if s.Path != "" {
				paths = append(paths, s.Path)
			}
		}
		if len(paths) > 0 {
			out["screenshots"] = paths
			out["screenshot_count"] = len(paths)
		}
	}
	if usage != nil {
		out["usage"] = *usage
	}
	if compaction != nil {
		out["compaction"] = *compaction
	}
	return out
}

func (t *task) projectedSubagentUIResult() map[string]any {
	var out map[string]any
	if t.UIResult != nil {
		out = maps.Clone(t.UIResult)
	} else {
		// Legacy tasks persisted before UIResult reuse t.subagentResult() so full
		// summary, usage, and screenshot paths stay intact.
		out = t.subagentResult()
	}
	if t.SubagentSessionID != "" {
		out["subagent_session_id"] = t.SubagentSessionID
	}
	delete(out, "notification")
	out["task_id"] = t.ID
	out["revision"] = t.Revision
	out["background"] = true
	out["completed"] = true
	out["status"] = t.Status
	if t.Step > 0 {
		existing := 0
		switch v := out["steps"].(type) {
		case float64:
			existing = int(v)
		case int:
			existing = v
		}
		if existing < t.Step {
			out["steps"] = t.Step
		}
	}
	if _, ok := out["step_records"]; !ok && len(t.StepRecords) > 0 {
		out["step_records"] = slices.Clone(t.StepRecords)
	}
	if _, ok := out["usage"]; !ok && t.Usage != nil {
		out["usage"] = *t.Usage
	}
	if _, ok := out["compaction"]; !ok && t.Compaction != nil {
		out["compaction"] = *t.Compaction
	}
	if s, _ := out["stop_reason"].(string); s == "" && t.StopReason != "" {
		out["stop_reason"] = t.StopReason
	}
	if s, _ := out["summary"].(string); s == "" && t.Summary != "" {
		out["summary"] = t.Summary
	}
	switch t.Status {
	case "cancelled":
		if s, _ := out["stop_reason"].(string); s == "" {
			out["stop_reason"] = "cancelled"
		}
	case "partial":
		out["partial"] = true
	case "timed_out":
		out["partial"] = true
		if s, _ := out["stop_reason"].(string); s == "" {
			out["stop_reason"] = "timeout"
		}
	case "failed":
		if errText, _ := out["error"].(string); errText == "" {
			if s, _ := out["summary"].(string); s != "" {
				out["error"] = s
			} else {
				out["error"] = "子代理执行失败"
			}
		}
	case "interrupted":
		if errText, _ := out["error"].(string); errText == "" {
			if t.StopReason == "daemon_restarted" {
				out["error"] = "服务重启导致后台子代理中断"
			} else if s, _ := out["summary"].(string); s == "" {
				out["error"] = "后台子代理已中断"
			}
		}
	}
	return out
}

func (t *task) subagentTaskEvent() map[string]any {
	status := t.Status
	if status == "reserved" {
		status = "queued"
	}
	payload := map[string]any{
		"sessionId":    t.SessionID,
		"invocationId": t.InvocationID,
		"callId":       t.CallID,
		"tool":         t.Tool,
		"taskId":       t.ID,
		"status":       status,
		"completed":    !t.active(),
		"revision":     t.Revision,
	}
	if t.SubagentSessionID != "" {
		payload["subagentSessionId"] = t.SubagentSessionID
		if t.active() {
			payload["result"] = t.activeSubagentUIResult()
		}
	}
	if !t.active() {
		payload["result"] = t.projectedSubagentUIResult()
	}
	return payload
}

// modelPayload returns the model-facing representation used by both await_task
// and in-turn Background tool data injection. Caller must hold m.mu.
func (t *task) modelPayload(stdoutLimit, stderrLimit int) map[string]any {
	row := map[string]any{
		"task_id":    t.ID,
		"tool":       t.Tool,
		"status":     t.Status,
		"elapsed_ms": t.elapsedMS(),
		"revision":   t.Revision,
	}
	if t.StopReason != "" && !(IsSubagentTool(t.Tool) && t.Status == "succeeded" && t.StopReason == "completed") {
		row["stop_reason"] = t.StopReason
	}
	if t.Exit != nil {
		row["exit_code"] = *t.Exit
	}
	if t.Tool == "shell" {
		row["stdout_bytes"] = t.Stdout
		row["stderr_bytes"] = t.Stderr
		if t.Expired {
			row["output_expired"] = true
			return row
		}
		active := t.active()
		var truncated [2]bool
		for i, stream := range []struct {
			name  string
			limit int
			size  int64
		}{{"stdout", stdoutLimit, t.Stdout}, {"stderr", stderrLimit, t.Stderr}} {
			if active && stream.limit == 0 {
				continue // Activity reminders carry counts only.
			}
			text, total, partial := t.tailText(i, stream.limit)
			// A zero preview budget or a missing saved ring is not empty output.
			truncated[i] = partial || total < stream.size || (stream.size > 0 && text == "")
			if !active && !truncated[i] {
				row[stream.name] = text
			} else if text != "" {
				row[stream.name+"_tail"] = text
			}
			if truncated[i] {
				row[stream.name+"_truncated"] = true
			}
		}
		if !active {
			row["truncated"] = truncated[0] || truncated[1]
			if truncated[0] || truncated[1] {
				t.addLogFields(row, truncated[0], truncated[1])
			}
		}
		return row
	}
	if t.active() {
		if t.Step > 0 {
			row["step"] = t.Step
		}
		if t.Action != "" {
			row["action"] = t.Action
		}
		if t.ScreenshotCount > 0 {
			row["screenshot_count"] = t.ScreenshotCount
		}
		return row
	}
	if t.Expired {
		row["output_expired"] = true
		if t.Summary != "" {
			row["summary"] = t.Summary
		}
		return row
	}
	result := t.subagentResult()
	for _, key := range []string{"current_url", "page_title", "target_app", "closed", "session_error"} {
		if value, ok := t.UIResult[key]; ok {
			result[key] = value
		}
	}
	row["result"] = SubagentModelResult(result)
	return row
}
func (t *task) notice(kind string) {
	t.Notices = append(t.Notices, Notice{ID: uuid.NewString(), Kind: kind})
}
func (t *task) active() bool { return t.Finished == 0 }
func (t *task) public() View { return t.View }
func (t *task) update()      { t.Revision++ }
