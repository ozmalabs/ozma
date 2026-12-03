// SPDX-License-Identifier: AGPL-3.0-only
//! Kernel QUIC backend selection and live acceptance.
//!
//! The live test needs `CONFIG_IP_QUIC=m` (module `quic`) and libquic plus
//! GnuTLS on the loader path. It is `#[ignore]`d and additionally guarded by
//! `OZMA_KERNEL_QUIC_TEST=1`, so an ordinary `cargo test` neither runs it nor
//! fails when the host lacks the module or library.

use std::time::Duration;

use bytes::Bytes;
use ozma_transport::quic::{
    kernel_backend_ready, select_backend, BackendSelection, KernelQuicBackend, QuicBackend,
    QuicBackendError, QuicBackendKind, QuicClient, QuicConfig, QuicServer,
};
use ozma_transport::{ChannelId, ChannelMap, SessionTransport, TransportEvent};
use tokio::time::timeout;

const OP_TIMEOUT: Duration = Duration::from_secs(10);

fn config() -> QuicConfig {
    QuicConfig::default().with_handshake_timeout(Duration::from_secs(5))
}

#[test]
fn kernel_backend_construction_matches_the_readiness_report() {
    match KernelQuicBackend::new() {
        Ok(backend) => {
            assert!(kernel_backend_ready());
            assert!(backend.is_ready());
            assert_eq!(backend.kind(), QuicBackendKind::Kernel);
        }
        Err(QuicBackendError::BackendUnavailable { backend, message }) => {
            assert_eq!(backend, QuicBackendKind::Kernel);
            assert!(!kernel_backend_ready());
            assert!(!message.is_empty());
        }
        Err(other) => panic!("unexpected typed kernel error: {other:?}"),
    }
}

#[test]
fn auto_uses_userspace_unless_the_kernel_datapath_is_ready() {
    let status = ozma_transport::backend_status();
    let expected = if kernel_backend_ready() {
        QuicBackendKind::Kernel
    } else {
        QuicBackendKind::Userspace
    };
    assert_eq!(status.selected, Some(expected), "{}", status.detail);
}

#[test]
fn explicit_kernel_never_falls_back_silently() {
    match select_backend(BackendSelection::Kernel) {
        Ok(backend) => {
            assert!(kernel_backend_ready());
            assert_eq!(backend.kind(), QuicBackendKind::Kernel);
        }
        Err(QuicBackendError::BackendUnavailable { backend, message }) => {
            assert_eq!(backend, QuicBackendKind::Kernel);
            assert!(!kernel_backend_ready());
            assert!(!message.is_empty());
        }
        Err(other) => panic!("unexpected typed kernel error: {other:?}"),
    }
}

/// Live echo: one reliable control message and one unreliable datagram over a
/// real kernel QUIC connection.
///
/// Run with:
/// `OZMA_KERNEL_QUIC_TEST=1 cargo test -p ozma-transport --features kernel-quic
/// --test quic_kernel -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the kernel `quic` module and libquic; set OZMA_KERNEL_QUIC_TEST=1"]
async fn live_kernel_quic_echoes_a_stream_and_a_datagram() {
    if std::env::var("OZMA_KERNEL_QUIC_TEST").as_deref() != Ok("1") {
        eprintln!("skipping live kernel QUIC test: OZMA_KERNEL_QUIC_TEST != 1");
        return;
    }
    if !kernel_backend_ready() {
        eprintln!(
            "skipping live kernel QUIC test: {}",
            ozma_transport::backend_status().detail
        );
        return;
    }
    let backend = KernelQuicBackend::new().expect("kernel backend is ready");
    let server = QuicServer::bind_with_backend(
        "127.0.0.1:0".parse().unwrap(),
        config(),
        ChannelMap::default_session(),
        &backend,
    )
    .expect("bind kernel QUIC listener");
    assert_eq!(server.backend(), QuicBackendKind::Kernel);
    let address = server.local_addr().expect("listener address");
    let certificate = server.certificate_der().to_vec();

    let server_task = tokio::spawn(async move {
        let mut transport = timeout(OP_TIMEOUT, server.accept())
            .await
            .expect("accept timed out")
            .expect("accept kernel connection");
        match timeout(OP_TIMEOUT, transport.recv())
            .await
            .expect("control receive timed out")
        {
            TransportEvent::Payload { channel, payload } => {
                assert_eq!(channel, ChannelId::CONTROL);
                assert_eq!(payload.as_ref(), b"kernel-hello");
            }
            other => panic!("unexpected server event: {other:?}"),
        }
        transport
            .send(ChannelId::CONTROL, Bytes::from_static(b"kernel-ack"))
            .await
            .expect("send control ack");
        match timeout(OP_TIMEOUT, transport.recv())
            .await
            .expect("datagram receive timed out")
        {
            TransportEvent::Datagram { channel, payload } => {
                assert_eq!(channel, ChannelId::VIDEO);
                assert_eq!(payload.as_ref(), b"kernel-media");
            }
            other => panic!("unexpected server event: {other:?}"),
        }
        transport
            .send(ChannelId::VIDEO, Bytes::from_static(b"kernel-media-ack"))
            .await
            .expect("send datagram ack");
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
        address,
        "localhost",
        &certificate,
        config(),
        ChannelMap::default_session(),
        &backend,
    )
    .await
    .expect("connect kernel QUIC client");
    client
        .send(ChannelId::CONTROL, Bytes::from_static(b"kernel-hello"))
        .await
        .expect("send control");
    match timeout(OP_TIMEOUT, client.recv())
        .await
        .expect("control ack timed out")
    {
        TransportEvent::Payload { channel, payload } => {
            assert_eq!(channel, ChannelId::CONTROL);
            assert_eq!(payload.as_ref(), b"kernel-ack");
        }
        other => panic!("unexpected client event: {other:?}"),
    }
    client
        .send(ChannelId::VIDEO, Bytes::from_static(b"kernel-media"))
        .await
        .expect("send datagram");
    match timeout(OP_TIMEOUT, client.recv())
        .await
        .expect("datagram ack timed out")
    {
        TransportEvent::Datagram { channel, payload } => {
            assert_eq!(channel, ChannelId::VIDEO);
            assert_eq!(payload.as_ref(), b"kernel-media-ack");
        }
        other => panic!("unexpected client event: {other:?}"),
    }
    client.close().await.expect("close client");
    timeout(OP_TIMEOUT, server_task)
        .await
        .expect("server task timed out")
        .expect("server task panicked");
}
