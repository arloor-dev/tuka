package compactionbridge

import (
	"context"
	"fmt"
	"maps"
	"strings"

	"google.golang.org/adk/v2/internal/compactioninternal"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	"google.golang.org/genai"
)

// IdleOptions controls one background idle compaction attempt on a stored
// session when no turn is currently active.
type IdleOptions struct {
	Sessions           session.Service
	Session            session.Session
	Summarizer         compaction.Summarizer
	EventRetentionSize int

	// ShouldSkipEvent optionally excludes internal bookkeeping events (such as
	// memory snapshots) from uncovered-event counting.
	ShouldSkipEvent func(*session.Event) bool

	// ShouldSummarize runs after ADK selects a valid self-contained window and
	// before invoking the underlying summarizer LLM. Returning false declines
	// cleanly without spending a model call.
	ShouldSummarize func(window []*session.Event, uncovered []*session.Event) bool

	// AcquireCommit optionally acquires an exclusive per-session lock right
	// before reloading the session and persisting the summary. Returning
	// ok=false aborts cleanly without persisting.
	AcquireCommit func() (release func(), ok bool)

	// PrepareCommit runs under the commit lock after verifying that no
	// concurrent events arrived and sanitizing the summary. Returning commit=false
	// discards the summary; returned metadata is merged into summary.CustomMetadata
	// before AppendEvent.
	PrepareCommit func(latest session.Session, summary *session.Event, effectiveAfter []*session.Event) (metadata map[string]any, commit bool)
}

// IdleResult reports the outcome of one background idle compaction attempt.
type IdleResult struct {
	Compacted   bool
	Declined    bool
	Raced       bool
	EventCount  int
	EventID     string
	SummaryText string
	Err         error
}

// EffectiveEvents returns the session's post-compaction event stream as ADK
// prompt assembly sees it, with surviving summaries substituted for covered
// raw events.
func EffectiveEvents(sess session.Session) []*session.Event {
	if sess == nil || sess.Events() == nil {
		return nil
	}
	return compactioninternal.Apply(collectSessionEvents(sess))
}

// CompactIdle runs ADK tail-retention compaction outside an active turn,
// summarizing uncovered history (with optional EventRetentionSize=0 for full
// idle handoff) while never holding a session lock across the LLM call.
func CompactIdle(ctx context.Context, opts IdleOptions) IdleResult {
	if ctx.Err() != nil {
		return IdleResult{Err: ctx.Err()}
	}
	if opts.Sessions == nil || opts.Session == nil || opts.Summarizer == nil {
		return IdleResult{Err: fmt.Errorf("idle compaction requires sessions, session, and summarizer")}
	}
	if opts.EventRetentionSize < 0 {
		return IdleResult{Err: fmt.Errorf("idle compaction event retention size must be non-negative")}
	}
	if HasPendingInteractiveRequest(EffectiveEvents(opts.Session)) {
		return IdleResult{Declined: true}
	}

	beforeEvents := collectSessionEvents(opts.Session)
	beforeIDs := knownEventIDs(beforeEvents)
	beforeKnown := compactioninternal.KnownEventIDs(opts.Session)
	beforeCount := len(beforeEvents)

	var (
		declined   bool
		eventCount int
	)
	gated := &idleGateSummarizer{
		inner:           opts.Summarizer,
		session:         opts.Session,
		shouldSkipEvent: opts.ShouldSkipEvent,
		shouldSummarize: opts.ShouldSummarize,
		onEvaluated: func(count int, skip bool) {
			eventCount = count
			declined = skip
		},
	}

	cfg := &compaction.Config{
		TokenThreshold:     1,
		EventRetentionSize: opts.EventRetentionSize,
		Summarizer:         gated,
	}
	summary, finish, err := compactioninternal.TailRetention(
		ctx,
		cfg,
		opts.Session,
		compactioninternal.TurnScope{},
		func([]*session.Event) int { return 1 },
		nil,
	)
	if err != nil {
		return IdleResult{EventCount: eventCount, Err: err}
	}
	if summary == nil {
		return IdleResult{Declined: true, EventCount: eventCount}
	}
	if declined {
		finish(nil, "idle compaction declined by policy")
		return IdleResult{Declined: true, EventCount: eventCount}
	}
	if ctx.Err() != nil {
		finish(nil, "idle compaction canceled before commit")
		return IdleResult{EventCount: eventCount, Err: ctx.Err()}
	}

	if opts.AcquireCommit != nil {
		release, ok := opts.AcquireCommit()
		if !ok {
			finish(nil, "session became active before idle compaction commit")
			return IdleResult{Raced: true, EventCount: eventCount}
		}
		defer release()
	}

	latest, err := compactioninternal.ReloadSession(ctx, opts.Sessions, opts.Session)
	if err != nil {
		finish(err, "")
		return IdleResult{EventCount: eventCount, Err: err}
	}
	latestEvents := collectSessionEvents(latest)
	if compactioninternal.RangeRacedSince(latest, beforeKnown, summary) || sessionChangedSince(latestEvents, beforeIDs, beforeCount) {
		finish(nil, "session changed during idle compaction")
		return IdleResult{Raced: true, EventCount: eventCount}
	}
	if !compactioninternal.SanitizeSummary(summary) {
		finish(nil, "the summary held nothing usable")
		return IdleResult{Declined: true, EventCount: eventCount}
	}

	withSummary := make([]*session.Event, 0, len(latestEvents)+1)
	withSummary = append(withSummary, latestEvents...)
	withSummary = append(withSummary, summary)
	effectiveAfter := compactioninternal.Apply(withSummary)

	if opts.PrepareCommit != nil {
		meta, commit := opts.PrepareCommit(latest, summary, effectiveAfter)
		if !commit {
			finish(nil, "idle compaction skipped by commit guard")
			return IdleResult{Declined: true, EventCount: eventCount}
		}
		if len(meta) > 0 {
			if summary.CustomMetadata == nil {
				summary.CustomMetadata = make(map[string]any, len(meta))
			}
			maps.Copy(summary.CustomMetadata, meta)
		}
	}

	if err := opts.Sessions.AppendEvent(ctx, latest, summary); err != nil {
		finish(err, "")
		return IdleResult{EventCount: eventCount, Err: err}
	}
	finish(nil, "")

	return IdleResult{
		Compacted:   true,
		EventCount:  eventCount,
		EventID:     summary.ID,
		SummaryText: compactionSummaryText(summary.Actions.Compaction),
	}
}

func (s idleGateSummarizer) UsesCacheSafeFork() bool { return usesCacheSafeFork(s.inner) }

type idleGateSummarizer struct {
	inner           compaction.Summarizer
	session         session.Session
	shouldSkipEvent func(*session.Event) bool
	shouldSummarize func(window []*session.Event, uncovered []*session.Event) bool
	onEvaluated     func(eventCount int, declined bool)
}

func (s *idleGateSummarizer) SummarizeEvents(ctx context.Context, events []*session.Event) (compaction.SummarizeResult, error) {
	uncovered := make([]*session.Event, 0, len(events))
	for _, ev := range events {
		if ev == nil || ev.Actions.Compaction != nil {
			continue
		}
		if s.shouldSkipEvent != nil && s.shouldSkipEvent(ev) {
			continue
		}
		uncovered = append(uncovered, ev)
	}
	if len(uncovered) == 0 {
		if s.onEvaluated != nil {
			s.onEvaluated(0, true)
		}
		return compaction.SummarizeResult{}, nil
	}
	if s.shouldSummarize != nil && !s.shouldSummarize(events, uncovered) {
		if s.onEvaluated != nil {
			s.onEvaluated(len(uncovered), true)
		}
		return compaction.SummarizeResult{}, nil
	}
	if s.onEvaluated != nil {
		s.onEvaluated(len(uncovered), false)
	}
	if !s.UsesCacheSafeFork() {
		return s.inner.SummarizeEvents(ctx, events)
	}
	return s.inner.SummarizeEvents(WithPrefix(ctx, Prefix{Contents: resolveWindowContents(s.session, events)}), events)
}

func (s *idleGateSummarizer) GetGoogleLLMVariant() genai.Backend {
	if summarizer, ok := s.inner.(interface{ GetGoogleLLMVariant() genai.Backend }); ok {
		return summarizer.GetGoogleLLMVariant()
	}
	return genai.BackendUnspecified
}

func collectSessionEvents(sess session.Session) []*session.Event {
	if sess == nil || sess.Events() == nil {
		return nil
	}
	all := sess.Events()
	out := make([]*session.Event, 0, all.Len())
	for ev := range all.All() {
		out = append(out, ev)
	}
	return out
}

// resolveWindowContents keeps ADK's window order while reading the original
// content by event ID. ADK snapshots can omit tool-call thought signatures.
func resolveWindowContents(sess session.Session, window []*session.Event) []*genai.Content {
	stored := make(map[string]*session.Event)
	if sess = compactioninternal.UnwrapSession(sess); sess != nil && sess.Events() != nil {
		for ev := range sess.Events().All() {
			if ev != nil && ev.ID != "" {
				stored[ev.ID] = ev
			}
		}
	}
	contents := make([]*genai.Content, 0, len(window))
	for _, ev := range window {
		if ev == nil || ev.Partial {
			continue
		}
		original := stored[ev.ID]
		if original != nil && original.Partial {
			continue
		}
		content := ev.Content
		if original != nil && original.Content != nil {
			content = original.Content
		}
		if seed := ev.Actions.Compaction; seed != nil {
			if original != nil && original.Actions.Compaction != nil {
				seed = original.Actions.Compaction
			}
			if compactionSummaryText(seed) != "" {
				content = seed.CompactedContent
			}
		}
		if content != nil && len(content.Parts) > 0 {
			contents = append(contents, content)
		}
	}
	return contents
}

func knownEventIDs(events []*session.Event) map[string]struct{} {
	ids := make(map[string]struct{}, len(events))
	for _, ev := range events {
		if ev != nil && strings.TrimSpace(ev.ID) != "" {
			ids[ev.ID] = struct{}{}
		}
	}
	return ids
}

func sessionChangedSince(latest []*session.Event, beforeIDs map[string]struct{}, beforeCount int) bool {
	if len(latest) != beforeCount {
		return true
	}
	for _, ev := range latest {
		if ev == nil {
			continue
		}
		if id := strings.TrimSpace(ev.ID); id != "" {
			if _, ok := beforeIDs[id]; !ok {
				return true
			}
		}
	}
	return false
}

// HasPendingInteractiveRequest reports whether the effective session history
// contains an unanswered tool confirmation or auth config request.
func HasPendingInteractiveRequest(effective []*session.Event) bool {
	answered := make(map[string]bool)
	for i := len(effective) - 1; i >= 0; i-- {
		ev := effective[i]
		if ev == nil || ev.Partial {
			continue
		}
		if ev.Content != nil {
			for _, part := range ev.Content.Parts {
				if part != nil && part.FunctionResponse != nil && part.FunctionResponse.ID != "" {
					answered[part.FunctionResponse.ID] = true
				}
			}
		}
		for id := range ev.Actions.RequestedToolConfirmations {
			if !answered[id] {
				return true
			}
		}
		for id := range ev.Actions.RequestedAuthConfigs {
			if !answered[id] {
				return true
			}
		}
	}
	return false
}
