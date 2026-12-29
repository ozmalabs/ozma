// SPDX-License-Identifier: AGPL-3.0-only
//! cargo run --release -p ozma-transport --example ov_client_start
//! Each child starts with a fresh process and runtime. Only the parent binds a server.

#[cfg(not(feature = "quic"))]
fn main() {
    eprintln!("ov_client_start requires the quic feature");
}

#[cfg(feature = "quic")]
#[tokio::main(flavor = "current_thread")]
async fn main() {
    tokio::time::timeout(std::time::Duration::from_secs(25), bench::run())
        .await
        .expect("loopback benchmark timed out");
}

#[cfg(feature = "quic")]
mod bench {
    use bytes::Bytes;
    use ozma_transport::quic::{QuicClient, QuicServer};
    use ozma_transport::{ChannelId, ChannelMap, SessionTransport, TransportEvent};
    use serde::{Deserialize, Serialize};
    use serde_json::json;
    use std::future::{poll_fn, Future};
    use std::net::SocketAddr;
    use std::process::Stdio;
    use std::time::Instant;
    use tokio::io::AsyncWriteExt;
    use tokio::process::Command;

    const PROCESSES: usize = 9;
    const SESSIONS: usize = 3;
    const VIDEO: &[u8] = &[42; 900];

    #[derive(Serialize, Deserialize)]
    struct Sample {
        first_poll_us: u64,
        connect_us: u64,
        first_video_us: u64,
    }

    async fn session(addr: SocketAddr, cert: &[u8]) -> Sample {
        let start = Instant::now();
        let elapsed = || start.elapsed().as_micros() as u64;
        let mut connect = std::pin::pin!(QuicClient::connect(
            addr,
            "localhost",
            cert,
            ChannelMap::default_session()
        ));
        // Observe the first return to the executor without changing the wakeup path.
        let mut first = None;
        let mut client = poll_fn(|cx| {
            let result = connect.as_mut().poll(cx);
            first.get_or_insert_with(elapsed);
            result
        })
        .await
        .unwrap();
        let connect_us = elapsed();
        client
            .send(ChannelId::CONTROL, Bytes::from_static(b"start"))
            .await
            .unwrap();
        let event = client.recv().await;
        let first_video_us = elapsed();
        assert!(matches!(event, TransportEvent::Datagram {
            channel: ChannelId::VIDEO, payload
        } if payload.as_ref() == VIDEO));
        client.close().await.unwrap();
        Sample {
            first_poll_us: first.unwrap(),
            connect_us,
            first_video_us,
        }
    }

    fn median(mut values: Vec<i64>) -> i64 {
        values.sort_unstable();
        values[values.len() / 2]
    }

    pub async fn run() {
        if std::env::args().nth(1).as_deref() == Some("--client") {
            let (addr, cert): (SocketAddr, Vec<u8>) =
                serde_json::from_reader(std::io::stdin()).unwrap();
            assert!(addr.ip().is_loopback());
            let mut samples = Vec::new();
            for _ in 0..SESSIONS {
                samples.push(session(addr, &cert).await);
            }
            println!("{}", serde_json::to_string(&samples).unwrap());
            return;
        }

        let server = QuicServer::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let config =
            serde_json::to_vec(&(server.local_addr().unwrap(), server.certificate_der())).unwrap();
        let mut runs = Vec::new();
        for _ in 0..PROCESSES {
            let mut child = Command::new(std::env::current_exe().unwrap())
                .arg("--client")
                .kill_on_drop(true)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(&config)
                .await
                .unwrap();
            let serve = async {
                // Keep connections alive until the child has received every datagram.
                let mut peers = Vec::new();
                for _ in 0..SESSIONS {
                    let mut peer = server.accept().await.unwrap();
                    assert!(matches!(peer.recv().await, TransportEvent::Payload {
                        channel: ChannelId::CONTROL, payload
                    } if payload.as_ref() == b"start"));
                    peer.send(ChannelId::VIDEO, Bytes::from_static(VIDEO))
                        .await
                        .unwrap();
                    peers.push(peer);
                }
                peers
            };
            let wait = async {
                let output = child.wait_with_output().await.unwrap();
                assert!(output.status.success());
                serde_json::from_slice::<[Sample; SESSIONS]>(&output.stdout).unwrap()
            };
            let (_, samples) = tokio::join!(serve, wait);
            runs.push(samples);
        }
        let medians = |field: fn(&Sample) -> u64| {
            (0..SESSIONS)
                .map(|i| median(runs.iter().map(|r| field(&r[i]) as i64).collect()))
                .collect::<Vec<_>>()
        };
        let saved = median(
            runs.iter()
                .map(|r| r[0].first_video_us as i64 - r[1].first_video_us as i64)
                .collect(),
        );
        println!("{}", serde_json::to_string_pretty(&json!({
            "scope": "Loopback QUIC, cumulative us from channel map setup through first VIDEO receive; excludes process/runtime startup and codec. Fresh connection each session, no warmup.",
            "debug_assertions": cfg!(debug_assertions),
            "median_by_session": {
                "first_poll_us": medians(|s| s.first_poll_us),
                "connect_us": medians(|s| s.connect_us),
                "first_video_us": medians(|s| s.first_video_us)
            },
            "median_paired_first_minus_second_video_us": saved,
            "sessions_by_client_process": runs
        })).unwrap());
    }
}
