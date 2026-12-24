// SPDX-License-Identifier: AGPL-3.0-only
//! Frame transports. Both ends exchange envelope bodies (strict JSON bytes)
//! through a pair of channels:
//!
//! * [`in_process`]: an in-memory pair for Rust capabilities linked into the
//!   core. No socket, no length prefix, no peer credentials; the same session
//!   engine, envelope rules, receipts, scopes and generation checks apply.
//! * [`unix`]: a Unix socket with 4-byte big-endian length-prefixed frames.

use std::time::Duration;

use tokio::sync::mpsc;
use tokio::task::{AbortHandle, JoinHandle};

use crate::fault::{Fault, FaultError};
use crate::wire::{check_length, MAX_FRAME_BYTES};

/// Bodies queued for writing. Each body is one encoded envelope.
pub type FrameTx = mpsc::Sender<Vec<u8>>;
/// Bodies read, or the reason the connection closed.
pub type FrameRx = mpsc::Receiver<Result<Vec<u8>, String>>;

const QUEUE: usize = 64;

/// One end of a connection.
pub struct Endpoint {
    pub tx: FrameTx,
    pub rx: FrameRx,
}

/// Owns the reader and writer tasks of a Unix framing endpoint.
///
/// Dropping the guard cancels both tasks immediately. [`Self::drain`] instead
/// waits (bounded) for the writer to flush queued frames and end after every
/// `FrameTx` is closed, then cancels the reader. A peer that never closes the
/// socket cannot leave either task orphaned.
pub struct TransportGuard {
    reader: Option<JoinHandle<()>>,
    reader_abort: AbortHandle,
    writer: Option<JoinHandle<()>>,
    writer_abort: AbortHandle,
}

impl TransportGuard {
    fn new(reader: JoinHandle<()>, writer: JoinHandle<()>) -> Self {
        let reader_abort = reader.abort_handle();
        let writer_abort = writer.abort_handle();
        Self {
            reader: Some(reader),
            reader_abort,
            writer: Some(writer),
            writer_abort,
        }
    }

    /// Cancel both transport tasks now.
    pub fn abort(&mut self) {
        self.reader_abort.abort();
        self.writer_abort.abort();
    }

    /// Wait up to `grace` for the writer to finish after the caller has
    /// closed/dropped every `FrameTx`, then cancel the reader. If the writer
    /// does not finish in time it is cancelled too.
    pub async fn drain(mut self, grace: Duration) {
        if let Some(writer) = self.writer.take() {
            if tokio::time::timeout(grace, writer).await.is_err() {
                self.writer_abort.abort();
            }
        }
        self.reader_abort.abort();
        self.reader.take();
    }
}

impl Drop for TransportGuard {
    fn drop(&mut self) {
        self.abort();
    }
}

/// Send one already-encoded frame (length prefix included) as a body.
pub async fn send_frame(tx: &FrameTx, frame: Vec<u8>) -> Result<(), FaultError> {
    let body = frame.get(4..).map(<[u8]>::to_vec).unwrap_or_default();
    tx.send(body)
        .await
        .map_err(|_| FaultError::new(Fault::Unavailable, "connection closed"))
}

/// An in-memory connection: `(core end, capability end)`.
pub fn in_process() -> (Endpoint, Endpoint) {
    let (a_tx, a_rx) = mpsc::channel::<Vec<u8>>(QUEUE);
    let (b_tx, b_rx) = mpsc::channel::<Vec<u8>>(QUEUE);
    (bridge(a_tx, b_rx, "core"), bridge(b_tx, a_rx, "capability"))
}

fn bridge(tx: FrameTx, mut peer: mpsc::Receiver<Vec<u8>>, name: &'static str) -> Endpoint {
    let (in_tx, in_rx) = mpsc::channel(QUEUE);
    let task = async move {
        while let Some(body) = peer.recv().await {
            if in_tx.send(Ok(body)).await.is_err() {
                return;
            }
        }
        let _ = in_tx.send(Err("peer closed".into())).await;
    };
    crate::spawn_named(&format!("ozma-capability-inproc-{name}"), task);
    Endpoint { tx, rx: in_rx }
}

#[cfg(unix)]
pub mod unix {
    //! Unix-socket framing and peer credentials.

    use std::os::fd::AsRawFd;

    use ozma_broker_contracts::PeerCredentials;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::UnixStream;
    use tokio::sync::mpsc;

    use super::{check_length, Endpoint, TransportGuard, MAX_FRAME_BYTES, QUEUE};

    /// Kernel-derived credentials of the peer of an accepted socket.
    pub fn peer_credentials(stream: &UnixStream) -> std::io::Result<PeerCredentials> {
        ozma_peer_credentials::peer_credentials(stream.as_raw_fd())
    }

    /// Run framing tasks over a connected socket.
    pub fn framed(stream: UnixStream, name: &str) -> Endpoint {
        let (endpoint, reader, writer) = spawn_framed(stream, name);
        // Detach as before: callers of the public legacy API own the lifetime
        // of their endpoint; no guard is returned.
        drop(reader);
        drop(writer);
        endpoint
    }

    /// [`framed`] with ownership of its reader/writer tasks returned as a
    /// [`TransportGuard`], for aborting failed handshakes and draining a
    /// graceful close.
    pub fn framed_owned(stream: UnixStream, name: &str) -> (Endpoint, TransportGuard) {
        let (endpoint, reader, writer) = spawn_framed(stream, name);
        (endpoint, TransportGuard::new(reader, writer))
    }

    fn spawn_framed(stream: UnixStream, name: &str) -> (Endpoint, tokio::task::JoinHandle<()>, tokio::task::JoinHandle<()>) {
        let (mut read, mut write) = stream.into_split();
        let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(QUEUE);
        let (in_tx, in_rx) = mpsc::channel(QUEUE);
        let reader = async move {
            loop {
                let mut prefix = [0u8; 4];
                if let Err(e) = read.read_exact(&mut prefix).await {
                    let _ = in_tx.send(Err(format!("read: {e}"))).await;
                    return;
                }
                let length = u32::from_be_bytes(prefix) as usize;
                if let Err(e) = check_length(length) {
                    let _ = in_tx.send(Err(e.to_string())).await;
                    return;
                }
                let mut body = vec![0u8; length];
                if let Err(e) = read.read_exact(&mut body).await {
                    let _ = in_tx.send(Err(format!("read: {e}"))).await;
                    return;
                }
                if in_tx.send(Ok(body)).await.is_err() {
                    return;
                }
            }
        };
        let writer = async move {
            while let Some(body) = out_rx.recv().await {
                if body.is_empty() || body.len() > MAX_FRAME_BYTES {
                    tracing::error!(len = body.len(), "refusing to write out-of-bounds frame");
                    break;
                }
                let mut frame = Vec::with_capacity(body.len() + 4);
                frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
                frame.extend_from_slice(&body);
                if write.write_all(&frame).await.is_err() {
                    break;
                }
            }
            let _ = write.shutdown().await;
        };
        let reader = crate::spawn_named(&format!("ozma-capability-read-{name}"), reader);
        let writer = crate::spawn_named(&format!("ozma-capability-write-{name}"), writer);
        (Endpoint { tx: out_tx, rx: in_rx }, reader, writer)
    }
}
