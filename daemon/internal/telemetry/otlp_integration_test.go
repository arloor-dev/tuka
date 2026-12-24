package telemetry

import (
	"context"
	"errors"
	"io"
	"log/slog"
	"net"
	"os"
	"os/exec"
	"strings"
	"sync"
	"testing"
	"time"

	"go.opentelemetry.io/otel"
	"go.opentelemetry.io/otel/attribute"
	"go.opentelemetry.io/otel/codes"
	sdkmetric "go.opentelemetry.io/otel/sdk/metric"
	sdktrace "go.opentelemetry.io/otel/sdk/trace"
	"go.opentelemetry.io/otel/trace"
	collectormetrics "go.opentelemetry.io/proto/otlp/collector/metrics/v1"
	collectortrace "go.opentelemetry.io/proto/otlp/collector/trace/v1"
	metricsv1 "go.opentelemetry.io/proto/otlp/metrics/v1"
	resourcev1 "go.opentelemetry.io/proto/otlp/resource/v1"
	tracev1 "go.opentelemetry.io/proto/otlp/trace/v1"
	"google.golang.org/grpc"
	"google.golang.org/grpc/metadata"

	"github.com/arloor/tuka/daemon/internal/contracts"
)

// traceSink and metricSink are local OTLP gRPC receivers capturing exported
// spans, metrics, and request metadata for assertions.
type traceSink struct {
	collectortrace.UnimplementedTraceServiceServer

	mu      sync.Mutex
	spans   []*tracev1.ResourceSpans
	appKeys []string
}

func (s *traceSink) Export(ctx context.Context, req *collectortrace.ExportTraceServiceRequest) (*collectortrace.ExportTraceServiceResponse, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.spans = append(s.spans, req.ResourceSpans...)
	if md, ok := metadata.FromIncomingContext(ctx); ok {
		s.appKeys = append(s.appKeys, md.Get(apmplusAuthHeader)...)
	}
	return &collectortrace.ExportTraceServiceResponse{}, nil
}

type metricSink struct {
	collectormetrics.UnimplementedMetricsServiceServer

	mu      sync.Mutex
	metrics []*metricsv1.ResourceMetrics
	appKeys []string
}

func (s *metricSink) Export(ctx context.Context, req *collectormetrics.ExportMetricsServiceRequest) (*collectormetrics.ExportMetricsServiceResponse, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.metrics = append(s.metrics, req.ResourceMetrics...)
	if md, ok := metadata.FromIncomingContext(ctx); ok {
		s.appKeys = append(s.appKeys, md.Get(apmplusAuthHeader)...)
	}
	return &collectormetrics.ExportMetricsServiceResponse{}, nil
}

func resourceServiceName(res *resourcev1.Resource) string {
	if res == nil {
		return ""
	}
	for _, attr := range res.Attributes {
		if attr.Key == "service.name" {
			return attr.Value.GetStringValue()
		}
	}
	return ""
}

func testLogger() *slog.Logger {
	return slog.New(slog.NewTextHandler(io.Discard, nil))
}

func TestSetupExportsToAPMPlusEndpoint(t *testing.T) {
	// ADK caches its tracer and capture mode at process initialization. Run
	// each combination in a fresh process with the actual environment parser.
	if os.Getenv("TUKA_TEST_OTLP_CHILD") == "" {
		for _, pair := range [][2]string{{"true", "false"}, {"false", "SPAN_AND_EVENT"}} {
			t.Run(pair[0], func(t *testing.T) {
				cmd := exec.CommandContext(t.Context(), os.Args[0], "-test.run=^TestSetupExportsToAPMPlusEndpoint$")
				cmd.Env = append(os.Environ(), "TUKA_TEST_OTLP_CHILD=1", envTraceContent+"="+pair[0], "OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT="+pair[1])
				if out, err := cmd.CombinedOutput(); err != nil {
					t.Fatalf("OTLP: %v: %s", err, out)
				}
			})
		}
		return
	}
	// Start with ADK's new default; Setup must retain Tuka's existing format.
	t.Setenv(envADKSchema, "otel_semconv_1_44")
	previousTracer, previousMeter := otel.GetTracerProvider(), otel.GetMeterProvider()
	t.Cleanup(func() {
		otel.SetTracerProvider(previousTracer)
		otel.SetMeterProvider(previousMeter)
	})
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	traces := &traceSink{}
	metricsSink := &metricSink{}
	grpcServer := grpc.NewServer()
	collectortrace.RegisterTraceServiceServer(grpcServer, traces)
	collectormetrics.RegisterMetricsServiceServer(grpcServer, metricsSink)
	go func() { _ = grpcServer.Serve(listener) }()
	defer grpcServer.Stop()

	tele, err := Setup(context.Background(), Config{
		Endpoint:    "http://" + listener.Addr().String(),
		APIKey:      "test-app-key",
		ServiceName: "tuka-test",
	}, testLogger())
	if err != nil {
		t.Fatal(err)
	}
	if tele == nil || tele.Metrics == nil {
		t.Fatal("telemetry must be enabled with an API key")
	}
	defer tele.Shutdown(context.Background())
	runADKTelemetryFixture(t, tele)

	_, span := otel.Tracer("test").Start(context.Background(), "generate_content fixture")
	span.SetAttributes(attribute.String("gen_ai.tool.call.arguments", "args-canary"))
	span.RecordError(errors.New("exception-canary"), trace.WithStackTrace(true))
	span.SetStatus(codes.Error, "status-canary")
	span.End()
	tele.Metrics.RecordLLMCall("deepseek", "https://api.deepseek.com", "deepseek-v4-flash", true,
		contracts.TokenUsage{
			InputTokens: 9, InputUncachedTokens: 5, OutputTokens: 4,
			CacheReadTokens: 4, CacheWriteTokens: 3, TotalTokens: 13,
		}, contracts.LLMCallDiagnostics{ProtocolAnomalies: map[string]int64{
			"duplicate_function_call_id": 1,
		}}, 1.25, nil)
	tele.Metrics.RecordToolCall("web_search", 0.5, 100, 200)

	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	if err := otel.GetTracerProvider().(*sdktrace.TracerProvider).ForceFlush(ctx); err != nil {
		t.Fatalf("flush traces: %v", err)
	}
	if err := otel.GetMeterProvider().(*sdkmetric.MeterProvider).ForceFlush(ctx); err != nil {
		t.Fatalf("flush metrics: %v", err)
	}
	tele.Shutdown(ctx)

	traces.mu.Lock()
	defer traces.mu.Unlock()
	if len(traces.spans) == 0 {
		t.Fatal("no spans exported")
	}
	var foundSpan bool
	for _, rs := range traces.spans {
		if !traceContent() {
			raw := rs.String()
			for _, marker := range []string{"steer-input-canary", "args-canary", "exception-canary", "status-canary", "exception.stacktrace"} {
				if strings.Contains(raw, marker) {
					t.Fatalf("OTLP leaked %s while content disabled", marker)
				}
			}
		}
		if got := resourceServiceName(rs.Resource); got != "tuka-test" {
			t.Fatalf("span resource service.name = %q", got)
		}
		for _, ss := range rs.ScopeSpans {
			for _, sp := range ss.Spans {
				if sp.Name == "generate_content fixture" {
					foundSpan = true
				}
			}
		}
	}
	if !foundSpan {
		t.Fatal("test span not exported")
	}
	assertADKTelemetryCompatibility(t, traces.spans)
	if len(traces.appKeys) == 0 {
		t.Fatal("trace export carried no app key header")
	}
	for _, key := range traces.appKeys {
		if key != "test-app-key" {
			t.Fatalf("trace %s = %q", apmplusAuthHeader, key)
		}
	}

	metricsSink.mu.Lock()
	defer metricsSink.mu.Unlock()
	if len(metricsSink.metrics) == 0 {
		t.Fatal("no metrics exported")
	}
	names := map[string]bool{}
	tokenTypes := map[string]bool{}
	protocolAnomalyTypes := map[string]bool{}
	for _, rm := range metricsSink.metrics {
		if got := resourceServiceName(rm.Resource); got != "tuka-test" {
			t.Fatalf("metric resource service.name = %q", got)
		}
		for _, sm := range rm.ScopeMetrics {
			for _, m := range sm.Metrics {
				names[m.Name] = true
				if m.Name == metricLLMTokenUsage {
					for _, point := range m.GetHistogram().DataPoints {
						for _, attr := range point.Attributes {
							if attr.Key == "gen_ai_token_type" {
								tokenTypes[attr.Value.GetStringValue()] = true
							}
						}
					}
				}
				if m.Name == metricLLMProtocolAnomalies {
					for _, point := range m.GetSum().DataPoints {
						for _, attr := range point.Attributes {
							if attr.Key == "gen_ai_protocol_anomaly_type" {
								protocolAnomalyTypes[attr.Value.GetStringValue()] = true
							}
						}
					}
				}
			}
		}
	}
	if !protocolAnomalyTypes["duplicate_function_call_id"] {
		t.Fatalf("protocol anomaly metric missing duplicate call id type; got %v", protocolAnomalyTypes)
	}
	for _, want := range []string{"input", "output", "uncached_input", "cache_read_input", "cache_write_input"} {
		if !tokenTypes[want] {
			t.Fatalf("token usage type %q not exported; got %v", want, tokenTypes)
		}
	}
	for _, want := range []string{
		metricLLMChatCount, metricLLMTokenUsage, metricLLMOperationDuration,
		metricLLMProtocolAnomalies, metricAPMPlusSpanLatency, metricAPMPlusToolTokenUsage,
	} {
		if !names[want] {
			t.Fatalf("metric %q not exported; got %v", want, names)
		}
	}
	if len(metricsSink.appKeys) == 0 {
		t.Fatal("metric export carried no app key header")
	}
	for _, key := range metricsSink.appKeys {
		if key != "test-app-key" {
			t.Fatalf("metric %s = %q", apmplusAuthHeader, key)
		}
	}
}

func TestSetupDisabledWithoutAPIKey(t *testing.T) {
	tele, err := Setup(context.Background(), Config{Endpoint: "http://127.0.0.1:4317"}, testLogger())
	if err != nil {
		t.Fatal(err)
	}
	if tele != nil {
		t.Fatal("telemetry must be disabled without an API key")
	}
}
