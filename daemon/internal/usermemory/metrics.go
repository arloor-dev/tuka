package usermemory

import (
	"go.opentelemetry.io/otel"
	"go.opentelemetry.io/otel/metric"
)

type metrics struct {
	backlog       metric.Int64Gauge
	extractions   metric.Int64Counter
	conflicts     metric.Int64Counter
	readFailures  metric.Int64Counter
	latency       metric.Float64Histogram
	snapshotBytes metric.Int64Histogram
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
	if m.conflicts, err = meter.Int64Counter("tuke.memory.conflicts"); err != nil {
		return m, err
	}
	if m.readFailures, err = meter.Int64Counter("tuke.memory.read_failures"); err != nil {
		return m, err
	}
	if m.latency, err = meter.Float64Histogram("tuke.memory.extraction.duration", metric.WithUnit("s")); err != nil {
		return m, err
	}
	m.snapshotBytes, err = meter.Int64Histogram("tuke.memory.snapshot.bytes", metric.WithUnit("By"))
	return m, err
}
