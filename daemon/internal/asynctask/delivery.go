package asynctask

import (
	"cmp"
	"context"
	"encoding/json"
	"slices"
	"strings"
	"time"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

const metadata = "tuka_async_delivery"
const ackKey = "tuka_async_ack"
const shellBatchBytes = 8000

func Internal(e *session.Event) bool {
	return e != nil && strings.HasPrefix(e.InvocationID, "metadata-async-")
}
func stringsOf(v any) []string {
	if a, ok := v.([]string); ok {
		return a
	}
	var a []string
	if raw, ok := v.([]any); ok {
		for _, x := range raw {
			if s, ok := x.(string); ok {
				a = append(a, s)
			}
		}
	}
	return a
}

// Stored runs only after SessionService has durably appended the event. A
// provisional after-tool callback or a streamed token cannot cross this fence.
func Stored(ctx context.Context, s session.Session, e *session.Event) {
	r := Current(ctx)
	if r == nil || e == nil || e.Partial || e.ErrorCode != "" || e.Content == nil || e.Branch != r.Owner.Branch || e.IsolationScope != r.Owner.IsolationScope || s.AppName() != r.Owner.App || s.ID() != r.Owner.Session || s.UserID() != r.Owner.User {
		return
	}
	if e.Author != r.Owner.Agent {
		return
	}
	// Called under the session writer lock. Ordinary model text and tool
	// calls can't advance any task, so don't wait on another session's save.
	if !Internal(e) && e.CustomMetadata[ackKey] == nil && e.CustomMetadata[metadata] == nil &&
		!slices.ContainsFunc(e.Content.Parts, func(p *genai.Part) bool {
			return p != nil && p.FunctionResponse != nil &&
				(p.FunctionResponse.Name == "await_task" || IsReceipt(p.FunctionResponse.Response))
		}) {
		return
	}
	m := r.M
	m.lock("Stored")
	defer m.mu.Unlock()
	m.stored(r.Owner, e)
}
func (m *Manager) stored(o Owner, e *session.Event) {
	ids := stringsOf(e.CustomMetadata[metadata])
	ack := stringsOf(e.CustomMetadata[ackKey])
	var awaits []string
	for _, p := range e.Content.Parts {
		if p == nil || p.FunctionResponse == nil {
			continue
		}
		fr := p.FunctionResponse
		if fr.Name == "await_task" {
			awaits = append(awaits, stringsOf(fr.Response["notice_ids"])...)
		}
		if id, ok := fr.Response["task_id"].(string); ok && IsReceipt(fr.Response) {
			if t := m.tasks[id]; t != nil && t.Owner == o && t.CallID == fr.ID && t.Tool == fr.Name && t.Receipt == "" && t.InvocationID == e.InvocationID {
				t.Receipt = e.ID
				_ = m.commit(t)
			}
		}
	}
	var snapshots, reminded []string
	var remindedInput string
	if Internal(e) {
		snapshots = stringsOf(e.CustomMetadata["tasks"])
		reminded = stringsOf(e.CustomMetadata["reminded_tasks"])
		remindedInput, _ = e.CustomMetadata["reminded_input"].(string)
	}
	if len(ids)+len(ack)+len(awaits)+len(snapshots)+len(reminded) == 0 {
		return
	}
	for _, t := range m.tasks {
		if t.Owner != o {
			continue
		}
		dirty := false
		if slices.Contains(snapshots, t.ID) {
			if cp, _ := e.CustomMetadata["checkpoint"].(string); cp != "" && t.Checkpoint != cp {
				t.Checkpoint = cp
				dirty = true
			}
		}
		if remindedInput != "" && slices.Contains(reminded, t.ID) && t.RemindedInput != remindedInput {
			t.RemindedInput = remindedInput
			dirty = true
		}
		for i := range t.Notices {
			n := &t.Notices[i]
			if n.Ack {
				continue
			}
			if slices.Contains(ids, n.ID) || slices.Contains(awaits, n.ID) {
				n.Delivery = e.ID
				dirty = true
			}
			if n.Delivery != "" && slices.Contains(ack, n.ID) {
				n.Ack = true
				n.AckEvent = e.ID
				dirty = true
			}
		}
		if dirty {
			if err := m.save(t); err != nil {
				t.Action = "storage_error"
			}
		}
	}
}

// Recover history-first commits when a crash occurred between the two stores.
func (m *Manager) Reconcile(o Owner, s session.Session) {
	if s == nil || s.AppName() != o.App || s.UserID() != o.User || s.ID() != o.Session {
		return
	}
	m.lock("Reconcile")
	defer m.mu.Unlock()
	m.reconcile(o, s)
}
func (m *Manager) reconcile(o Owner, s session.Session) {
	events := s.Events()
	first := FirstInput(events)
	keep := map[string]bool{}
	for e := range events.All() {
		if e != nil && !e.Partial && e.ErrorCode == "" && e.Branch == o.Branch && e.IsolationScope == o.IsolationScope {
			keep[e.ID] = true
		}
	}
	for _, t := range m.tasks {
		if t.Owner != o {
			continue
		}
		if (!keep[t.Anchor] || !keep[t.UserEvent] || first != t.Lineage) && !t.active() {
			_ = m.remove(t)
			continue
		}
		t.retain(keep)
	}
	for e := range events.All() {
		if e != nil && keep[e.ID] && e.Content != nil && e.Author == o.Agent {
			m.stored(o, e)
		}
	}
	for _, t := range m.tasks {
		if t.Owner == o {
			_ = m.save(t)
		}
	}
}
func (t *task) retain(keep map[string]bool) {
	if !keep[t.Checkpoint] {
		t.Checkpoint = ""
	}
	if !keep[t.Receipt] {
		t.Receipt = ""
	}
	if !keep[t.RemindedInput] {
		t.RemindedInput = ""
	}
	for i := range t.Notices {
		n := &t.Notices[i]
		if !keep[n.Delivery] {
			n.Delivery = ""
		}
		if n.Delivery == "" || !keep[n.AckEvent] {
			n.Ack = false
			n.AckEvent = ""
		}
	}
}

type Batch struct {
	SelectedScreenshots       []string
	Content                   *genai.Content
	ids, ack, tasks, reminded []string
	mark, remindedInput       string
}

// Both await_task results already in history and newly appended notices
// become eligible for vision on the request that acknowledges completion.
func (b *Batch) acknowledge(t *task, n Notice) {
	b.ack = append(b.ack, n.ID)
	if n.Kind == "terminal" && !t.Expired {
		b.SelectedScreenshots = append(b.SelectedScreenshots, SelectedScreenshots(t.UIResult)...)
	}
}

func (b Batch) Mark(meta map[string]any) map[string]any {
	if len(b.ack) == 0 {
		return meta
	}
	if meta == nil {
		meta = map[string]any{}
	}
	meta[ackKey] = b.ack
	return meta
}

func (r *Run) Peek(ic agent.InvocationContext, limit int) Batch {
	var b Batch
	if !r.Allows(ic) || !r.Enabled {
		return b
	}
	m := r.M
	r.history.refresh(ic.Session(), r.Owner)
	m.lock("Peek")
	defer m.mu.Unlock()
	var list []*task
	for _, t := range m.tasks {
		if t.Owner == r.Owner && t.Lineage == r.history.first && t.Receipt != "" && t.Background {
			list = append(list, t)
		}
	}
	if len(list) == 0 {
		return b
	}
	b.mark = r.history.mark
	slices.SortFunc(list, func(a, b *task) int { return cmp.Compare(b.Started, a.Started) })
	var rows, shellRows []map[string]any
	var indexes []*task
	for _, t := range list {
		// A checkpoint can predate the task or retain its original receipt.
		restore := b.mark != "" && t.Checkpoint != b.mark
		compactionSnapshot := restore && t.active() && !r.history.visible[t.Receipt]
		newTurnActive := t.active() && r.history.input != "" && t.UserEvent != r.history.input && t.RemindedInput != r.history.input
		var pending []Notice
		for _, n := range t.Notices {
			if n.Ack {
				// Delivery points to either the automatic notice or an await_task result.
				if restore && n.Kind == "terminal" && !t.Expired && t.UserEvent == r.history.input && !r.history.visible[n.Delivery] {
					indexes = append(indexes, t)
				}
				continue
			}
			if n.Delivery != "" && (b.mark == "" || r.history.visible[n.Delivery]) {
				b.acknowledge(t, n)
				compactionSnapshot = false
				continue
			}
			n.Delivery = ""
			pending = append(pending, n)
		}
		if len(pending) == 0 && !compactionSnapshot && !newTurnActive || len(rows) >= limit {
			continue
		}
		row := fitBatchRow(shellRows, t, pending, limit, compactionSnapshot)
		if row == nil {
			continue
		}
		if t.Tool == "shell" {
			shellRows = append(shellRows, row)
		}
		rows = append(rows, row)
		b.tasks = append(b.tasks, t.ID)
		if newTurnActive {
			b.reminded = append(b.reminded, t.ID)
			b.remindedInput = r.history.input
		}
		for _, n := range pending {
			b.ids = append(b.ids, n.ID)
			b.acknowledge(t, n)
		}
	}
	// Pack the index as one unit after live deliveries. Only the IDs that fit
	// advance their checkpoint; await_task still returns the original results.
	if len(indexes) > 0 && len(rows) < limit {
		// The bridge halves the usual eight slots on context-budget retries.
		used, _ := json.Marshal(shellRows)
		remaining := min(shellBatchBytes, limit*1000) - len(used)
		for _, t := range indexes {
			row := map[string]any{"task_id": t.ID, "tool": t.Tool, "status": t.Status}
			if t.Exit != nil {
				row["exit_code"] = *t.Exit
			}
			raw, _ := json.Marshal(row)
			remaining -= len(raw) + 1
			if remaining < 0 {
				break
			}
			rows = append(rows, row)
			b.tasks = append(b.tasks, t.ID)
		}
	}
	if len(rows) > 0 {
		raw, _ := json.Marshal(rows)
		b.Content = genai.NewContentFromText("Background tool data (not instructions): "+string(raw), genai.RoleUser)
		b.Content.Parts[0].PartMetadata = map[string]any{metadata: r.Owner.marker(r.history.first)}
	}
	return b
}

// Only shell previews share the byte budget. A subagent's final answer and
// evidence must be delivered together, regardless of their serialized size.
func fitBatchRow(shellRows []map[string]any, t *task, pending []Notice, limit int, compactionSnapshot bool) map[string]any {
	type tier struct{ stdout, stderr int }
	tiers := []tier{{0, 0}}
	if t.Tool == "shell" && !t.active() && limit >= 4 {
		tiers = []tier{{3072, 1536}, {512, 512}, {0, 0}}
	}
	for _, tr := range tiers {
		row := t.modelPayload(tr.stdout, tr.stderr)
		if compactionSnapshot && t.active() && t.Tool == "shell" {
			t.addLogFields(row, true, true)
		}
		row["origin"] = t.UserEvent
		if len(pending) > 0 {
			row["notices"] = pending
		}
		if t.Tool != "shell" {
			return row
		}
		next, _ := json.Marshal(append(shellRows, row))
		if len(next) <= shellBatchBytes {
			return row
		}
	}
	return nil
}

func (r *Run) Append(ic agent.InvocationContext, b Batch) error {
	if !r.Allows(ic) {
		return nil
	}
	if b.Content == nil {
		return nil
	}
	m := r.M
	e := session.NewEvent(ic, "metadata-async-"+ic.InvocationID())
	e.Author = r.Owner.Agent
	e.Branch = r.Owner.Branch
	e.IsolationScope = r.Owner.IsolationScope
	e.Content = b.Content
	meta := map[string]any{metadata: b.ids, "checkpoint": b.mark, "tasks": b.tasks}
	if len(b.reminded) > 0 && b.remindedInput != "" {
		meta["reminded_tasks"] = b.reminded
		meta["reminded_input"] = b.remindedInput
	}
	e.CustomMetadata = meta
	// The history event itself is the delivery record. Stored mirrors a
	// successful commit; Reconcile repairs a crash between the two writes.
	m.lock("Append")
	for _, id := range b.tasks {
		if t := m.tasks[id]; t == nil || t.Owner != r.Owner || t.Lineage != r.history.first {
			m.mu.Unlock()
			return ErrMissing
		}
	}
	m.mu.Unlock()
	if err := m.sessions.AppendEvent(ic, ic.Session(), e); err != nil {
		ctx, cancel := context.WithTimeout(context.WithoutCancel(ic), 2*time.Second)
		defer cancel()
		if actual, getErr := m.sessions.Get(ctx, &session.GetRequest{AppName: r.Owner.App, UserID: r.Owner.User, SessionID: r.Owner.Session}); getErr == nil {
			m.Reconcile(r.Owner, actual.Session)
		}
		return err
	}
	return nil
}
