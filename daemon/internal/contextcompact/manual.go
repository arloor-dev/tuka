package contextcompact

import (
	"context"
	"errors"
	"log/slog"
	"strings"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tuka/compactionbridge"
)

var (
	ErrNoCompactionSavings       = errors.New("compaction would not reduce token usage")
	ErrNothingToCompact          = errors.New("nothing to compact")
	ErrCompactionUnavailable     = errors.New("compaction unavailable for session model")
	ErrPendingInteractiveRequest = errors.New("session has pending interactive request")
)

// ManualCompactorConfig wires user-initiated on-demand context compaction.
type ManualCompactorConfig struct {
	Sessions        session.Service
	ResolveModel    func(context.Context, session.Session) (IdleModelTarget, bool)
	ShouldSkipEvent func(*session.Event) bool
	Logger          *slog.Logger
}

// ManualCompactionPlan holds the synchronously validated session snapshot and
// model target ready to execute a manual compaction run.
type ManualCompactionPlan struct {
	Session      session.Session
	Target       IdleModelTarget
	BudgetBefore int
	Overhead     int
	EventCount   int
}

// ManualCompactionResult reports the outcome of one manual compaction run.
type ManualCompactionResult struct {
	Compacted    bool
	Declined     bool
	Raced        bool
	EventID      string
	SummaryText  string
	BudgetBefore int
	BudgetAfter  int
	EventCount   int
	Err          error
}

// ManualCompactor executes explicit user-triggered context compaction on an
// idle session, rewriting all uncovered dialogue history into a single
// checkpoint (EventRetentionSize = 0).
type ManualCompactor struct {
	cfg ManualCompactorConfig
}

func NewManualCompactor(cfg ManualCompactorConfig) *ManualCompactor {
	if cfg.Logger == nil {
		cfg.Logger = slog.Default()
	}
	return &ManualCompactor{cfg: cfg}
}

func (m *ManualCompactor) shouldSkip(ev *session.Event) bool {
	if ev == nil || ev.Partial || ev.Actions.Compaction != nil {
		return true
	}
	if strings.HasPrefix(ev.InvocationID, "metadata-") {
		return true
	}
	if m.cfg.ShouldSkipEvent != nil && m.cfg.ShouldSkipEvent(ev) {
		return true
	}
	hasContent := (ev.Content != nil && len(ev.Content.Parts) > 0) ||
		ev.InputTranscription != nil || ev.OutputTranscription != nil
	return !hasContent
}

// HasCompactableHistory is a read-only hint. Do not resolve models or estimate
// tokens on the session detail path. A previous checkpoint may retain raw turns.
func (m *ManualCompactor) HasCompactableHistory(sess session.Session) bool {
	effective := compactionbridge.EffectiveEvents(sess)
	if compactionbridge.HasPendingInteractiveRequest(effective) {
		return false
	}
	for _, ev := range effective {
		if !m.shouldSkip(ev) {
			return true
		}
	}
	return false
}

// Prepare synchronously checks whether sess can be compacted right now and
// estimates the pre-compaction token budget without invoking the summarizer LLM.
func (m *ManualCompactor) Prepare(ctx context.Context, sess session.Session) (ManualCompactionPlan, error) {
	if m == nil || m.cfg.Sessions == nil || m.cfg.ResolveModel == nil {
		return ManualCompactionPlan{}, ErrCompactionUnavailable
	}
	if sess == nil {
		return ManualCompactionPlan{}, ErrNothingToCompact
	}
	effective := compactionbridge.EffectiveEvents(sess)
	if compactionbridge.HasPendingInteractiveRequest(effective) {
		return ManualCompactionPlan{}, ErrPendingInteractiveRequest
	}
	uncoveredCount := 0
	for _, ev := range effective {
		if !m.shouldSkip(ev) {
			uncoveredCount++
		}
	}
	if uncoveredCount == 0 {
		return ManualCompactionPlan{}, ErrNothingToCompact
	}
	target, ok := m.cfg.ResolveModel(ctx, sess)
	if !ok || target.Summarizer == nil {
		return ManualCompactionPlan{}, ErrCompactionUnavailable
	}

	var (
		budgetBefore int
		overhead     int
	)
	if target.Estimate != nil {
		if estBefore, err := target.Estimate(ctx, effective); err == nil && estBefore > 0 {
			overhead = computeObservedOverhead(sess, estBefore)
			budgetBefore = estBefore + overhead
		}
	}
	return ManualCompactionPlan{
		Session:      sess,
		Target:       target,
		BudgetBefore: budgetBefore,
		Overhead:     overhead,
		EventCount:   uncoveredCount,
	}, nil
}

// Execute runs the summarizer and persists the resulting compaction checkpoint.
// Callers must hold the session's run reservation for the duration of Execute
// so no concurrent turns or rollbacks can mutate the session.
func (m *ManualCompactor) Execute(ctx context.Context, plan ManualCompactionPlan) ManualCompactionResult {
	if m == nil || m.cfg.Sessions == nil || plan.Session == nil || plan.Target.Summarizer == nil {
		return ManualCompactionResult{Err: ErrCompactionUnavailable}
	}
	runCtx := ctx
	if plan.Target.BindSummary != nil {
		runCtx = plan.Target.BindSummary(runCtx)
	}
	var (
		budgetAfter    int
		uncoveredCount = plan.EventCount
	)
	res := compactionbridge.CompactIdle(runCtx, compactionbridge.IdleOptions{
		Sessions:           m.cfg.Sessions,
		Session:            plan.Session,
		Summarizer:         plan.Target.Summarizer,
		EventRetentionSize: 0,
		ShouldSkipEvent:    m.shouldSkip,
		ShouldSummarize: func(_ []*session.Event, uncovered []*session.Event) bool {
			uncoveredCount = len(uncovered)
			return uncoveredCount > 0
		},
		PrepareCommit: func(_ session.Session, _ *session.Event, effectiveAfter []*session.Event) (map[string]any, bool) {
			if runCtx.Err() != nil {
				return nil, false
			}
			if plan.Target.Estimate != nil {
				if estAfter, err := plan.Target.Estimate(runCtx, effectiveAfter); err == nil && estAfter > 0 {
					budgetAfter = estAfter + plan.Overhead
					if plan.BudgetBefore > 0 && budgetAfter >= plan.BudgetBefore {
						return nil, false
					}
				}
			}
			record := map[string]any{
				"trigger": contracts.CompactionTriggerManual,
			}
			if plan.BudgetBefore > 0 {
				record["budget_before"] = plan.BudgetBefore
			}
			if budgetAfter > 0 {
				record["budget_after"] = budgetAfter
			}
			if uncoveredCount > 0 {
				record["event_count"] = uncoveredCount
			}
			return map[string]any{
				contracts.CompactionRecordMetadataKey: record,
			}, true
		},
	})

	out := ManualCompactionResult{
		Compacted:    res.Compacted,
		Declined:     res.Declined,
		Raced:        res.Raced,
		EventID:      res.EventID,
		SummaryText:  res.SummaryText,
		BudgetBefore: plan.BudgetBefore,
		BudgetAfter:  budgetAfter,
		EventCount:   uncoveredCount,
		Err:          res.Err,
	}
	if res.EventCount > 0 {
		out.EventCount = res.EventCount
	}
	if out.Declined && plan.BudgetBefore > 0 && budgetAfter >= plan.BudgetBefore {
		out.Err = ErrNoCompactionSavings
	}
	if out.Compacted {
		m.cfg.Logger.Info("manual context compaction completed",
			"session_id", plan.Session.ID(),
			"provider", plan.Target.Provider,
			"budget_before", out.BudgetBefore,
			"budget_after", out.BudgetAfter,
			"event_count", out.EventCount)
	} else if !out.Declined && out.Err != nil && runCtx.Err() == nil {
		m.cfg.Logger.Warn("manual context compaction failed",
			"session_id", plan.Session.ID(),
			"provider", plan.Target.Provider,
			"error", out.Err)
	}
	return out
}
