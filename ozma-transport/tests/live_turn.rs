// SPDX-License-Identifier: AGPL-3.0-only
//! Live TURN acceptance for native QUIC sessions.
//!
//! These tests need a real TURN server (coturn) and are driven by
//! `scripts/transport-live-matrix.sh`; they are `#[ignore]`d and additionally
//! guarded by `OZMA_LIVE_TURN=1` so an ordinary `cargo test` neither runs them
//! nor fails when no relay is configured.
//!
//! Environment:
//! - `OZMA_TURN_SERVERS` (for example `turn:127.0.0.1:3478?transport=udp`)
//! - `OZMA_STUN_SERVERS` (optional, same host/port)
//! - `OZMA_TURN_USERNAME` / `OZMA_TURN_PASSWORD`
//!
//! The node and client each allocate a relay on the same TURN server. TURN
//! permissions are per-IP; both allocations present the server's relay address
//! as the peer, which is what the production node listener authorizes.

use std::time::Duration;

use bytes::Bytes;
use ozma_transport::{
    ChannelId, ChannelMap, QuicClient, QuicConfig, QuicServer, SelfSignedCertificate,
    SessionTransport, TransportEvent,
};
use ozma_turn::{StunClient, StunServer, TurnConfig, TurnRelayConfig};

const STEP_TIMEOUT: Duration = Duration::from_secs(20);

fn live_enabled() -> bool {
    std::env::var("OZMA_LIVE_TURN").as_deref() == Ok("1")
}

fn live_relay() -> TurnRelayConfig {
    let mut relay = TurnRelayConfig::from_env()
        .expect("OZMA_TURN_* must be valid")
        .expect("OZMA_TURN_SERVERS must be set for the live TURN test");
    relay.turn = TurnConfig::default()
        .with_request_timeout(Duration::from_secs(5))
        .with_request_retries(3)
        .with_lifetime(Duration::from_secs(120));
    relay
}

async fn wait_for(transport: &mut ozma_transport::QuicTransport, channel: ChannelId) -> Bytes {
    tokio::time::timeout(STEP_TIMEOUT, async {
        loop {
            match transport.recv().await {
                TransportEvent::Payload {
                    channel: got,
                    payload,
                } if got == channel => return payload,
                TransportEvent::Closed { reason } => {
                    panic!("transport closed while waiting for {channel}: {reason:?}")
                }
                TransportEvent::Error { error } => panic!("transport error: {error}"),
                _ => continue,
            }
        }
    })
    .await
    .expect("timed out waiting for the relayed session echo")
}

/// One reliable control round trip through two real TURN allocations.
///
/// Run with:
/// `OZMA_LIVE_TURN=1 OZMA_TURN_SERVERS=... OZMA_TURN_USERNAME=... \
///  OZMA_TURN_PASSWORD=... cargo test -p ozma-transport --features turn \
///  --test live_turn -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a live coturn server; set OZMA_LIVE_TURN=1"]
async fn live_session_quic_echo_over_a_real_turn_server() {
    if !live_enabled() {
        eprintln!("skipping live TURN session test: OZMA_LIVE_TURN != 1");
        return;
    }
    let relay = live_relay();
    eprintln!(
        "live TURN session relay via {} ({})",
        relay.server_authority(),
        relay.transport()
    );

    let config = QuicConfig::default().with_handshake_timeout(Duration::from_secs(10));
    let certificate = SelfSignedCertificate::generate(&["localhost".to_owned()]).unwrap();
    let server = QuicServer::bind_relay(
        &relay,
        config.clone(),
        ChannelMap::default_session(),
        certificate,
    )
    .await
    .expect("bind a QUIC listener over the real TURN allocation");
    assert!(server.relay_lifetime().unwrap().as_secs() > 0);
    let relay_addr = server.relay_addr().expect("relay address");
    let certificate_der = server.certificate_der().to_vec();
    eprintln!("node relay endpoint: {relay_addr}");

    let server_task = tokio::spawn(async move {
        let mut transport = tokio::time::timeout(STEP_TIMEOUT, server.accept())
            .await
            .expect("accept timed out")
            .expect("accept a relayed session");
        let request = wait_for(&mut transport, ChannelId::CONTROL).await;
        assert_eq!(request, Bytes::from_static(b"live-ping-over-relay"));
        transport
            .send(
                ChannelId::CONTROL,
                Bytes::from_static(b"live-pong-over-relay"),
            )
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
    });

    let mut client = tokio::time::timeout(
        STEP_TIMEOUT,
        QuicClient::connect_via_relay(
            relay_addr,
            &relay,
            "localhost",
            certificate_der,
            config,
            ChannelMap::default_session(),
        ),
    )
    .await
    .expect("relayed connect timed out")
    .expect("connect through the real TURN relay");
    assert_eq!(client.remote_address(), relay_addr);
    client
        .send(
            ChannelId::CONTROL,
            Bytes::from_static(b"live-ping-over-relay"),
        )
        .await
        .unwrap();
    assert_eq!(
        wait_for(&mut client, ChannelId::CONTROL).await,
        Bytes::from_static(b"live-pong-over-relay")
    );

    client.close().await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), server_task)
        .await
        .expect("server task timed out")
        .unwrap();
}

/// STUN Binding against the live relay's STUN listener (the coturn port also
/// answers Binding requests). Proves server-reflexive gathering works before a
/// session is offered.
#[tokio::test]
#[ignore = "requires a live coturn server; set OZMA_LIVE_TURN=1"]
async fn live_stun_binding_reports_a_mapped_address() {
    if !live_enabled() {
        eprintln!("skipping live STUN test: OZMA_LIVE_TURN != 1");
        return;
    }
    let Some(value) = std::env::var("OZMA_STUN_SERVERS").ok() else {
        eprintln!("skipping live STUN test: OZMA_STUN_SERVERS is not set");
        return;
    };
    let first = value
        .split(',')
        .map(str::trim)
        .find(|entry| !entry.is_empty())
        .expect("OZMA_STUN_SERVERS has no server");
    let server = StunServer::parse(first).expect("parse OZMA_STUN_SERVERS");
    let binding = StunClient::binding(&server, Duration::from_secs(5))
        .await
        .expect("STUN binding against the live server");
    assert!(binding.mapped_addr.port() != 0);
    eprintln!(
        "live STUN binding via {} mapped {} in {:?}",
        server.authority(),
        binding.mapped_addr,
        binding.rtt
    );
}
