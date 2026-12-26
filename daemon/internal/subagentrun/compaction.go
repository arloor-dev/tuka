package subagentrun

import (
	"context"
	"errors"
	"iter"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/google/uuid"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	"google.golang.org/adk/v2/tuka/compactionbridge"
	"google.golang.org/genai"
)

type CompactionEvent struct {
	AttemptID    string
	Status       string
	EventID      string
	SummaryText  string
	BudgetBefore int
	BudgetAfter  int
	Threshold    int
	EventCount   int
	Err          string
}

type CompactionOptions struct {
	Config   *compaction.Config
	Estimate func(context.Context, *model.LLMRequest) (int, error)
	OnEvent  func(CompactionEvent)
	OnUsage  func(*genai.GenerateContentResponseUsageMetadata)
}

// BindModel freezes the underlying model choice even when compaction is disabled.
func (o *CompactionOptions) BindModel(ctx context.Context, llm model.LLM, maxOutput int32) context.Context {
	if b, ok := llm.(interface {
		BindWorker(context.Context, int32, int) (context.Context, int)
	}); ok {
		if o == nil || o.Config == nil {
			ctx, _ = b.BindWorker(ctx, maxOutput, 0)
			return ctx
		}
		snapshot := *o.Config
		ctx, snapshot.TokenThreshold = b.BindWorker(ctx, maxOutput, snapshot.TokenThreshold)
		o.Config = &snapshot
	}
	return ctx
}

func NewAutomationRunner(cfg llmagent.Config, sessions session.Service, opts *CompactionOptions) (*runner.Runner, error) {
	var compactionCfg *compaction.Config
	if opts != nil && opts.Config != nil && opts.Config.Summarizer != nil && opts.Estimate != nil && opts.Config.TokenThreshold > 0 {
		cfgCopy := *opts.Config
		cfgCopy.Summarizer = WithSummaryUsage(cfgCopy.Summarizer, opts.OnUsage)
		compactionCfg = compactionbridge.RunnerConfig(&cfgCopy)
		cfg.Model = &compactingModel{LLM: cfg.Model, options: opts, beforeModel: cfg.BeforeModelCallbacks}
		cfg.BeforeModelCallbacks = nil
	}
	a, err := llmagent.New(cfg)
	if err != nil {
		return nil, err
	}
	return runner.New(runner.Config{AppName: cfg.Name, Agent: a, SessionService: sessions, Compaction: compactionCfg})
}

func maybeCompactBeforeModel(
	ctx context.Context, req *model.LLMRequest, threshold int,
	estimate func(context.Context, *model.LLMRequest) (int, error), notify func(CompactionEvent),
) {
	budget, err := estimate(ctx, req)
	if err != nil {
		return
	}
	if budget < threshold {
		compactionbridge.Compact(ctx, req, budget, threshold)
		return
	}
	event := CompactionEvent{BudgetBefore: budget, Threshold: threshold}
	result := compactionbridge.CompactWithHooks(ctx, req, budget, threshold, compactionbridge.Hooks{
		OnStart: func(eventCount int) {
			event.AttemptID = uuid.NewString()
			event.Status = contracts.CompactionStatusCompacting
			event.EventCount = eventCount
			if notify != nil {
				notify(event)
			}
		},
	})
	recovered := false
	if result.Compacted {
		event.Status = contracts.CompactionStatusCompleted
		event.EventID, event.SummaryText = result.EventID, result.SummaryText
		if budgetAfter, err := estimate(ctx, req); err == nil {
			event.BudgetAfter = budgetAfter
			recovered = budgetAfter < threshold
		}
	} else if result.Started {
		event.Status = contracts.CompactionStatusFailed
		event.Err = "no compaction summary was persisted"
		if result.Discarded {
			event.Err = "compaction summary discarded"
		} else if result.Err != nil {
			event.Err = result.Err.Error()
		}
		if result.RetryLimitReached {
			event.Err += " (retry limit reached)"
		}
	} else {
		return
	}
	if notify != nil {
		notify(event)
	}
	if recovered {
		compactionbridge.Compact(ctx, req, event.BudgetAfter, threshold)
	}
}

// WithSummaryUsage accounts for local compaction calls outside the agent's model stream.
func WithSummaryUsage(s compaction.Summarizer, record func(*genai.GenerateContentResponseUsageMetadata)) compaction.Summarizer {
	return usageSummarizer{Summarizer: s, onUsage: record}
}

type usageSummarizer struct {
	compaction.Summarizer
	onUsage func(*genai.GenerateContentResponseUsageMetadata)
}

func (s usageSummarizer) SummarizeEvents(ctx context.Context, events []*session.Event) (compaction.SummarizeResult, error) {
	result, err := s.Summarizer.SummarizeEvents(ctx, events)
	if result.Usage != nil && s.onUsage != nil {
		s.onUsage(result.Usage)
	}
	return result, err
}

type compactingModel struct {
	model.LLM
	options     *CompactionOptions
	beforeModel []llmagent.BeforeModelCallback
}

func (m *compactingModel) GenerateContent(ctx context.Context, req *model.LLMRequest, stream bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		maybeCompactBeforeModel(ctx, req, m.options.Config.TokenThreshold, m.options.Estimate, m.options.OnEvent)
		if err := ctx.Err(); err != nil {
			yield(nil, err)
			return
		}
		if len(m.beforeModel) != 0 {
			// Inject steering and images only after compaction, never into the summary.
			ic, ok := ctx.(agent.InvocationContext)
			if !ok {
				yield(nil, errors.New("automation model missing invocation context"))
				return
			}
			callbackCtx := agent.NewCallbackContext(ic, &session.EventActions{})
			for _, before := range m.beforeModel {
				if response, err := before(callbackCtx, req); response != nil || err != nil {
					yield(response, err)
					return
				}
			}
		}
		m.LLM.GenerateContent(ctx, req, stream)(yield)
	}
}
