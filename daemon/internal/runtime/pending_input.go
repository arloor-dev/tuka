package runtime

import (
	"context"
	"errors"
	"google.golang.org/adk/v2/session"
	"iter"
)

// ADK appends the user turn before assembling its first LLM request. During
// a switch, expose it only to this runner until the prompt has been checked.
type pendingInputKey struct{}
type PendingInput struct {
	id       string
	current  *previewSession
	event    *session.Event
	accepted bool
}

func StageInput(ctx context.Context, id string) (context.Context, *PendingInput) {
	p := &PendingInput{id: id}
	return context.WithValue(ctx, pendingInputKey{}, p), p
}
func (p *PendingInput) Commit(ctx context.Context, service session.Service, delta map[string]any) (*session.Event, error) {
	if p.current == nil || p.event == nil {
		return nil, errors.New("missing staged user input")
	}
	p.event.Actions.StateDelta = delta
	if err := service.AppendEvent(ctx, p.current.Session, p.event); err != nil {
		return nil, err
	}
	p.accepted = true
	return p.event, nil
}

type previewSession struct {
	session.Session
	p *PendingInput
}

func (s *previewSession) Events() session.Events {
	events := s.Session.Events()
	if s.p.accepted || s.p.event == nil {
		return events
	}
	return previewEvents{events, s.p.event}
}

type previewEvents struct {
	session.Events
	input *session.Event
}

func (e previewEvents) Len() int { return e.Events.Len() + 1 }
func (e previewEvents) At(i int) *session.Event {
	if i == e.Events.Len() {
		return e.input
	}
	return e.Events.At(i)
}
func (e previewEvents) All() iter.Seq[*session.Event] {
	return func(yield func(*session.Event) bool) {
		for ev := range e.Events.All() {
			if !yield(ev) {
				return
			}
		}
		yield(e.input)
	}
}
