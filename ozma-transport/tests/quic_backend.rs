// SPDX-License-Identifier: AGPL-3.0-only
//! Backend-selection and trait-conformance tests.
//!
//! The userspace backend is exercised directly through [`QuicBackend`] and
//! through the existing [`QuicServer`]/[`QuicClient`] facade so the channel
//! framing stays covered. Kernel selection tests assert typed errors, never a
//! panic or a silent fallback.

use std::time::Duration;

use bytes::Bytes;
use ozma_transport::quic::{
    select_backend, BackendSelection, KernelQuicProbe, KernelQuicProbeResult, QuicBackend,
    QuicBackendError, QuicBackendKind, QuicClient, QuicConfig, QuicServer, UserspaceQuicBackend,
};
use ozma_transport::{ChannelId, ChannelMap, SessionTransport, TransportEvent};
use tokio::time::timeout;

const OP_TIMEOUT: Duration = Duration::from_secs(5);

fn config() -> QuicConfig {
    QuicConfig::default().with_handshake_timeout(Duration::from_secs(3))
}

#[tokio::test]
async fn userspace_backend_echoes_streams_and_datagrams_through_the_trait() {
    let backend = UserspaceQuicBackend::new();
    let config = config();
    let listener = backend
        .bind("127.0.0.1:0".parse().unwrap(), &config)
        .expect("bind userspace listener");
    let addr = listener.local_addr().unwrap();
    let certificate = listener.certificate_der().to_vec();
    let alpn = config.alpn.clone();
    assert_eq!(listener.alpn(), alpn.as_slice());
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();

    let server = tokio::spawn(async move {
        let conn = timeout(OP_TIMEOUT, listener.accept())
            .await
            .expect("accept timed out")
            .expect("accept connection");
        assert_eq!(conn.alpn(), alpn.as_slice());
        assert!(conn.remote_address().ip().is_loopback());

        let (mut send, mut recv) = timeout(OP_TIMEOUT, conn.accept_bi())
            .await
            .expect("accept_bi timed out")
            .expect("accept stream");
        let mut header = [0u8; 5];
        recv.read_exact(&mut header)
            .await
            .expect("read frame header");
        let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
        let mut payload = vec![0u8; len];
        recv.read_exact(&mut payload).await.expect("read frame");
        assert_eq!(header[0], ChannelId::CONTROL.raw());
        assert_eq!(payload, b"trait echo");

        let mut reply = Vec::from(&b"echo:"[..]);
        reply.extend_from_slice(&payload);
        send.write_all(&reply).await.expect("write reply");
        send.finish().expect("finish reply");

        let datagram = timeout(OP_TIMEOUT, conn.recv_datagram())
            .await
            .expect("recv_datagram timed out")
            .expect("receive datagram");
        assert_eq!(datagram.as_ref(), b"media");
        conn.send_datagram(Bytes::from_static(b"media-ack"))
            .expect("send datagram ack");

        let _ = done_rx.await;
        conn.close(0, b"done");
        listener.close(0, b"done");
    });

    let conn = backend
        .connect(addr, "localhost", &certificate, &config)
        .await
        .expect("connect through trait");
    assert_eq!(conn.remote_address(), addr);
    assert_eq!(conn.alpn(), config.alpn.as_slice());
    assert!(conn.max_datagram_size().is_some());

    let (mut send, mut recv) = conn.open_bi().await.expect("open stream");
    let payload = b"trait echo";
    let mut frame = vec![ChannelId::CONTROL.raw()];
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(payload);
    send.write_all(&frame).await.expect("write frame");
    send.finish().expect("finish frame");

    let mut reply = vec![0u8; 5 + payload.len()];
    recv.read_exact(&mut reply).await.expect("read reply");
    assert_eq!(&reply[..5], b"echo:");

    conn.send_datagram(Bytes::from_static(b"media"))
        .expect("send datagram");
    let ack = timeout(OP_TIMEOUT, conn.recv_datagram())
        .await
        .expect("recv_datagram timed out")
        .expect("receive datagram ack");
    assert_eq!(ack.as_ref(), b"media-ack");

    let _ = done_tx.send(());
    conn.close(0, b"client done");
    server.await.expect("server task panicked");
}

#[tokio::test]
async fn session_framing_runs_over_an_explicit_userspace_backend() {
    let config = config();
    let backend = UserspaceQuicBackend::new();
    let server = QuicServer::bind_with_backend(
        "127.0.0.1:0".parse().unwrap(),
        config.clone(),
        ChannelMap::default_session(),
        &backend,
    )
    .expect("bind explicit userspace server");
    assert_eq!(server.backend(), QuicBackendKind::Userspace);
    let addr = server.local_addr().unwrap();
    let certificate = server.certificate_der().to_vec();

    let server_task = tokio::spawn(async move {
        let mut transport = server.accept().await.expect("accept session");
        match timeout(OP_TIMEOUT, transport.recv())
            .await
            .expect("recv timed out")
        {
            TransportEvent::Payload { channel, payload } => {
                assert_eq!(channel, ChannelId::CONTROL);
                assert_eq!(payload.as_ref(), b"hello backend");
            }
            other => panic!("unexpected event: {other:?}"),
        }
        transport
            .send(ChannelId::CONTROL, Bytes::from_static(b"ack"))
            .await
            .expect("send ack");
        // Keep the connection alive until the client has read the ack and
        // closed; dropping the transport here would race the close.
        timeout(OP_TIMEOUT, async {
            loop {
                if transport.recv().await.is_closed() {
                    break;
                }
            }
        })
        .await
        .expect("client did not close in time");
    });

    let mut client = QuicClient::connect_with_backend(
        addr,
        "localhost",
        &certificate,
        config,
        ChannelMap::default_session(),
        &backend,
    )
    .await
    .expect("connect explicit userspace client");
    client
        .send(ChannelId::CONTROL, Bytes::from_static(b"hello backend"))
        .await
        .expect("send control");
    match timeout(OP_TIMEOUT, client.recv())
        .await
        .expect("recv timed out")
    {
        TransportEvent::Payload { channel, payload } => {
            assert_eq!(channel, ChannelId::CONTROL);
            assert_eq!(payload.as_ref(), b"ack");
        }
        other => panic!("unexpected event: {other:?}"),
    }
    client.close().await.expect("close client");
    server_task.await.expect("server task panicked");
}

#[test]
fn auto_falls_back_to_userspace_when_the_kernel_probe_fails() {
    let probe = KernelQuicProbe::detect();
    if matches!(probe.result(), KernelQuicProbeResult::Unavailable { .. }) {
        let status = ozma_transport::backend_status();
        assert_eq!(
            status.selected,
            Some(QuicBackendKind::Userspace),
            "auto must fall back: {}",
            status.detail
        );
    } else {
        // A kernel-capable host selects the kernel adapter only when libquic
        // also loads; otherwise auto still uses userspace.
        let status = ozma_transport::backend_status();
        let expected = if ozma_transport::quic::kernel_backend_ready() {
            QuicBackendKind::Kernel
        } else {
            QuicBackendKind::Userspace
        };
        assert_eq!(status.selected, Some(expected), "{}", status.detail);
    }
}

#[test]
fn explicit_kernel_is_a_typed_error_and_never_panics() {
    let probe = KernelQuicProbe::detect();
    match select_backend(BackendSelection::Kernel) {
        Ok(backend) => {
            // Only a build with the kernel adapter compiled can get here.
            assert!(probe.is_supported());
            assert_eq!(backend.kind(), QuicBackendKind::Kernel);
        }
        Err(QuicBackendError::BackendUnavailable { backend, message }) => {
            assert_eq!(backend, QuicBackendKind::Kernel);
            assert!(!message.is_empty());
        }
        Err(other) => panic!("unexpected typed error: {other:?}"),
    }
}
