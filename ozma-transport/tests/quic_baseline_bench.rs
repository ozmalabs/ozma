// SPDX-License-Identifier: AGPL-3.0-only
//! Opt-in userspace QUIC loopback baseline. See docs/kernel-quic-benchmark.md.

use std::{env, fs, process::Command, time::Instant};

use bytes::Bytes;
use ozma_transport::{
    quic::{QuicBackendKind, QuicClient, QuicConfig, QuicServer, UserspaceQuicBackend},
    ChannelId, ChannelMap, SessionTransport, TransportEvent,
};
use serde::Serialize;

const REPETITIONS: usize = 5;
const MESSAGES: usize = 100;
const PAYLOAD_SIZE: usize = 1024;
const BENCH_ENV: &str = "OZMA_QUIC_BENCH";

#[derive(Debug, PartialEq, Eq)]
struct BenchConfig {
    repetitions: usize,
    messages: usize,
    payload_size: usize,
}
impl Default for BenchConfig {
    fn default() -> Self {
        Self {
            repetitions: REPETITIONS,
            messages: MESSAGES,
            payload_size: PAYLOAD_SIZE,
        }
    }
}
impl BenchConfig {
    fn parse(value: Option<&str>) -> Result<Option<Self>, String> {
        let Some(value) = value else { return Ok(None) };
        if value != "1" {
            return Err(format!("{BENCH_ENV} must be exactly 1 when set"));
        }
        Ok(Some(Self::default()))
    }
}

#[derive(Serialize)]
struct Results {
    schema: u32,
    label: &'static str,
    backend: &'static str,
    kernel_comparison: &'static str,
    commit: Option<String>,
    kernel: Option<String>,
    os: String,
    rustc: Option<String>,
    repetitions: usize,
    messages_per_rep: usize,
    payload_bytes: usize,
    elapsed_ns: Vec<u128>,
    throughput_bytes_per_sec: f64,
    latency_us: Percentiles,
    process_cpu_ns: Option<u64>,
}
#[derive(Serialize)]
struct Percentiles {
    p50: u128,
    p95: u128,
    p99: u128,
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "opt-in performance measurement; see docs/kernel-quic-benchmark.md"]
async fn userspace_loopback_baseline() {
    let config = match BenchConfig::parse(env::var(BENCH_ENV).ok().as_deref()) {
        Ok(Some(config)) => config,
        Ok(None) => {
            eprintln!("benchmark skipped: set {BENCH_ENV}=1");
            return;
        }
        Err(error) => panic!("invalid benchmark configuration: {error}"),
    };
    // The environment policy is authoritative in QuicServer::bind. Never rely on auto:
    // kernel socket availability does not mean the adapter has a datapath.
    env::set_var("OZMA_QUIC_BACKEND", "userspace");
    assert_eq!(env::var("OZMA_QUIC_BACKEND").as_deref(), Ok("userspace"));

    let cpu_before = process_cpu_ns();
    let bench = config;
    let mut elapsed = Vec::with_capacity(bench.repetitions);
    let mut latencies = Vec::with_capacity(bench.repetitions * bench.messages);
    for _ in 0..bench.repetitions {
        let backend = UserspaceQuicBackend::new();
        let channels = ChannelMap::default_session();
        let quic_config = QuicConfig::default();
        let server = QuicServer::bind_with_backend(
            "127.0.0.1:0".parse().unwrap(),
            quic_config.clone(),
            channels.clone(),
            &backend,
        )
        .expect("bind explicit userspace QUIC server");
        assert_eq!(
            server.backend(),
            QuicBackendKind::Userspace,
            "benchmark must never use Kernel"
        );
        let addr = server.local_addr().unwrap();
        assert!(addr.ip().is_loopback());
        let cert = server.certificate_der().to_vec();
        let server_task = tokio::spawn(async move {
            let mut transport = server.accept().await.expect("accept QUIC");
            loop {
                match transport.recv().await {
                    TransportEvent::Payload {
                        channel: ChannelId::CONTROL,
                        payload,
                    } => {
                        assert_eq!(payload.as_ref(), vec![0xa5; bench.payload_size]);
                        transport
                            .send(
                                ChannelId::CONTROL,
                                Bytes::from(vec![0x5a; bench.payload_size]),
                            )
                            .await
                            .unwrap();
                    }
                    TransportEvent::Error { error } => panic!("benchmark transport error: {error}"),
                    TransportEvent::Closed { reason } => {
                        assert!(matches!(
                            reason,
                            ozma_transport::CloseReason::Normal
                                | ozma_transport::CloseReason::PeerClosed
                        ));
                        break;
                    }
                    event => panic!("unexpected benchmark request: {event:?}"),
                }
            }
        });
        let mut client = QuicClient::connect_with_backend(
            addr,
            "localhost",
            &cert,
            quic_config,
            channels,
            &backend,
        )
        .await
        .unwrap();
        // Warm-up and full correctness validation are deliberately outside timing.
        client
            .send(
                ChannelId::CONTROL,
                Bytes::from(vec![0xa5; bench.payload_size]),
            )
            .await
            .unwrap();
        expect_echo(&mut client, 0x5a, bench.payload_size).await;
        let start = Instant::now();
        for _ in 0..bench.messages {
            let sent = Instant::now();
            client
                .send(
                    ChannelId::CONTROL,
                    Bytes::from(vec![0xa5; bench.payload_size]),
                )
                .await
                .unwrap();
            expect_echo(&mut client, 0x5a, bench.payload_size).await;
            latencies.push(sent.elapsed().as_nanos());
        }
        elapsed.push(start.elapsed().as_nanos());
        client.close().await.unwrap();
        server_task.await.expect("server task");
    }
    latencies.sort_unstable();
    let percentile = |p: usize| latencies[((latencies.len() - 1) * p) / 100] / 1000;
    let total_ns: u128 = elapsed.iter().sum();
    // One payload each direction on the reliable control stream.
    let bytes = (bench.repetitions * bench.messages * bench.payload_size * 2) as f64;
    let results = Results {
        schema: 1,
        label: "userspace baseline only",
        backend: "userspace-quinn",
        kernel_comparison: "blocked: kernel adapter is stubbed; no kernel timing collected",
        commit: command_output("git", &["rev-parse", "HEAD"]),
        kernel: command_output("uname", &["-r"]),
        os: env::consts::OS.to_owned(),
        rustc: command_output("rustc", &["--version"]),
        repetitions: bench.repetitions,
        messages_per_rep: bench.messages,
        payload_bytes: bench.payload_size,
        elapsed_ns: elapsed,
        throughput_bytes_per_sec: bytes / (total_ns as f64 / 1e9),
        latency_us: Percentiles {
            p50: percentile(50),
            p95: percentile(95),
            p99: percentile(99),
        },
        process_cpu_ns: cpu_before
            .and_then(|before| process_cpu_ns().map(|after| after.saturating_sub(before))),
    };
    let json = serde_json::to_string_pretty(&results).unwrap();
    let markdown = format!("# QUIC loopback benchmark\n\n**Userspace baseline only.** Kernel comparison blocked; no kernel timing collected.\n\n```json\n{json}\n```\n");
    write_output("OZMA_QUIC_BENCH_JSON", &json);
    write_output("OZMA_QUIC_BENCH_MARKDOWN", &markdown);
    println!("{json}");
}

async fn expect_echo(client: &mut impl SessionTransport, byte: u8, size: usize) {
    match client.recv().await {
        TransportEvent::Payload {
            channel: got,
            payload,
        }
        | TransportEvent::Datagram {
            channel: got,
            payload,
        } => {
            assert_eq!(got, ChannelId::CONTROL);
            assert_eq!(payload.as_ref(), vec![byte; size]);
        }
        event => panic!("unexpected echo event: {event:?}"),
    }
}
fn write_output(variable: &str, content: &str) {
    if let Some(path) = env::var_os(variable) {
        fs::write(path, content).unwrap_or_else(|e| panic!("write {variable}: {e}"));
    }
}
fn command_output(command: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(command).args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}
fn process_cpu_ns() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let stat = fs::read_to_string("/proc/self/stat").ok()?;
        let fields: Vec<&str> = stat.rsplit_once(") ")?.1.split_whitespace().collect();
        let ticks: u64 = fields
            .get(11)?
            .parse::<u64>()
            .ok()?
            .checked_add(fields.get(12)?.parse().ok()?)?;
        Some(ticks.saturating_mul(1_000_000_000) / 100)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

#[test]
fn benchmark_configuration_is_safe_and_opt_in() {
    assert_eq!(BenchConfig::parse(None).unwrap(), None);
    assert_eq!(
        BenchConfig::parse(Some("1")).unwrap(),
        Some(BenchConfig::default())
    );
    for invalid in ["", "0", "true", "1 "] {
        assert!(BenchConfig::parse(Some(invalid)).is_err());
    }
}
