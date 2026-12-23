//! Logs to stderr and, when `OTEL_EXPORTER_OTLP_ENDPOINT` (or
//! `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`) is set, traces over OTLP/HTTP to an OpenTelemetry
//! collector or Jaeger (`http://jaeger:4318`).
//!
//! The spans of a task: `task.queue` (server, cluster mode) → `task.run` (worker or server)
//! → `llm.turn` and `browser.actions` per step. [`traceparent`] and [`adopt`] carry a trace
//! from one process to another (W3C Trace Context).

use std::collections::HashMap;

use opentelemetry::trace::TracerProvider as _;
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::propagation::TraceContextPropagator;
use opentelemetry_sdk::trace::SdkTracerProvider;
use tracing_opentelemetry::OpenTelemetrySpanExt as _;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::Layer as _;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;

/// Keeps the trace exporter running; dropping it sends what is left.
pub struct Telemetry {
    provider: Option<SdkTracerProvider>,
}

impl Telemetry {
    /// Whether spans are exported.
    #[must_use]
    pub fn exporting(&self) -> bool {
        self.provider.is_some()
    }
}

impl Drop for Telemetry {
    fn drop(&mut self) {
        if let Some(p) = self.provider.take()
            && let Err(e) = p.shutdown()
        {
            eprintln!("warning: sending the last traces: {e}");
        }
    }
}

/// Whether the environment asks for traces.
#[must_use]
pub fn wanted() -> bool {
    [
        "OTEL_EXPORTER_OTLP_ENDPOINT",
        "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
    ]
    .iter()
    .any(|v| std::env::var(v).is_ok_and(|v| !v.trim().is_empty()))
}

fn filter(text: &str, quiet: &[&str]) -> EnvFilter {
    let mut filter = EnvFilter::new(text);
    for d in quiet {
        if let Ok(d) = d.parse() {
            filter = filter.add_directive(d);
        }
    }
    filter
}

/// Sets up logging (`RUST_LOG`, else `default_filter`, with `quiet` directives added) and,
/// when [`wanted`], trace export as `service` (`OTEL_SERVICE_NAME` wins). Traces have their
/// own filter, `RP_TRACE_FILTER` (default `info`), so quiet logs still give whole traces.
#[must_use]
pub fn init(service: &str, default_filter: &str, quiet: &[&str]) -> Telemetry {
    let logs = std::env::var("RUST_LOG")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| default_filter.to_owned());
    // Colours only on a terminal: container logs are read as plain text.
    let ansi = std::io::IsTerminal::is_terminal(&std::io::stderr())
        && std::env::var_os("NO_COLOR").is_none();
    let fmt = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_ansi(ansi)
        .with_filter(filter(&logs, quiet));
    let provider = if wanted() { exporter(service) } else { None };
    match &provider {
        Some(p) => {
            let traces = std::env::var("RP_TRACE_FILTER")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| "info".to_owned());
            let tracer = p.tracer(service.to_owned());
            tracing_subscriber::registry()
                .with(fmt)
                .with(
                    tracing_opentelemetry::layer()
                        .with_tracer(tracer)
                        .with_filter(filter(&traces, quiet)),
                )
                .init();
        }
        None => tracing_subscriber::registry().with(fmt).init(),
    }
    Telemetry { provider }
}

fn exporter(service: &str) -> Option<SdkTracerProvider> {
    let exporter = match opentelemetry_otlp::SpanExporter::builder()
        .with_http()
        .build()
    {
        Ok(e) => e,
        Err(e) => {
            eprintln!("warning: traces are off: {e}");
            return None;
        }
    };
    let name = std::env::var("OTEL_SERVICE_NAME")
        .ok()
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| service.to_owned());
    let provider = SdkTracerProvider::builder()
        .with_batch_exporter(exporter)
        .with_resource(
            Resource::builder()
                .with_service_name(name)
                .with_attribute(opentelemetry::KeyValue::new(
                    "service.version",
                    env!("CARGO_PKG_VERSION"),
                ))
                .build(),
        )
        .build();
    opentelemetry::global::set_text_map_propagator(TraceContextPropagator::new());
    Some(provider)
}

/// The W3C `traceparent` of the current span, if it is traced.
#[must_use]
pub fn traceparent() -> Option<String> {
    let cx = tracing::Span::current().context();
    let mut carrier: HashMap<String, String> = HashMap::new();
    opentelemetry::global::get_text_map_propagator(|p| p.inject_context(&cx, &mut carrier));
    carrier.remove("traceparent")
}

/// Makes `span` a child of the span `traceparent` names (from another process).
pub fn adopt(span: &tracing::Span, traceparent: &str) {
    let carrier: HashMap<String, String> =
        HashMap::from([("traceparent".to_owned(), traceparent.to_owned())]);
    let cx = opentelemetry::global::get_text_map_propagator(|p| p.extract(&carrier));
    let _ = span.set_parent(cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_a_tracer_nothing_is_carried() {
        // No propagator is set and no span is traced: no header, and adopting does nothing.
        assert_eq!(traceparent(), None);
        adopt(
            &tracing::Span::none(),
            "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
        );
    }
}
