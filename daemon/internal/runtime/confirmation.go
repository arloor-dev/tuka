package runtime

import (
	"context"
	"errors"
	"reflect"

	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool/toolconfirmation"
)

type replayConfirmationKey struct{}

// WithPersistedConfirmation reuses an input committed immediately before a
// crash. Only the exact user event at the current tip may be reused. Never
// suppress ordinary messages or match a stale receipt by function name alone.
func WithPersistedConfirmation(ctx context.Context, eventID string) context.Context {
	return context.WithValue(ctx, replayConfirmationKey{}, eventID)
}
func reuseConfirmation(ctx context.Context, current session.Session, event *session.Event) (bool, error) {
	id, _ := ctx.Value(replayConfirmationKey{}).(string)
	if id == "" || event == nil || event.Author != "user" || event.Partial || event.Content == nil || len(event.Content.Parts) != 1 {
		return false, nil
	}
	p := event.Content.Parts[0]
	if p == nil || p.FunctionResponse == nil || p.FunctionResponse.Name != toolconfirmation.FunctionCallName {
		return false, nil
	}
	events := current.Events()
	if events.Len() > 0 {
		last := events.At(events.Len() - 1)
		if last.ID == id && last.Author == "user" && last.InvocationID == event.InvocationID && reflect.DeepEqual(last.Content, event.Content) {
			*event = *last
			return true, nil
		}
	}
	return false, errors.New("cannot replay confirmation: persisted input no longer matches session tip")
}
