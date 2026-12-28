package compactionbridge

import (
	"context"
	"errors"

	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tuka/compactionbridge/native"
)

// Snapshot immutable identities before the paid call. ADK's range check
// detects overlapping summaries, but its (invocation, microsecond) keys
// cannot distinguish every newly inserted, moved or replaced event.
func eventRefs(events []*session.Event) []native.StoredRef {
	refs := make([]native.StoredRef, 0, len(events))
	for _, e := range events {
		if e == nil {
			return nil
		}
		refs = append(refs, native.StoredRef{ID: e.ID, Invocation: e.InvocationID, Micros: e.Timestamp.UnixMicro(),
			Branch: e.Branch, Isolation: e.IsolationScope})
	}
	return refs
}

var ErrWindowChanged = errors.New("tuka-harness: session changed before compaction commit")

type fenceKey struct{}

// Pass the exact ID set from the last successful validation to the host.
// The SQLite writer checks it again under its existing write lock.
func withCommitFence(ctx context.Context, expected []native.StoredRef) context.Context {
	ids := make(map[string]struct{}, len(expected))
	for _, ev := range expected {
		ids[ev.ID] = struct{}{}
	}
	return context.WithValue(ctx, fenceKey{}, ids)
}

func ExpectedEventIDs(ctx context.Context) map[string]struct{} {
	ids, _ := ctx.Value(fenceKey{}).(map[string]struct{})
	return ids
}
