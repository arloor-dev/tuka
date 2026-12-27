package sessionrun

import (
	"context"
	"time"

	"go.opentelemetry.io/otel"
	"go.opentelemetry.io/otel/attribute"
	"go.opentelemetry.io/otel/metric"
)

// Only fixed lifecycle names. No user, session, provider or payload dimensions.
var (
	meter          = otel.Meter("github.com/arloor/tuka/daemon/internal/sessionrun")
	latency, _     = meter.Float64Histogram("tuka.session_run.duration", metric.WithUnit("s"), metric.WithExplicitBucketBoundaries(.0001, .0005, .001, .002, .005, .01, .025, .05, .1, .25, .5, 1, 5, 30, 60, 300))
	transitions, _ = meter.Int64Counter("tuka.session_run.transitions")
)

func duration(ctx context.Context, stage string, elapsed time.Duration) {
	if latency != nil && elapsed >= 0 {
		latency.Record(ctx, elapsed.Seconds(), metric.WithAttributes(attribute.String("stage", stage)))
	}
}
func count(ctx context.Context, event string, n int64) {
	if transitions != nil && n > 0 {
		transitions.Add(ctx, n, metric.WithAttributes(attribute.String("event", event)))
	}
}
func StreamReset(ctx context.Context) { count(ctx, "stream_reset", 1) }
func (s StreamState) InputVisible(ctx context.Context) {
	if s.Committed > 0 {
		duration(ctx, "input_to_sse", time.Since(time.UnixMilli(s.Committed)))
	}
}
