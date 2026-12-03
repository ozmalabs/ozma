// SPDX-License-Identifier: AGPL-3.0-only
//! Opt-in userspace loopback baseline. Kernel comparison is blocked until the
//! kernel adapter can accept an explicit test trust policy without weakening
//! production certificate pinning.

use std::time::{Duration, Instant};

use bytes::Bytes;
use ozma_transport::quic::{
    QuicBackendKind, QuicClient, QuicConfig, QuicServer, UserspaceQuicBackend,
};
use ozma_transport::{ChannelId, ChannelMap, SessionTransport, TransportEvent};
use tokio::time::timeout;

const ENV_ENABLE: &str = "OZMA_QUIC_BENCHMARK";
const ENV_ITERATIONS: &str = "OZMA_QUIC_BENCHMARK_ITERATIONS";
const ENV_PAYLOAD_BYTES: &str = "OZMA_QUIC_BENCHMARK_PAYLOAD_BYTES";
const OP_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BenchmarkConfig {
    iterations: usize,
    payload_bytes: usize,
}

impl BenchmarkConfig {
    fn parse(
        enabled: Option<&str>,
        iterations: Option<&str>,
        payload: Option<&str>,
    ) -> Result<Option<Self>, String> {
        match enabled {
            None | Some("0") => return Ok(None),
            Some("1") => {}
            Some(value) => return Err(format!("{ENV_ENABLE} must be 1 when set, got {value:?}")),
        }
        let iterations = parse_positive(ENV_ITERATIONS, iterations, 10_000)?;
        let payload_bytes = parse_positive(ENV_PAYLOAD_BYTES, payload, 64)?;
        if payload_bytes > 1_000 {
            return Err(format!(
                "{ENV_PAYLOAD_BYTES} must be <= 1000 for datagram support"
            ));
        }
        Ok(Some(Self {
            iterations,
            payload_bytes,
        }))
    }
}

fn parse_positive(name: &str, value: Option<&str>, default: usize) -> Result<usize, String> {
    match value {
        None => Ok(default),
        Some(value) => value
            .parse::<usize>()
            .ok()
            .filter(|v| *v > 0)
            .ok_or_else(|| format!("{name} must be a positive integer")),
    }
}

#[test]
fn benchmark_configuration_requires_explicit_opt_in_and_valid_values() {
    assert_eq!(BenchmarkConfig::parse(None, None, None).unwrap(), None);
    assert_eq!(BenchmarkConfig::parse(Some("0"), None, None).unwrap(), None);
    assert_eq!(
        BenchmarkConfig::parse(Some("1"), None, None).unwrap(),
        Some(BenchmarkConfig {
            iterations: 10_000,
            payload_bytes: 64
        })
    );
    assert!(BenchmarkConfig::parse(Some("true"), None, None).is_err());
    assert!(BenchmarkConfig::parse(Some("1"), Some("0"), None).is_err());
    assert!(BenchmarkConfig::parse(Some("1"), Some("x"), None).is_err());
    assert!(BenchmarkConfig::parse(Some("1"), None, Some("1201")).is_err());
}

fn percentile(sorted: &[u128], percent: usize) -> u128 {
    sorted[((sorted.len() - 1) * percent).div_ceil(100)]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "opt-in loopback benchmark; see docs/kernel-quic-benchmark.md"]
async fn userspace_stream_datagram_loopback_benchmark() {
    let cfg = BenchmarkConfig::parse(
        std::env::var(ENV_ENABLE).ok().as_deref(),
        std::env::var(ENV_ITERATIONS).ok().as_deref(),
        std::env::var(ENV_PAYLOAD_BYTES).ok().as_deref(),
    )
    .expect("valid benchmark configuration");
    let Some(cfg) = cfg else {
        eprintln!("benchmark disabled: set {ENV_ENABLE}=1");
        return;
    };

    let backend = UserspaceQuicBackend::new();
    let quic_config = QuicConfig::default();
    let channels = ChannelMap::default_session();
    let server = QuicServer::bind_with_backend(
        "127.0.0.1:0".parse().unwrap(),
        quic_config.clone(),
        channels.clone(),
        &backend,
    )
    .unwrap();
    assert_eq!(server.backend(), QuicBackendKind::Userspace);
    let address = server.local_addr().unwrap();
    let certificate = server.certificate_der().to_vec();

    let server_task = tokio::spawn(async move {
        let mut transport = timeout(OP_TIMEOUT, server.accept()).await.unwrap().unwrap();
        loop {
            match timeout(OP_TIMEOUT, transport.recv()).await.unwrap() {
                TransportEvent::Payload {
                    channel: ChannelId::CONTROL,
                    payload,
                } => {
                    transport.send(ChannelId::CONTROL, payload).await.unwrap();
                }
                TransportEvent::Datagram {
                    channel: ChannelId::VIDEO,
                    payload,
                } => {
                    transport.send(ChannelId::VIDEO, payload).await.unwrap();
                }
                event if event.is_closed() => break,
                event => panic!("unexpected benchmark event: {event:?}"),
            }
        }
    });
    let mut client = QuicClient::connect_with_backend(
        address,
        "localhost",
        certificate,
        quic_config,
        channels,
        &backend,
    )
    .await
    .unwrap();
    let stream_payload = Bytes::from(vec![0x5a; cfg.payload_bytes]);
    let datagram_payload = Bytes::from(vec![0xa5; cfg.payload_bytes]);
    // Correctness preflight is deliberately outside the timed region.
    for (channel, payload) in [
        (ChannelId::CONTROL, stream_payload.clone()),
        (ChannelId::VIDEO, datagram_payload.clone()),
    ] {
        client.send(channel, payload.clone()).await.unwrap();
        match timeout(OP_TIMEOUT, client.recv()).await.unwrap() {
            TransportEvent::Payload {
                channel: got,
                payload: got_payload,
            }
            | TransportEvent::Datagram {
                channel: got,
                payload: got_payload,
            } => {
                assert_eq!(got, channel);
                assert_eq!(got_payload, payload);
            }
            event => panic!("unexpected preflight response: {event:?}"),
        }
    }

    let pid = std::process::id();
    let clock_ticks = std::fs::read_to_string("/proc/self/stat").ok();
    let start = Instant::now();
    let mut stream_us = Vec::with_capacity(cfg.iterations);
    let mut datagram_us = Vec::with_capacity(cfg.iterations);
    for _ in 0..cfg.iterations {
        let before = Instant::now();
        client
            .send(ChannelId::CONTROL, stream_payload.clone())
            .await
            .unwrap();
        assert_payload(
            timeout(OP_TIMEOUT, client.recv()).await.unwrap(),
            ChannelId::CONTROL,
            &stream_payload,
        );
        stream_us.push(before.elapsed().as_micros());

        let before = Instant::now();
        client
            .send(ChannelId::VIDEO, datagram_payload.clone())
            .await
            .unwrap();
        assert_payload(
            timeout(OP_TIMEOUT, client.recv()).await.unwrap(),
            ChannelId::VIDEO,
            &datagram_payload,
        );
        datagram_us.push(before.elapsed().as_micros());
    }
    let elapsed = start.elapsed();
    stream_us.sort_unstable();
    datagram_us.sort_unstable();
    client.close().await.unwrap();
    timeout(OP_TIMEOUT, server_task).await.unwrap().unwrap();
    let stat_after = std::fs::read_to_string("/proc/self/stat").ok();
    println!("benchmark=ozma-quic-loopback-v1 backend=userspace kernel_comparison=blocked reason=kernel_client_requires_empty_pin_and_no_explicit_test_trust");
    println!("pid={pid} os={} arch={} kernel={} iterations={} payload_bytes={} address=127.0.0.1 elapsed_ms={} stream_rtt_us_p50={} stream_rtt_us_p95={} stream_rtt_us_p99={} datagram_rtt_us_p50={} datagram_rtt_us_p95={} datagram_rtt_us_p99={} stream_payload_mib_s={:.3} datagram_payload_mib_s={:.3}", std::env::consts::OS, std::env::consts::ARCH, kernel_version(), cfg.iterations, cfg.payload_bytes, elapsed.as_millis(), percentile(&stream_us, 50), percentile(&stream_us, 95), percentile(&stream_us, 99), percentile(&datagram_us, 50), percentile(&datagram_us, 95), percentile(&datagram_us, 99), throughput(cfg.iterations, cfg.payload_bytes, elapsed), throughput(cfg.iterations, cfg.payload_bytes, elapsed));
    println!("process_cpu_time_source=/proc/self/stat raw_before={:?} raw_after={:?} user_system_ticks_delta={}", clock_ticks, stat_after, cpu_ticks_delta(clock_ticks.as_deref(), stat_after.as_deref()).map(|n| n.to_string()).unwrap_or_else(|| "unavailable".into()));
}

fn assert_payload(event: TransportEvent, channel: ChannelId, expected: &Bytes) {
    match event {
        TransportEvent::Payload {
            channel: got,
            payload,
        }
        | TransportEvent::Datagram {
            channel: got,
            payload,
        } => {
            assert_eq!(got, channel);
            assert_eq!(&payload, expected);
        }
        event => panic!("unexpected timed response: {event:?}"),
    }
}

fn throughput(iterations: usize, bytes: usize, elapsed: Duration) -> f64 {
    (iterations * bytes * 2) as f64 / (1024.0 * 1024.0) / elapsed.as_secs_f64()
}

fn kernel_version() -> String {
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .unwrap_or_else(|_| "unavailable".into())
        .trim()
        .to_owned()
}

fn cpu_ticks_delta(before: Option<&str>, after: Option<&str>) -> Option<u64> {
    fn ticks(stat: &str) -> Option<u64> {
        // comm is parenthesized and may contain spaces; fields after its final ')' start at proc field 3.
        let fields: Vec<_> = stat.rsplit_once(')')?.1.split_whitespace().collect();
        Some(fields.get(11)?.parse::<u64>().ok()? + fields.get(12)?.parse::<u64>().ok()?)
    }
    Some(ticks(after?)?.checked_sub(ticks(before?)?)?)
}
