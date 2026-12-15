package usermemory

import (
	"go.opentelemetry.io/otel"
	"go.opentelemetry.io/otel/metric"
)

type metrics struct {
	conflicts     metric.Int64Counter
	readFailures  metric.Int64Counter
	snapshotBytes metric.Int64Histogram
}

func newMetrics() (metrics, error) {
	meter := otel.Meter("tuke.usermemory")
	var m metrics
	var err error
	if m.conflicts, err = meter.Int64Counter("tuke.memory.conflicts"); err != nil {
		return m, err
	}
	if m.readFailures, err = meter.Int64Counter("tuke.memory.read_failures"); err != nil {
		return m, err
	}
	m.snapshotBytes, err = meter.Int64Histogram("tuke.memory.snapshot.bytes", metric.WithUnit("By"))
	return m, err
}
