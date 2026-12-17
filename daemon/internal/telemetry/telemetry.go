// Package telemetry reports Tuka's LLM and tool telemetry to Volcengine
// APMPlus. Span names, metric names, attribute keys, and environment
// variables align with veadk-python's APMPlus exporter
// (veadk/tracing/telemetry/exporters/apmplus_exporter.py) so both stacks
// render in the same APMPlus AI observability dashboards.
//
// Traces: adk-go already creates invocation / invoke_agent / generate_content /
// execute_tool spans through the global OpenTelemetry tracer provider;
// Setup installs a provider that batch-exports them to APMPlus over OTLP
// gRPC with the x-byteapm-appkey header.
//
// Metrics: independent of ADK inference metrics, this package mirrors veadk's
// MeterUploader instruments (gen_ai.* and apmplus_* series) and records
// them from the model bridge and the agent tool callbacks.
package telemetry

import (
	"context"
	"fmt"
	"log/slog"
	"net/url"
	"os"
	"strings"

	"go.opentelemetry.io/otel"
	"go.opentelemetry.io/otel/attribute"
	"go.opentelemetry.io/otel/exporters/otlp/otlpmetric/otlpmetricgrpc"
	"go.opentelemetry.io/otel/exporters/otlp/otlptrace/otlptracegrpc"
	sdkmetric "go.opentelemetry.io/otel/sdk/metric"
	"go.opentelemetry.io/otel/sdk/resource"
	sdktrace "go.opentelemetry.io/otel/sdk/trace"
	"google.golang.org/grpc/credentials"
	"google.golang.org/grpc/credentials/insecure"
)

// Environment variables, identical to veadk-python's APMPlusConfig.
const (
	envEndpoint    = "OBSERVABILITY_OPENTELEMETRY_APMPLUS_ENDPOINT"
	envAPIKey      = "OBSERVABILITY_OPENTELEMETRY_APMPLUS_API_KEY"
	envServiceName = "OBSERVABILITY_OPENTELEMETRY_APMPLUS_SERVICE_NAME"
	envADKSchema   = "ADK_TELEMETRY_SCHEMA_VERSION_OPT_IN"
)

// Defaults mirror veadk.consts; production overrides them per region.
const (
	defaultEndpoint    = "http://apmplus-cn-beijing.volces.com:4317"
	defaultServiceName = "tuka"
)

// apmplusAuthHeader carries the APMPlus app key, as required by the
// APMPlus OTLP ingestion service.
const apmplusAuthHeader = "x-byteapm-appkey"

type Config struct {
	// Endpoint is the APMPlus OTLP gRPC endpoint, e.g.
	// http://apmplus-cn-shanghai.volces.com:4317.
	Endpoint string
	// APIKey is the APMPlus app key. Empty disables telemetry entirely.
	APIKey string
	// ServiceName is the service.name resource attribute shown in APMPlus.
	ServiceName string
}

func ConfigFromEnv() Config {
	cfg := Config{
		Endpoint:    strings.TrimSpace(os.Getenv(envEndpoint)),
		APIKey:      strings.TrimSpace(os.Getenv(envAPIKey)),
		ServiceName: strings.TrimSpace(os.Getenv(envServiceName)),
	}
	if cfg.Endpoint == "" {
		cfg.Endpoint = defaultEndpoint
	}
	if cfg.ServiceName == "" {
		cfg.ServiceName = defaultServiceName
	}
	return cfg
}

func (c Config) Enabled() bool { return c.APIKey != "" }

// Telemetry owns the SDK providers and the APMPlus metric instruments.
// Shutdown flushes pending spans and metrics.
type Telemetry struct {
	Metrics  *Metrics
	shutdown func(context.Context) error
}

// Setup installs the global tracer and meter providers exporting to
// APMPlus. It returns (nil, nil) when the config is disabled; observability
// must never prevent the server from starting.
func Setup(ctx context.Context, cfg Config, logger *slog.Logger) (*Telemetry, error) {
	if !cfg.Enabled() {
		return nil, nil
	}
	// ADK v2.7 changed its default span hierarchy and payload schema. Keep
	// APMPlus on the existing veadk-compatible contract until its migration is
	// validated separately. ADK supports this mode until at least 2027-03-31.
	// Like the global providers below, configure this once before any runs.
	if err := os.Setenv(envADKSchema, "otel_semconv_1_36"); err != nil {
		return nil, fmt.Errorf("configure ADK telemetry compatibility: %w", err)
	}
	endpoint, creds, err := grpcTarget(cfg.Endpoint)
	if err != nil {
		return nil, err
	}
	headers := map[string]string{apmplusAuthHeader: cfg.APIKey}
	res, err := resource.Merge(
		resource.Default(),
		resource.NewWithAttributes("", attribute.String("service.name", cfg.ServiceName)),
	)
	if err != nil {
		return nil, fmt.Errorf("build otel resource: %w", err)
	}

	traceExporter, err := otlptracegrpc.New(ctx,
		otlptracegrpc.WithEndpoint(endpoint),
		otlptracegrpc.WithTLSCredentials(creds),
		otlptracegrpc.WithHeaders(headers),
	)
	if err != nil {
		return nil, fmt.Errorf("create apmplus trace exporter: %w", err)
	}
	var exporter sdktrace.SpanExporter = traceExporter
	if !traceContent() {
		exporter = metadataExporter{traceExporter}
	}
	tracerProvider := sdktrace.NewTracerProvider(
		sdktrace.WithSpanProcessor(newSpanKindProcessor()),
		sdktrace.WithBatcher(exporter),
		sdktrace.WithResource(res),
	)

	metricExporter, err := otlpmetricgrpc.New(ctx,
		otlpmetricgrpc.WithEndpoint(endpoint),
		otlpmetricgrpc.WithTLSCredentials(creds),
		otlpmetricgrpc.WithHeaders(headers),
	)
	if err != nil {
		return nil, fmt.Errorf("create apmplus metric exporter: %w", err)
	}
	meterProvider := sdkmetric.NewMeterProvider(
		sdkmetric.WithReader(sdkmetric.NewPeriodicReader(metricExporter)),
		sdkmetric.WithResource(res),
	)

	otel.SetTracerProvider(tracerProvider)
	otel.SetMeterProvider(meterProvider)

	metrics, err := newMetrics(meterProvider.Meter("apmplus_meter"))
	if err != nil {
		return nil, err
	}
	logger.Info("APMPlus telemetry enabled",
		"endpoint", cfg.Endpoint, "service_name", cfg.ServiceName)
	return &Telemetry{
		Metrics: metrics,
		shutdown: func(ctx context.Context) error {
			err := tracerProvider.Shutdown(ctx)
			if metricErr := meterProvider.Shutdown(ctx); err == nil {
				err = metricErr
			}
			return err
		},
	}, nil
}

// Shutdown flushes and stops both providers.
func (t *Telemetry) Shutdown(ctx context.Context) {
	if t == nil || t.shutdown == nil {
		return
	}
	_ = t.shutdown(ctx)
}

// grpcTarget converts a veadk-style endpoint URL into a gRPC host:port
// target plus transport credentials. Plain http (or a bare host:port) maps
// to insecure credentials, matching veadk's insecure=True.
func grpcTarget(endpoint string) (string, credentials.TransportCredentials, error) {
	raw := strings.TrimSpace(endpoint)
	if raw == "" {
		return "", nil, fmt.Errorf("%s is empty", envEndpoint)
	}
	if !strings.Contains(raw, "://") {
		return raw, insecure.NewCredentials(), nil
	}
	parsed, err := url.Parse(raw)
	if err != nil || parsed.Host == "" {
		return "", nil, fmt.Errorf("invalid %s %q", envEndpoint, endpoint)
	}
	if parsed.Scheme == "https" {
		return parsed.Host, credentials.NewTLS(nil), nil
	}
	return parsed.Host, insecure.NewCredentials(), nil
}
