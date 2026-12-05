// SPDX-License-Identifier: AGPL-3.0-only
//! Native session QUIC over TURN: a client and a node listener exchange a
//! session echo with no direct path, and an expired allocation stays typed.

use std::time::Duration;

use bytes::Bytes;
use ozma_protocol::codes;
use ozma_transport::{
    ChannelId, ChannelMap, QuicClient, QuicConfig, QuicServer, SelfSignedCertificate,
    SessionTransport, TransportEvent,
};
use ozma_turn::test_server::{TestServerConfig, TestTurnServer};
use ozma_turn::{TurnConfig, TurnCredentials, TurnRelayConfig, TurnTransport};

fn credentials() -> TurnCredentials {
    TurnCredentials::new("test-user", "test-password")
}

fn relay_config(server: &TestTurnServer, turn: TurnConfig) -> TurnRelayConfig {
    TurnRelayConfig {
        server: server.turn_server(TurnTransport::Udp),
        credentials: credentials(),
        turn,
        permission_ips: Vec::new(),
    }
}

async fn wait_for(client: &mut ozma_transport::QuicTransport, channel: ChannelId) -> Bytes {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match client.recv().await {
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

#[tokio::test]
async fn session_quic_echo_over_turn_relay() {
    let turn = TestTurnServer::start_udp_with(TestServerConfig::default()).await;
    let relay = relay_config(
        &turn,
        TurnConfig::default()
            .with_request_timeout(Duration::from_millis(500))
            .with_request_retries(1),
    );

    let config = QuicConfig::default().with_handshake_timeout(Duration::from_secs(3));
    let certificate = SelfSignedCertificate::generate(&["localhost".to_owned()]).unwrap();
    let server = QuicServer::bind_relay(
        &relay,
        config.clone(),
        ChannelMap::default_session(),
        certificate,
    )
    .await
    .expect("bind a QUIC listener over TURN");
    let relay_addr = server.relay_addr().expect("relay address");
    let certificate_der = server.certificate_der().to_vec();

    let server_task = tokio::spawn(async move {
        let mut transport = server.accept().await.expect("accept a relayed session");
        let request = wait_for(&mut transport, ChannelId::CONTROL).await;
        assert_eq!(request, Bytes::from_static(b"ping over relay"));
        transport
            .send(ChannelId::CONTROL, Bytes::from_static(b"pong over relay"))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
    });

    let mut client = QuicClient::connect_via_relay(
        relay_addr,
        &relay,
        "localhost",
        certificate_der,
        config,
        ChannelMap::default_session(),
    )
    .await
    .expect("connect through the TURN relay");
    assert_eq!(client.remote_address(), relay_addr);
    client
        .send(ChannelId::CONTROL, Bytes::from_static(b"ping over relay"))
        .await
        .unwrap();
    assert_eq!(
        wait_for(&mut client, ChannelId::CONTROL).await,
        Bytes::from_static(b"pong over relay")
    );

    let (to_peer, to_client) = turn.stats().relayed();
    assert!(to_peer > 0, "TURN relayed datagrams client -> node");
    assert!(to_client > 0, "TURN relayed datagrams node -> client");
    client.close().await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), server_task)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn expired_relay_allocation_is_a_typed_transport_failure() {
    let turn = TestTurnServer::start_udp_with(TestServerConfig {
        lifetime: 1,
        ..TestServerConfig::default()
    })
    .await;
    let relay = relay_config(
        &turn,
        TurnConfig::default()
            .with_lifetime(Duration::from_secs(1))
            .without_auto_refresh()
            .with_request_timeout(Duration::from_millis(500))
            .with_request_retries(1),
    );

    let config = QuicConfig::default().with_handshake_timeout(Duration::from_millis(300));
    let certificate = SelfSignedCertificate::generate(&["localhost".to_owned()]).unwrap();
    let server = QuicServer::bind_relay(
        &relay,
        config.clone(),
        ChannelMap::default_session(),
        certificate,
    )
    .await
    .expect("bind a QUIC listener over TURN");
    let relay_addr = server.relay_addr().expect("relay address");
    let certificate_der = server.certificate_der().to_vec();
    let accept = tokio::spawn(async move { server.accept().await });

    tokio::time::sleep(Duration::from_millis(1200)).await;
    let error = QuicClient::connect_via_relay(
        relay_addr,
        &relay,
        "localhost",
        certificate_der,
        config,
        ChannelMap::default_session(),
    )
    .await
    .expect_err("an expired node allocation must not complete a handshake");
    assert_eq!(error.code, codes::TRANSPORT_UNAVAILABLE);
    accept.abort();
}
