package hitl

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"slices"
	"sort"

	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool/toolconfirmation"
	"google.golang.org/adk/v2/tuka/compactionbridge/continuation"
	"google.golang.org/genai"
)

const WaitingForUser = "waiting_for_user"
const ReceiptVersion = "tuka.ask_user.v1"

type resumeKey struct{}

func WithResume(ctx context.Context, r Record) context.Context {
	return context.WithValue(WithOrigin(ctx, r.Origin), resumeKey{}, r)
}
func Resume(ctx context.Context) (Record, bool) {
	r, ok := ctx.Value(resumeKey{}).(Record)
	return r, ok
}
func (r Record) Input() *genai.Content {
	return &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{ID: r.ConfirmationID, Name: toolconfirmation.FunctionCallName, Response: map[string]any{"confirmed": true, "payload": map[string]any{"type": ReceiptVersion, "requestId": r.RequestID}}}}}}
}

// Locate the actual persisted call (not the latest user message). This is run
// only for a question, never on the ordinary model/tool hot path.
func CallAnchor(events session.Events, inv, call string) (id string, parallel bool) {
	for i := events.Len() - 1; i >= 0; i-- {
		e := events.At(i)
		if e.InvocationID != inv || e.Content == nil || e.Content.Role != genai.RoleModel {
			continue
		}
		for _, p := range e.Content.Parts {
			if p != nil && p.FunctionCall != nil && p.FunctionCall.Name == "ask_user" && p.FunctionCall.ID == call {
				count := 0
				for _, s := range e.Content.Parts {
					if s != nil && s.FunctionCall != nil {
						count++
					}
				}
				return e.ID, count > 1
			}
		}
	}
	return "", false
}

type Evidence struct {
	Unfinished                                                 []string
	ConfirmationID, ConfirmationEvent, InputEvent, ResultEvent string
	Author, Branch, IsolationScope                             string
	Final, Advanced                                            bool
}

func (r Record) Evidence(events session.Events) (v Evidence, err error) {
	var found bool
	var args []byte
	open := map[string]string{}
	defer func() {
		for _, name := range open {
			if name != "ask_user" && name != toolconfirmation.FunctionCallName {
				v.Unfinished = append(v.Unfinished, name)
			}
		}
		sort.Strings(v.Unfinished)
	}()
	for e := range events.All() {
		if !found {
			if e.ID == r.OriginalEvent {
				if e.InvocationID != r.InvocationID || e.Content == nil {
					return v, errors.New("invalid call anchor")
				}
				for _, p := range e.Content.Parts {
					if p != nil && p.FunctionCall != nil {
						fc := p.FunctionCall
						open[fc.ID] = fc.Name
						if fc.ID == r.CallID && fc.Name == "ask_user" {
							found = true
							args, _ = json.Marshal(fc.Args)
						}
					}
				}
				if !found {
					return v, errors.New("invalid question call")
				}
				v.Author, v.Branch, v.IsolationScope = e.Author, e.Branch, e.IsolationScope
			}
			continue
		}
		if e.Partial || e.Content == nil {
			continue
		}
		sameRun := e.InvocationID == r.InvocationID && e.Branch == v.Branch && e.IsolationScope == v.IsolationScope
		if e.Author == "user" {
			matched := false
			for _, p := range e.Content.Parts {
				if p != nil && p.FunctionResponse != nil && p.FunctionResponse.Name == toolconfirmation.FunctionCallName && p.FunctionResponse.ID == v.ConfirmationID && v.ConfirmationID != "" {
					if !sameRun {
						return v, errors.New("confirmation input does not belong to the question")
					}
					if v.InputEvent != "" {
						return v, errors.New("duplicate confirmation input")
					}
					v.InputEvent = e.ID
					matched = true
				}
			}
			if !matched && v.ResultEvent == "" {
				v.Advanced = true
			}
			continue
		}
		if e.Author != v.Author || !sameRun {
			continue
		}
		for _, p := range e.Content.Parts {
			if p == nil {
				continue
			}
			if fc := p.FunctionCall; fc != nil {
				open[fc.ID] = fc.Name
				v.Final = false
				if v.InputEvent != "" {
					v.Advanced = true
				}
				if fc.Name == toolconfirmation.FunctionCallName && slices.Contains(e.LongRunningToolIDs, fc.ID) {
					orig, err := toolconfirmation.OriginalCallFrom(fc)
					if err != nil {
						return v, err
					}
					if orig.Name == "ask_user" && orig.ID == r.CallID {
						wire, _ := json.Marshal(orig.Args)
						if !bytes.Equal(wire, args) {
							return v, errors.New("question arguments changed")
						}
						if v.ConfirmationID != "" {
							return v, errors.New("ambiguous question checkpoint")
						}
						v.ConfirmationID, v.ConfirmationEvent = fc.ID, e.ID
					}
				}
			}
			if fr := p.FunctionResponse; fr != nil {
				delete(open, fr.ID)
			}
			if fr := p.FunctionResponse; fr != nil && v.InputEvent != "" && fr.ID == r.CallID && fr.Name == "ask_user" && (fr.Response["status"] == StatusAnswered || fr.Response["status"] == StatusDismissed || fr.Response["status"] == StatusCancelled) {
				v.ResultEvent = e.ID
			}
			if v.ResultEvent != "" && p.Text != "" && !p.Thought && continuation.IsFinalResponse(e) {
				v.Final = true
			}
		}
	}
	if !found {
		return v, errors.New("missing question call anchor")
	}
	return v, nil
}

func (b *Broker) Blocked(ctx context.Context, user, sid string) (bool, error) {
	if b == nil || b.Store == nil {
		return false, nil
	}
	var blocked bool
	err := b.Store.reader.QueryRowContext(ctx, `SELECT EXISTS(SELECT 1 FROM tuka_hitl_questions WHERE app=? AND user=? AND sid=? AND phase IN ('collecting','accepted','resuming','stopping'))`, b.Store.app, user, sid).Scan(&blocked)
	return blocked, err
}

// Park is invoked on the durable confirmation event. Claiming a receipt still
// requires acquiring the reservation released only AFTER draining the runner.
func (b *Broker) Park(ctx context.Context, user, sid string, e *session.Event) (bool, error) {
	if b == nil || b.Store == nil || e == nil || e.Partial || len(e.LongRunningToolIDs) == 0 || e.Content == nil {
		return false, nil
	}
	for _, p := range e.Content.Parts {
		if p == nil || p.FunctionCall == nil || p.FunctionCall.Name != toolconfirmation.FunctionCallName {
			continue
		}
		fc := p.FunctionCall
		orig, err := toolconfirmation.OriginalCallFrom(fc)
		if err != nil {
			return false, err
		}
		if orig.Name != "ask_user" {
			continue
		}
		rs, err := b.Store.Records(ctx, user, sid)
		if err != nil {
			return false, err
		}
		for _, r := range rs {
			if r.CallID != orig.ID || r.InvocationID != e.InvocationID || (r.Phase != Collecting && r.Phase != Accepted) {
				continue
			}
			changed, err := b.Store.Checkpoint(ctx, r, fc.ID, e.ID)
			if changed && !r.Visible && r.Phase == Collecting {
				b.NotifyRequested(r.PendingQuestion)
			}
			return true, err
		}
	}
	return false, nil
}

// Cancel records explicit user intent; ordinary context cancellation (including
// daemon shutdown) must never take this path.
func (b *Broker) Cancel(ctx context.Context, user, sid string) (bool, error) {
	return b.CancelQuestion(ctx, user, sid, "")
}
func (b *Broker) CancelQuestion(ctx context.Context, user, sid, id string) (bool, error) {
	if b == nil || b.Store == nil {
		return false, nil
	}
	rows, err := b.Store.Records(ctx, user, sid)
	if err != nil {
		return false, err
	}
	changed := false
	for _, r := range rows {
		if id != "" && (r.RequestID != id || (r.Phase != Collecting && r.Phase != Stopping)) {
			continue
		}
		if r.Phase == Stopping {
			changed = true
			continue
		}
		if err = b.Store.Transition(ctx, r, Stopping, "user_cancelled"); err != nil {
			return changed, err
		}
		changed = true
		b.mu.Lock()
		hooks := append([]Hooks(nil), b.hooks...)
		b.mu.Unlock()
		for _, h := range hooks {
			if h.OnResolved != nil {
				h.OnResolved(r.PendingQuestion, Resolution{Status: StatusCancelled})
			}
		}
	}
	return changed, nil
}

func (b *Broker) AnswerMessage(ctx context.Context, user, sid, text, source, msg string, sender Origin) (PendingQuestion, Resolution, error) {
	if b.Store == nil {
		return b.AnswerByText(user, sid, text)
	}
	p := b.PendingForSession(user, sid)
	if p == nil {
		return PendingQuestion{}, Resolution{}, ErrNotFound
	}
	record, err := b.Store.Lookup(ctx, user, sid, p.RequestID)
	if err != nil {
		return *p, Resolution{}, err
	}
	o := record.Origin
	if sender.Channel == o.Channel && (sender.Account != o.Account || sender.Peer != o.Peer || sender.Chat != o.Chat || sender.Thread != o.Thread) {
		return *p, Resolution{}, ErrInvalidAnswer
	}
	r, err := parseTextReply(*p, text)
	if err != nil {
		return *p, r, err
	}
	err = b.Accept(ctx, user, sid, p.RequestID, r, source, msg)
	return *p, r, err
}

// IsControlInput distinguishes an ADK protocol reply from an independent
// user message (history projection, rollback and fork boundaries).
func IsControlInput(c *genai.Content) bool {
	if c == nil || len(c.Parts) != 1 {
		return false
	}
	p := c.Parts[0]
	return p != nil && p.FunctionResponse != nil && p.FunctionResponse.Name == toolconfirmation.FunctionCallName
}
