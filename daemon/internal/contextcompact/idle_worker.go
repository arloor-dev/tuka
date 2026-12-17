package contextcompact

import (
	"context"
	"log/slog"
	"strings"
	"sync"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	"google.golang.org/adk/v2/tuka/compactionbridge"
)

const (
	DefaultIdleScanInterval   = 30 * time.Second
	MaxIdleEventRetentionSize = 4
	DefaultIdleMinTokens      = 85_000
	idleCandidatePageSize     = 32
	maxIdleCandidatesPerRun   = 256
	maxIdleCompactionsPerRun  = 8
	maxObservedOverheadTokens = 32_000
	maxTrackedIdleAttempts    = 2048
)

// IdleSessionCandidate describes one candidate session returned by the catalog.
type IdleSessionCandidate = sessioncatalog.IdleCandidate

// IdleCursor marks where to resume scanning idle candidates.
type IdleCursor = sessioncatalog.IdleCursor

// IdleModelTarget provides the summarizer and prompt estimator bound to a session's model.
type IdleModelTarget struct {
	BindSummary        func(context.Context) context.Context
	Provider           string
	Summarizer         compaction.Summarizer
	HardThreshold      int
	EventRetentionSize int
	Estimate           func(ctx context.Context, events []*session.Event) (int, error)
}

// IdleCompactedEvent reports one completed background idle compaction.
type IdleCompactedEvent struct {
	UserID       string
	SessionID    string
	EventID      string
	BudgetBefore int
	BudgetAfter  int
	EventCount   int
}

// IdleWorkerConfig wires the background idle context compaction worker.
type IdleWorkerConfig struct {
	AppName      string
	Enabled      bool
	IdleAfter    time.Duration
	MinTokens    int
	ScanInterval time.Duration
	MaxIdleAge   time.Duration

	Sessions             session.Service
	ListCandidates       func(ctx context.Context, minActivityAt, maxActivityAt time.Time, after *IdleCursor, limit int) ([]IdleSessionCandidate, error)
	IsSessionBusy        func(userID, sessionID string) bool
	AcquireSessionCommit func(userID, sessionID string) (release func(), ok bool)
	ResolveModel         func(context.Context, session.Session) (IdleModelTarget, bool)
	ShouldSkipEvent      func(*session.Event) bool
	OnCompacted          func(IdleCompactedEvent)
	Now                  func() time.Time
	Logger               *slog.Logger
}

type idleRuntimeSettings struct {
	enabled      bool
	idleAfter    time.Duration
	minTokens    int
	scanInterval time.Duration
	maxIdleAge   time.Duration
}

// IdleWorker periodically checks recently idle sessions and compacts their
// context in the background so prompt cache expiry does not force an expensive
// full-context prefill on the user's next turn.
type IdleWorker struct {
	cfg IdleWorkerConfig

	mu          sync.Mutex
	settings    idleRuntimeSettings
	generation  uint64
	attempted   map[string]int64
	blacklisted map[string]struct{}
	started     bool
	closed      bool
	stopCancel  context.CancelFunc
	cycleCancel context.CancelFunc
	wakeCh      chan struct{}
	wg          sync.WaitGroup
}

func NewIdleWorker(cfg IdleWorkerConfig) *IdleWorker {
	if cfg.Logger == nil {
		cfg.Logger = slog.Default()
	}
	if cfg.Now == nil {
		cfg.Now = time.Now
	}
	settings := normalizeIdleSettings(cfg.Enabled, cfg.IdleAfter, cfg.MinTokens, cfg.ScanInterval, cfg.MaxIdleAge)
	return &IdleWorker{
		cfg:         cfg,
		settings:    settings,
		attempted:   make(map[string]int64),
		blacklisted: make(map[string]struct{}),
		wakeCh:      make(chan struct{}, 1),
	}
}

func normalizeIdleSettings(enabled bool, idleAfter time.Duration, minTokens int, scanInterval, maxIdleAge time.Duration) idleRuntimeSettings {
	if idleAfter <= 0 {
		idleAfter = 20 * time.Minute
	}
	if minTokens <= 0 {
		minTokens = DefaultIdleMinTokens
	}
	if scanInterval <= 0 {
		scanInterval = DefaultIdleScanInterval
	}
	return idleRuntimeSettings{
		enabled:      enabled,
		idleAfter:    idleAfter,
		minTokens:    minTokens,
		scanInterval: scanInterval,
		maxIdleAge:   maxIdleAge,
	}
}

func effectiveMaxIdleAge(s idleRuntimeSettings) time.Duration {
	if s.maxIdleAge > 0 {
		if s.maxIdleAge <= s.idleAfter {
			return s.idleAfter + max(time.Minute, s.scanInterval*2)
		}
		return s.maxIdleAge
	}
	minWindow := max(2*time.Hour, s.scanInterval*4)
	derived := max(s.idleAfter*4, s.idleAfter+minWindow)
	return min(derived, max(24*time.Hour, s.idleAfter+minWindow))
}

// Apply updates idle compaction settings at runtime without restarting tukad.
func (w *IdleWorker) Apply(enabled bool, idleAfter time.Duration, minTokens int) {
	w.ApplyRuntime(enabled, idleAfter, minTokens, false)
}

// ApplyRuntime also invalidates scans whose summarizer or budget was replaced.
func (w *IdleWorker) ApplyRuntime(enabled bool, idleAfter time.Duration, minTokens int, invalidate bool) {
	if w == nil {
		return
	}
	w.mu.Lock()
	prev := w.settings
	next := normalizeIdleSettings(enabled, idleAfter, minTokens, prev.scanInterval, prev.maxIdleAge)
	changed := invalidate || prev.enabled != next.enabled || prev.idleAfter != next.idleAfter || prev.minTokens != next.minTokens
	w.settings = next
	if changed {
		w.generation++
		clear(w.attempted)
		if invalidate {
			clear(w.blacklisted)
		}
		if w.cycleCancel != nil {
			w.cycleCancel()
		}
	}
	w.mu.Unlock()

	if changed && next.enabled {
		select {
		case w.wakeCh <- struct{}{}:
		default:
		}
	}
	if changed {
		w.cfg.Logger.Info("idle compaction settings updated",
			"enabled", next.enabled,
			"idle_after", next.idleAfter,
			"min_tokens", next.minTokens)
	}
}

// Start launches the background scanner goroutine. It is idempotent.
func (w *IdleWorker) Start(ctx context.Context) {
	if w == nil {
		return
	}
	w.mu.Lock()
	if w.started || w.closed {
		w.mu.Unlock()
		return
	}
	runCtx, cancel := context.WithCancel(ctx)
	w.stopCancel = cancel
	w.started = true
	scanInterval := w.settings.scanInterval
	w.mu.Unlock()

	w.wg.Add(1)
	go func() {
		defer w.wg.Done()
		ticker := time.NewTicker(scanInterval)
		defer ticker.Stop()
		for {
			select {
			case <-runCtx.Done():
				return
			case <-w.wakeCh:
			case <-ticker.C:
			}
			w.RunOnce(runCtx)
		}
	}()
}

// Close cancels any in-flight idle compaction and waits for the worker to exit.
func (w *IdleWorker) Close() {
	if w == nil {
		return
	}
	w.mu.Lock()
	w.closed = true
	stop := w.stopCancel
	cycle := w.cycleCancel
	w.mu.Unlock()
	if cycle != nil {
		cycle()
	}
	if stop != nil {
		stop()
	}
	w.wg.Wait()
}

// RunOnce executes one synchronous scan pass and returns the number of sessions compacted.
func (w *IdleWorker) RunOnce(parent context.Context) int {
	if w == nil || parent.Err() != nil || w.cfg.Sessions == nil || w.cfg.ListCandidates == nil || w.cfg.ResolveModel == nil {
		return 0
	}
	w.mu.Lock()
	if !w.settings.enabled || w.closed || w.cycleCancel != nil {
		w.mu.Unlock()
		return 0
	}
	settings, gen := w.settings, w.generation
	ctx, cancel := context.WithCancel(parent)
	w.cycleCancel = cancel
	w.mu.Unlock()
	defer func() {
		cancel()
		w.mu.Lock()
		w.cycleCancel = nil
		w.mu.Unlock()
	}()

	now := w.cfg.Now().UTC()
	maxAge := effectiveMaxIdleAge(settings)
	minActivityAt := now.Add(-maxAge)
	maxActivityAt := now.Add(-settings.idleAfter)
	defer w.pruneAttemptCache(gen, minActivityAt.Add(-time.Hour))

	var after *IdleCursor
	compactedCount := 0
	for scanned := 0; scanned < maxIdleCandidatesPerRun && ctx.Err() == nil; {
		limit := min(idleCandidatePageSize, maxIdleCandidatesPerRun-scanned)
		candidates, err := w.cfg.ListCandidates(ctx, minActivityAt, maxActivityAt, after, limit)
		if err != nil {
			if ctx.Err() == nil {
				w.cfg.Logger.Warn("idle compaction candidate query failed", "error", err)
			}
			break
		}
		for _, cand := range candidates {
			if ctx.Err() != nil {
				return compactedCount
			}
			if w.processCandidate(ctx, cand, settings, gen, minActivityAt, maxActivityAt) {
				compactedCount++
				if compactedCount == maxIdleCompactionsPerRun {
					return compactedCount
				}
			}
		}
		if len(candidates) < limit {
			break
		}
		scanned += len(candidates)
		last := candidates[len(candidates)-1]
		after = &IdleCursor{ActivityAt: last.ActivityAt, UserID: last.UserID, SessionID: last.SessionID}
	}
	return compactedCount
}

func (w *IdleWorker) processCandidate(
	ctx context.Context,
	cand IdleSessionCandidate,
	settings idleRuntimeSettings,
	gen uint64,
	minActivityAt, maxActivityAt time.Time,
) bool {
	if !w.isCurrentGeneration(gen) || strings.EqualFold(strings.TrimSpace(cand.Source), "schedule") {
		return false
	}
	key := cand.UserID + "\x00" + cand.SessionID
	if w.isBlacklisted(key) {
		return false
	}
	candActivityMs := cand.ActivityAt.UnixMilli()
	if w.shouldSkipAttempt(key, candActivityMs) {
		return false
	}
	if w.cfg.IsSessionBusy != nil && w.cfg.IsSessionBusy(cand.UserID, cand.SessionID) {
		return false
	}

	resp, err := w.cfg.Sessions.Get(sessioncatalog.WithReadSource(ctx, "idle"), &session.GetRequest{
		AppName:   w.cfg.AppName,
		UserID:    cand.UserID,
		SessionID: cand.SessionID,
	})
	if err != nil || resp == nil || resp.Session == nil {
		return false
	}
	sess := resp.Session
	actualActivity := sessionActivityTime(sess)
	actualActivityMs := actualActivity.UnixMilli()
	if actualActivity.After(maxActivityAt) || actualActivity.Before(minActivityAt) {
		return false
	}
	if w.shouldSkipAttempt(key, actualActivityMs) {
		return false
	}

	target, ok := w.cfg.ResolveModel(ctx, sess)
	if !ok || target.Summarizer == nil || target.Estimate == nil {
		w.recordAttempt(gen, key, actualActivityMs)
		return false
	}
	if target.EventRetentionSize < 0 {
		target.EventRetentionSize = MaxIdleEventRetentionSize
	}

	effectiveBefore := compactionbridge.EffectiveEvents(sess)
	estBefore, err := target.Estimate(ctx, effectiveBefore)
	if err != nil {
		if ctx.Err() == nil {
			w.cfg.Logger.Warn("idle compaction pre-estimate failed; blacklisting session",
				"session_id", cand.SessionID,
				"error", err)
			w.blacklistSession(gen, key)
		}
		return false
	}
	if estBefore <= 0 {
		w.recordAttempt(gen, key, actualActivityMs)
		return false
	}
	overhead := computeObservedOverhead(sess, estBefore)
	budgetBefore := estBefore + overhead

	effectiveMinTokens := settings.minTokens
	if target.HardThreshold > 0 {
		effectiveMinTokens = min(effectiveMinTokens, max(1, int(float64(target.HardThreshold)*0.80)))
	}
	if budgetBefore < effectiveMinTokens {
		w.recordAttempt(gen, key, actualActivityMs)
		return false
	}

	estBase, baseErr := target.Estimate(ctx, nil)
	if baseErr != nil {
		estBase = 0
	}
	minNewTokens := min(effectiveMinTokens/4, 10_000)
	if minNewTokens < 2_000 {
		minNewTokens = min(2_000, max(1, effectiveMinTokens/2))
	}

	var (
		budgetAfter    int
		uncoveredCount int
		estimateErr    error
	)

	if target.BindSummary != nil {
		ctx = target.BindSummary(ctx)
	}
	res := compactionbridge.CompactIdle(ctx, compactionbridge.IdleOptions{
		Sessions:           w.cfg.Sessions,
		Session:            sess,
		Summarizer:         target.Summarizer,
		EventRetentionSize: target.EventRetentionSize,
		ShouldSkipEvent:    w.cfg.ShouldSkipEvent,
		ShouldSummarize: func(_ []*session.Event, uncovered []*session.Event) bool {
			uncoveredCount = len(uncovered)
			if uncoveredCount < 2 {
				return false
			}
			estUncovered, estErr := target.Estimate(ctx, uncovered)
			if estErr != nil {
				estimateErr = estErr
				return false
			}
			delta := estUncovered - estBase
			return delta >= minNewTokens
		},
		AcquireCommit: func() (func(), bool) {
			if !w.isCurrentGeneration(gen) {
				return nil, false
			}
			if w.cfg.IsSessionBusy != nil && w.cfg.IsSessionBusy(cand.UserID, cand.SessionID) {
				return nil, false
			}
			if w.cfg.AcquireSessionCommit == nil {
				return func() {}, true
			}
			return w.cfg.AcquireSessionCommit(cand.UserID, cand.SessionID)
		},
		PrepareCommit: func(_ session.Session, _ *session.Event, effectiveAfter []*session.Event) (map[string]any, bool) {
			if !w.isCurrentGeneration(gen) {
				return nil, false
			}
			estAfter, estErr := target.Estimate(ctx, effectiveAfter)
			if estErr != nil {
				estimateErr = estErr
				return nil, false
			}
			if estAfter <= 0 {
				return nil, false
			}
			budgetAfter = estAfter + overhead
			saved := budgetBefore - budgetAfter
			minSaving := max(1, budgetBefore/10)
			if saved <= 0 || saved < minSaving || ctx.Err() != nil || !w.isCurrentGeneration(gen) {
				return nil, false
			}
			return map[string]any{
				contracts.CompactionRecordMetadataKey: map[string]any{
					"trigger":       contracts.CompactionTriggerIdle,
					"budget_before": budgetBefore,
					"budget_after":  budgetAfter,
					"event_count":   uncoveredCount,
				},
			}, true
		},
	})

	switch {
	case res.Compacted:
		w.recordAttempt(gen, key, actualActivityMs)
		w.cfg.Logger.Info("idle context compaction completed",
			"session_id", cand.SessionID,
			"provider", target.Provider,
			"budget_before", budgetBefore,
			"budget_after", budgetAfter,
			"event_count", res.EventCount)
		if w.cfg.OnCompacted != nil {
			w.cfg.OnCompacted(IdleCompactedEvent{
				UserID:       cand.UserID,
				SessionID:    cand.SessionID,
				EventID:      res.EventID,
				BudgetBefore: budgetBefore,
				BudgetAfter:  budgetAfter,
				EventCount:   res.EventCount,
			})
		}
		return true
	case res.Raced:
		// Session became active while summarizing; do not lock out future idle passes.
		w.cfg.Logger.Debug("idle context compaction discarded due to concurrent activity", "session_id", cand.SessionID)
		return false
	case res.Err != nil:
		if ctx.Err() == nil {
			w.cfg.Logger.Warn("idle context compaction failed; blacklisting session",
				"session_id", cand.SessionID,
				"provider", target.Provider,
				"error", res.Err)
			w.blacklistSession(gen, key)
		}
		return false
	case estimateErr != nil:
		if ctx.Err() == nil {
			w.cfg.Logger.Warn("idle compaction estimate failed; blacklisting session",
				"session_id", cand.SessionID,
				"provider", target.Provider,
				"error", estimateErr)
			w.blacklistSession(gen, key)
		}
		return false
	case res.Declined:
		w.recordAttempt(gen, key, actualActivityMs)
		return false
	default:
		w.recordAttempt(gen, key, actualActivityMs)
		return false
	}
}

func (w *IdleWorker) isCurrentGeneration(gen uint64) bool {
	w.mu.Lock()
	defer w.mu.Unlock()
	return w.generation == gen && w.settings.enabled && !w.closed
}

func (w *IdleWorker) isBlacklisted(key string) bool {
	w.mu.Lock()
	defer w.mu.Unlock()
	_, ok := w.blacklisted[key]
	return ok
}

func (w *IdleWorker) blacklistSession(gen uint64, key string) {
	w.mu.Lock()
	defer w.mu.Unlock()
	if w.generation != gen {
		return
	}
	w.blacklisted[key] = struct{}{}
	delete(w.attempted, key)
}

func (w *IdleWorker) shouldSkipAttempt(key string, activityMillis int64) bool {
	w.mu.Lock()
	defer w.mu.Unlock()
	prevActivityMs, ok := w.attempted[key]
	return ok && prevActivityMs == activityMillis
}

func (w *IdleWorker) recordAttempt(gen uint64, key string, activityMillis int64) {
	w.mu.Lock()
	defer w.mu.Unlock()
	if w.generation != gen {
		return
	}
	w.attempted[key] = activityMillis
}

func (w *IdleWorker) pruneAttemptCache(gen uint64, cutoff time.Time) {
	cutoffMs := cutoff.UnixMilli()
	w.mu.Lock()
	defer w.mu.Unlock()
	if w.generation != gen {
		return
	}
	for k, activityMillis := range w.attempted {
		if activityMillis < cutoffMs {
			delete(w.attempted, k)
		}
	}
	if len(w.attempted) > maxTrackedIdleAttempts {
		clear(w.attempted)
	}
}

func sessionActivityTime(value session.Session) time.Time {
	stateValue, err := value.State().Get(sessioncatalog.ActivityTimeStateKey)
	if err != nil {
		return value.LastUpdateTime()
	}
	var millis int64
	switch typed := stateValue.(type) {
	case float64:
		millis = int64(typed)
	case int:
		millis = int64(typed)
	case int32:
		millis = int64(typed)
	case int64:
		millis = typed
	default:
		return value.LastUpdateTime()
	}
	if millis == 0 {
		return value.LastUpdateTime()
	}
	return time.UnixMilli(millis).UTC()
}

// computeObservedOverhead compares the last real model response (when it sits
// after the most recent compaction) against estBefore so dynamic prompt
// components such as workspace/skill declarations are reflected consistently in
// both budgetBefore and budgetAfter without inflating by hosted-search billing.
func computeObservedOverhead(sess session.Session, estBefore int) int {
	if sess == nil || sess.Events() == nil || estBefore <= 0 {
		return 0
	}
	events := sess.Events()
	for i := events.Len() - 1; i >= 0; i-- {
		ev := events.At(i)
		if ev == nil || ev.Partial {
			continue
		}
		if ev.Actions.Compaction != nil {
			// A compaction landed after the last model call; previous prompt
			// observations no longer describe the post-compaction prompt.
			return 0
		}
		if strings.HasPrefix(ev.InvocationID, "metadata-") {
			continue
		}
		if ev.Author == "user" {
			// A user turn happened after the last model response.
			return 0
		}
		var observedInput int64
		if est, ok := contracts.MetadataTokenCount(ev.CustomMetadata, contracts.EstimatedInputTokensMetadataKey); ok && est > 0 {
			observedInput = est
		} else if ev.UsageMetadata != nil && ev.UsageMetadata.PromptTokenCount > 0 {
			// Ignore raw prompt counts on hosted-search turns because providers
			// may report cumulative multi-step tokens rather than one prompt.
			if ev.CustomMetadata == nil || ev.CustomMetadata[contracts.HostedToolStatusesMetadataKey] == nil {
				observedInput = int64(ev.UsageMetadata.PromptTokenCount)
			}
		}
		if observedInput <= 0 {
			return 0
		}
		var replyOutput int64
		if ev.UsageMetadata != nil && ev.UsageMetadata.CandidatesTokenCount > 0 {
			replyOutput = int64(ev.UsageMetadata.CandidatesTokenCount)
		}
		observedNext := int(observedInput + replyOutput)
		overhead := observedNext - estBefore
		if overhead <= 0 {
			return 0
		}
		if overhead > maxObservedOverheadTokens {
			return maxObservedOverheadTokens
		}
		return overhead
	}
	return 0
}
