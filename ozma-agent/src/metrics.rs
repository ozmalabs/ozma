//! Prometheus metrics registry, system metrics collection, and scrape endpoint.
//!
//! Exposes a `/metrics` endpoint on a dedicated port so Prometheus can scrape
//! the agent without going through the main API server.

use anyhow::Result;
use axum::{routing::get, Router};
use serde::Serialize;
use std::io::Read;

const MAX_PROC_UPTIME_BYTES: u64 = 256;

/// Point-in-time system metrics snapshot pushed to Connect.
#[allow(dead_code)]
#[derive(Debug, Serialize)]
pub struct SystemMetrics {
    pub cpu_percent: f32,
    pub mem_used_bytes: u64,
    pub mem_total_bytes: u64,
    pub uptime_secs: u64,
}

/// Collect a current system metrics snapshot.
#[allow(dead_code)]
pub fn collect() -> SystemMetrics {
    // Best-effort: read from /proc; return zeros if unavailable.
    let uptime_secs = std::fs::File::open("/proc/uptime")
        .ok()
        .and_then(|file| {
            let mut bytes = Vec::new();
            file.take(MAX_PROC_UPTIME_BYTES + 1)
                .read_to_end(&mut bytes)
                .ok()?;
            (bytes.len() as u64 <= MAX_PROC_UPTIME_BYTES)
                .then(|| String::from_utf8(bytes).ok())
                .flatten()
        })
        .and_then(|text| parse_uptime_secs(&text))
        .unwrap_or(0);

    SystemMetrics {
        cpu_percent: 0.0,
        mem_used_bytes: 0,
        mem_total_bytes: 0,
        uptime_secs,
    }
}

fn parse_uptime_secs(text: &str) -> Option<u64> {
    text.split_whitespace()
        .next()
        .and_then(|value| value.parse::<f64>().ok())
        .map(|value| value as u64)
}

#[cfg(unix)]
use prometheus::process_collector::ProcessCollector;
use prometheus::{Encoder, IntGauge, Registry, TextEncoder};
use std::sync::Arc;
use tracing::info;

/// Maximum Prometheus exposition response retained in memory and returned to
/// a scraper. A malformed or unexpectedly large registry must fail closed
/// rather than allowing the scrape endpoint to grow without bound.
const MAX_METRICS_RESPONSE_BYTES: usize = 1024 * 1024;

/// Build a Prometheus registry pre-populated with agent and process metrics.
pub fn build_registry() -> Arc<Registry> {
    let registry = Registry::new();
    let up = IntGauge::new(
        "ozma_agent_up",
        "Whether the Ozma agent metrics endpoint is up",
    )
    .expect("ozma_agent_up gauge");
    up.set(1);
    registry.register(Box::new(up)).ok();
    #[cfg(unix)]
    {
        let pc = ProcessCollector::for_self();
        registry.register(Box::new(pc)).ok();
    }
    Arc::new(registry)
}

/// Axum handler: render all metrics as Prometheus text exposition format.
async fn scrape(
    axum::extract::State(registry): axum::extract::State<Arc<Registry>>,
) -> axum::response::Response<String> {
    let encoder = TextEncoder::new();
    let mut buf = Vec::new();
    encoder
        .encode(&registry.gather(), &mut buf)
        .unwrap_or_default();
    if buf.len() > MAX_METRICS_RESPONSE_BYTES {
        return axum::response::Response::builder()
            .status(axum::http::StatusCode::INTERNAL_SERVER_ERROR)
            .header("Content-Type", "text/plain; charset=utf-8")
            .body(format!(
                "metrics response exceeds {MAX_METRICS_RESPONSE_BYTES}-byte limit"
            ))
            .expect("valid metrics error response");
    }
    axum::response::Response::builder()
        .header("Content-Type", encoder.format_type())
        .body(String::from_utf8_lossy(&buf).into_owned())
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::MAX_METRICS_RESPONSE_BYTES;

    #[test]
    fn metrics_response_limit_is_explicit_and_nonzero() {
        assert_eq!(MAX_METRICS_RESPONSE_BYTES, 1024 * 1024);
    }
}

/// Start the metrics scrape server and block until it exits.
pub async fn serve(addr: String, registry: Arc<Registry>) -> Result<()> {
    let app = Router::new()
        .route("/metrics", get(scrape))
        .with_state(registry);

    let listener = tokio::net::TcpListener::bind(&addr).await?;
    info!(addr, "metrics server listening");
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::parse_uptime_secs;

    #[test]
    fn parses_uptime_seconds() {
        assert_eq!(parse_uptime_secs("123.5 456.7\n"), Some(123));
        assert_eq!(parse_uptime_secs("not uptime"), None);
    }
}
