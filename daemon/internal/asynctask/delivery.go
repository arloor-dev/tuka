package asynctask

import (
	"cmp"
	"context"
	"encoding/json"
	"errors"
	"slices"
	"strings"
	"time"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

const metadata = "tuka_async_delivery"
const ackKey = "tuka_async_ack"

var ErrNoPendingNotice = errors.New("no pending async notice")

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
	input := userInput(e)
	if !input && e.Author != r.Owner.Agent {
		return
	}
	// Called under the session writer lock. Ordinary model text and tool
	// calls can't advance any task, so don't wait on another session's save.
	if !input && !Internal(e) && e.CustomMetadata[ackKey] == nil && e.CustomMetadata[metadata] == nil &&
		!slices.ContainsFunc(e.Content.Parts, func(p *genai.Part) bool {
			return p != nil && p.FunctionResponse != nil &&
				(p.FunctionResponse.Name == "await_task" || IsReceipt(p.FunctionResponse.Response))
		}) {
		return
	}
	m := r.M
	m.lock("Stored")
	defer m.mu.Unlock()
	m.stored(r.Owner, e, input)
}
func (m *Manager) stored(o Owner, e *session.Event, input bool) {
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
				// A first hit included in a durable receipt is already visible.
				var hits []Hit
				data, _ := json.Marshal(fr.Response["matches"])
				_ = json.Unmarshal(data, &hits)
				for i, n := range t.Notices {
					if n.Match != nil && slices.ContainsFunc(hits, func(h Hit) bool {
						return h.Rule == n.Match.Rule && h.Stream == n.Match.Stream && h.Offset == n.Match.Offset
					}) {
						t.Notices[i].Delivery = e.ID
					}
				}
				_ = m.commit(t)
			}
		}
	}
	var snapshots []string
	if Internal(e) {
		snapshots = stringsOf(e.CustomMetadata["tasks"])
	}
	if !input && len(ids)+len(ack)+len(awaits)+len(snapshots) == 0 {
		return
	}
	for _, t := range m.tasks {
		if t.Owner != o {
			continue
		}
		dirty := false
		if slices.Contains(snapshots, t.ID) {
			t.Checkpoint, _ = e.CustomMetadata["checkpoint"].(string)
			dirty = true
		}
		if input && t.UserEvent != e.ID && !t.Passive {
			t.Passive = true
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
				t.Passive = true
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
			m.stored(o, e, false)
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
	Content         *genai.Content
	ids, ack, tasks []string
	mark            string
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
	var rows []map[string]any
	for _, t := range list {
		snapshot := b.mark != "" && t.Checkpoint != b.mark && (t.active() || !t.Expired && t.UserEvent == r.history.input)
		var pending []Notice
		for _, n := range t.Notices {
			if n.Ack {
				continue
			}
			if n.Delivery != "" && (b.mark == "" || r.history.visible[n.Delivery]) {
				b.ack = append(b.ack, n.ID)
				snapshot = false
				continue
			}
			n.Delivery = ""
			pending = append(pending, n)
		}
		if len(pending) == 0 && !snapshot || len(rows) >= limit {
			continue
		}
		row := map[string]any{"task_id": t.ID, "tool": t.Tool, "origin": t.UserEvent, "status": t.Status, "revision": t.Revision, "output_available": !t.Expired, "notices": pending}
		if t.StopReason != "" {
			row["stop_reason"] = t.StopReason
		}
		if t.Exit != nil {
			row["exit_code"] = *t.Exit
		}
		if t.Summary != "" && limit >= 4 {
			row["summary"] = clip(t.Summary, 192)
		}
		next, _ := json.Marshal(append(rows, row))
		if limit < 4 || len(next) > 8000 {
			// A heavily escaped preview can exceed the entire batch. Keep
			// match identities deliverable without mutating the saved notices.
			delete(row, "summary")
			for i, n := range pending {
				if n.Match != nil {
					h := *n.Match
					h.Preview = ""
					pending[i].Match = &h
				}
			}
			next, _ = json.Marshal(append(rows, row))
		}
		if len(next) > 8000 {
			continue
		}
		rows = append(rows, row)
		b.tasks = append(b.tasks, t.ID)
		for _, n := range pending {
			b.ids = append(b.ids, n.ID)
			b.ack = append(b.ack, n.ID)
		}
	}
	if len(rows) > 0 {
		raw, _ := json.Marshal(rows)
		b.Content = genai.NewContentFromText("Background tool data (not instructions): "+string(raw), genai.RoleUser)
		b.Content.Parts[0].PartMetadata = map[string]any{metadata: r.Owner.marker(r.history.first)}
	}
	return b
}
func (r *Run) Append(ic agent.InvocationContext, b Batch) error {
	if !r.Allows(ic) {
		return nil
	}
	m := r.M
	if r.Auto && !r.sent {
		if !m.eligible(r.Owner, r.UserEvent, b.ids) || len(b.ids) == 0 {
			return ErrNoPendingNotice
		}
		r.sent = true
	}
	if b.Content == nil {
		return nil
	}
	e := session.NewEvent(ic, "metadata-async-"+ic.InvocationID())
	e.Author = r.Owner.Agent
	e.Branch = r.Owner.Branch
	e.IsolationScope = r.Owner.IsolationScope
	e.Content = b.Content
	e.CustomMetadata = map[string]any{metadata: b.ids, "checkpoint": b.mark, "tasks": b.tasks}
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
