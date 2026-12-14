package usermemory

import (
	"context"
	"errors"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"go.opentelemetry.io/otel"
	"go.opentelemetry.io/otel/attribute"
	"go.opentelemetry.io/otel/metric"
)

type extractionError struct {
	reason string
	err    error
}

func (e *extractionError) Error() string { return e.reason }
func (e *extractionError) Unwrap() error { return e.err }

func classifyExtractionReason(err error) string {
	if err == nil {
		return ""
	}
	code := contracts.CodeOf(err)
	switch {
	case errors.Is(err, context.DeadlineExceeded), code == contracts.ErrTimeout:
		return "timeout"
	case errors.Is(err, context.Canceled), code == contracts.ErrCancelled:
		return "canceled"
	case code == contracts.ErrOutputLimit:
		return "output_too_large"
	case code == contracts.ErrRateLimited:
		return "rate_limited"
	}
	var classified *extractionError
	if errors.As(err, &classified) {
		return classified.reason
	}
	var trivial *trivialInput
	if errors.As(err, &trivial) {
		return "trivial_input"
	}
	return "unknown"
}

func (s *Service) recordExtraction(ctx context.Context, status, reason string, jobs, pending int, started time.Time) {
	s.metrics.extractions.Add(ctx, 1, metric.WithAttributes(attribute.String("status", status), attribute.String("reason", reason)))
	if status == "conflict" {
		s.metrics.conflicts.Add(ctx, 1)
	}
	args := []any{"status", status, "reason", reason, "jobs", jobs, "pending", pending, "duration", time.Since(started)}
	if status == "completed" || status == "skipped" {
		s.cfg.Logger.Info("memory extraction", args...)
	} else {
		s.cfg.Logger.Warn("memory extraction", args...)
	}
}

func (s *Service) recordConsolidation(ctx context.Context, trigger, status, reason string, started time.Time) {
	s.metrics.consolidations.Add(ctx, 1, metric.WithAttributes(
		attribute.String("trigger", trigger),
		attribute.String("status", status),
		attribute.String("reason", reason),
	))
	s.metrics.consolidationLatency.Record(ctx, time.Since(started).Seconds())
	args := []any{"trigger", trigger, "status", status, "reason", reason, "duration", time.Since(started)}
	if status == "completed" || status == "noop" || status == "rolled_back" {
		s.cfg.Logger.Info("memory consolidation", args...)
	} else {
		s.cfg.Logger.Warn("memory consolidation", args...)
	}
}

type metrics struct {
	backlog              metric.Int64Gauge
	extractions          metric.Int64Counter
	consolidations       metric.Int64Counter
	conflicts            metric.Int64Counter
	readFailures         metric.Int64Counter
	latency              metric.Float64Histogram
	consolidationLatency metric.Float64Histogram
	snapshotBytes        metric.Int64Histogram
}

func newMetrics() (metrics, error) {
	meter := otel.Meter("tuke.usermemory")
	var m metrics
	var err error
	if m.backlog, err = meter.Int64Gauge("tuke.memory.pending_jobs"); err != nil {
		return m, err
	}
	if m.extractions, err = meter.Int64Counter("tuke.memory.extractions"); err != nil {
		return m, err
	}
	if m.consolidations, err = meter.Int64Counter("tuke.memory.consolidations"); err != nil {
		return m, err
	}
	if m.conflicts, err = meter.Int64Counter("tuke.memory.conflicts"); err != nil {
		return m, err
	}
	if m.readFailures, err = meter.Int64Counter("tuke.memory.read_failures"); err != nil {
		return m, err
	}
	if m.latency, err = meter.Float64Histogram("tuke.memory.extraction.duration", metric.WithUnit("s")); err != nil {
		return m, err
	}
	if m.consolidationLatency, err = meter.Float64Histogram("tuke.memory.consolidation.duration", metric.WithUnit("s")); err != nil {
		return m, err
	}
	m.snapshotBytes, err = meter.Int64Histogram("tuke.memory.snapshot.bytes", metric.WithUnit("By"))
	return m, err
}
