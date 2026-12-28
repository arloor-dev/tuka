//! Private, instance-scoped OpenTelemetry providers. No global subscriber
//! or process environment mutation. An empty APMPlus key disables export.
use super::*;
use opentelemetry::{
    Context, KeyValue as K,
    metrics::{Counter, Histogram, MeterProvider},
    trace::{Span, Status, TraceContextExt, Tracer, TracerProvider},
};
use opentelemetry_otlp::WithTonicConfig;
use opentelemetry_sdk::{
    Resource,
    metrics::SdkMeterProvider,
    trace::{SdkTracer, SdkTracerProvider},
};
use std::time::{Duration, Instant};
use tonic::{
    metadata::MetadataMap,
    transport::{ClientTlsConfig, Endpoint},
};
use tuka_runtime::{Hook, Request, RunContext, Signal, Stop, Tail, Usage, message::Content};
mod turn;
use turn::Turn;
struct Observer(Mutex<Turn>);

pub(super) struct Telemetry {
    provider: SdkTracerProvider,
    meter: SdkMeterProvider,
    tracer: SdkTracer,
    content: bool,
    count: Counter<u64>,
    failed: Counter<u64>,
    tokens: Histogram<u64>,
    tool_tokens: Histogram<f64>,
    duration: Histogram<f64>,
    latency: Histogram<f64>,
}

fn configured(name: &str) -> String {
    std::env::var(format!("OBSERVABILITY_OPENTELEMETRY_{name}"))
        .unwrap_or_default()
        .trim()
        .into()
}

impl Telemetry {
    pub(super) fn from_config(config: &Value) -> Option<Arc<Self>> {
        let key = configured("APMPLUS_API_KEY");
        let get = |env: &str, field: &str, default: &str| {
            if key.is_empty()
                && let Some(v) = config[field]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                return v.to_owned();
            }
            let v = configured(env);
            if v.is_empty() { default.to_owned() } else { v }
        };
        let secret = get("APMPLUS_API_KEY", "apiKey", "");
        if secret.is_empty() {
            return None;
        }
        let endpoint = get(
            "APMPLUS_ENDPOINT",
            "endpoint",
            "http://apmplus-cn-beijing.volces.com:4317",
        );
        let service = get("APMPLUS_SERVICE_NAME", "serviceName", "tuka");
        // Honor an explicit content opt-out in either location.
        let content = !configured("TRACE_CONTENT").eq_ignore_ascii_case("false")
            && config["traceContent"] != false;
        match Self::build(&endpoint, &secret, &service, content) {
            Ok(export) => Some(Arc::new(export)),
            Err(_) => {
                log::warn!("tukad: could not configure APMPlus export");
                None
            }
        }
    }
    fn build(endpoint: &str, secret: &str, service: &str, content: bool) -> Result<Self> {
        let raw = if endpoint.contains("://") {
            endpoint.to_owned()
        } else {
            format!("http://{endpoint}")
        };
        let url = url::Url::parse(&raw).map_err(|_| Error::Config)?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(Error::Config);
        }
        let mut target = Endpoint::from_shared(url.origin().ascii_serialization())
            .map_err(|_| Error::Config)?
            .timeout(Duration::from_secs(5))
            .connect_timeout(Duration::from_secs(5));
        if url.scheme() == "https" {
            target = target
                .tls_config(ClientTlsConfig::new().with_native_roots())
                .map_err(|_| Error::Config)?;
        }
        let channel = target.connect_lazy();
        let mut metadata = MetadataMap::new();
        let mut value =
            tonic::metadata::MetadataValue::try_from(secret).map_err(|_| Error::Config)?;
        value.set_sensitive(true);
        metadata.insert("x-byteapm-appkey", value);
        let span_exporter = opentelemetry_otlp::SpanExporter::builder()
            .with_tonic()
            .with_channel(channel.clone())
            .with_metadata(metadata.clone())
            .build()
            .map_err(|_| Error::Config)?;
        let metric_exporter = opentelemetry_otlp::MetricExporter::builder()
            .with_tonic()
            .with_channel(channel)
            .with_metadata(metadata)
            .build()
            .map_err(|_| Error::Config)?;
        let resource = Resource::builder()
            .with_service_name(service.to_owned())
            .build();
        let provider = SdkTracerProvider::builder()
            .with_batch_exporter(span_exporter)
            .with_resource(resource.clone())
            .build();
        let meter = SdkMeterProvider::builder()
            .with_periodic_exporter(metric_exporter)
            .with_resource(resource)
            .build();
        let tracer = provider.tracer("tuka");
        let m = meter.meter("apmplus_meter");
        let duration_bounds: Vec<_> = (0..14).map(|i| 0.01 * (1u32 << i) as f64).collect();
        let token_bounds: Vec<_> = (0..14).map(|i| (1u32 << (i * 2)) as f64).collect();
        Ok(Self {
            provider,
            meter,
            tracer,
            content,
            count: m.u64_counter("gen_ai.chat.count").build(),
            failed: m.u64_counter("gen_ai.chat_completions.exceptions").build(),
            tokens: m
                .u64_histogram("gen_ai.client.token.usage")
                .with_boundaries(token_bounds.clone())
                .build(),
            duration: m
                .f64_histogram("gen_ai.client.operation.duration")
                .with_unit("s")
                .with_boundaries(duration_bounds.clone())
                .build(),
            latency: m
                .f64_histogram("apmplus_span_latency")
                .with_unit("s")
                .with_boundaries(duration_bounds)
                .build(),
            tool_tokens: m
                .f64_histogram("apmplus_tool_token_usage")
                .with_boundaries(token_bounds)
                .build(),
        })
    }

    pub(super) async fn shutdown(self: Arc<Self>) {
        // Batch providers may drive gRPC through this runtime while flushing.
        let _ = tokio::task::spawn_blocking(move || {
            let _ = self.provider.shutdown_with_timeout(Duration::from_secs(5));
            let _ = self.meter.shutdown_with_timeout(Duration::from_secs(5));
        })
        .await;
    }
    pub(super) fn hook(
        self: &Arc<Self>,
        scope: &Scope,
        route: &tuka_runtime::Route,
        address: String,
        input: &str,
    ) -> Arc<dyn Hook> {
        Arc::new(Observer(Mutex::new(Turn::start(
            self.clone(),
            scope,
            route,
            address,
            input,
        ))))
    }
}

impl Host {
    pub fn start_telemetry(&self) {
        if let Some(settings) = &self.profiles().settings {
            self.telemetry
                .get_or_init(|| Telemetry::from_config(settings.telemetry()));
        }
    }
}
