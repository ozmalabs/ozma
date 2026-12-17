// SPDX-License-Identifier: AGPL-3.0-only
//! Stream windows and acknowledgements (A4.1 "http and stream").
//!
//! A sender keeps at most `stream_window` unacknowledged frames per stream; a
//! `close` chunk may exceed a full window by one. A frame unacknowledged for
//! the route's `timeout_ms` abandons the stream (close 1011, outcome
//! `uncertain`). A receiver checks order and window and acknowledges a frame
//! once it has consumed it.

use std::collections::{BTreeMap, HashMap};

use crate::fault::{Fault, FaultError};
use crate::wire::{ChunkKind, StreamPayload};

/// WebSocket close code: message too big / body over `max_body_bytes`.
pub const CLOSE_TOO_BIG: u16 = 1009;
/// Close code: aborted body, abandoned stream, or handler failure.
pub const CLOSE_ABORTED: u16 = 1011;
pub const CLOSE_NORMAL: u16 = 1000;

/// Result of trying to send one frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Send {
    Sent(u64),
    Blocked,
}

/// Sender side of one stream direction.
#[derive(Debug, Clone)]
pub struct StreamSender {
    window: usize,
    ack_timeout_ms: u64,
    seq: u64,
    unacked: BTreeMap<u64, u64>,
}

impl StreamSender {
    pub fn new(window: usize, ack_timeout_ms: u64) -> Self {
        Self {
            window,
            ack_timeout_ms,
            seq: 0,
            unacked: BTreeMap::new(),
        }
    }

    /// Reserve the next sequence number, or `Blocked` when the window is full.
    pub fn send(&mut self, chunk: ChunkKind, now_ms: u64) -> Send {
        if chunk != ChunkKind::Close && self.unacked.len() >= self.window {
            return Send::Blocked;
        }
        let seq = self.seq;
        self.unacked.insert(seq, now_ms);
        self.seq += 1;
        Send::Sent(seq)
    }

    pub fn ack(&mut self, seq: u64) {
        self.unacked.remove(&seq);
    }

    /// Whether a frame has waited `ack_timeout_ms` for its acknowledgement.
    pub fn abandoned(&self, now_ms: u64) -> bool {
        self.unacked
            .values()
            .any(|sent| now_ms.saturating_sub(*sent) >= self.ack_timeout_ms)
    }

    /// The earliest time at which [`abandoned`](Self::abandoned) becomes true.
    pub fn next_deadline(&self) -> Option<u64> {
        self.unacked.values().min().map(|t| t + self.ack_timeout_ms)
    }

    pub fn unacked(&self) -> usize {
        self.unacked.len()
    }
}

/// Receiver-side order and window tracking for streams of one connection.
#[derive(Debug, Clone, Default)]
pub struct StreamReceiver {
    window: usize,
    streams: HashMap<String, Inbound>,
}

#[derive(Debug, Clone)]
struct Inbound {
    next_seq: u64,
    unacked: usize,
    drop: bool,
    kind: Option<StreamKind>,
}

/// What a stream carries, once known: an HTTP body, WebSocket messages, or
/// (ABI 1.1) a streamed rpc body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StreamKind {
    Http,
    Websocket,
    Rpc,
}

/// What the receiver does with an accepted frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disposition {
    /// Hand it to the application, then acknowledge.
    Consume,
    /// Acknowledge and drop (replayed or already answered exchange).
    Drop,
}

impl StreamReceiver {
    pub fn new(window: usize) -> Self {
        Self {
            window,
            streams: HashMap::new(),
        }
    }

    /// Open a stream (the `http` exchange it belongs to was sent or received).
    pub fn open(&mut self, stream: &str) {
        self.open_at(stream, 0, 0);
    }

    /// Open with explicit counters (used by vectors).
    pub fn open_at(&mut self, stream: &str, next_seq: u64, unacked: usize) {
        self.streams.insert(
            stream.to_string(),
            Inbound {
                next_seq,
                unacked,
                drop: false,
                kind: None,
            },
        );
    }

    /// Record what a stream carries, which decides the chunk kinds it
    /// accepts.
    pub fn set_kind(&mut self, stream: &str, kind: StreamKind) {
        if let Some(s) = self.streams.get_mut(stream) {
            s.kind = Some(kind);
        }
    }

    pub fn kind(&self, stream: &str) -> Option<StreamKind> {
        self.streams.get(stream).and_then(|s| s.kind)
    }

    /// Mark a stream's remaining frames to be acknowledged and dropped.
    pub fn drop_stream(&mut self, stream: &str) {
        if let Some(s) = self.streams.get_mut(stream) {
            s.drop = true;
        }
    }

    pub fn is_open(&self, stream: &str) -> bool {
        self.streams.contains_key(stream)
    }

    /// Check a frame: `not_found` for an unknown or closed stream,
    /// `invalid_request` for a gap or repeat, `resource_exhausted` past the
    /// window (a `close` may exceed a full window by one).
    pub fn receive(&mut self, p: &StreamPayload) -> Result<Disposition, FaultError> {
        let Some(s) = self.streams.get_mut(&p.stream) else {
            return Err(FaultError::new(
                Fault::NotFound,
                format!("no open stream {}", p.stream),
            ));
        };
        if p.seq != s.next_seq {
            return Err(FaultError::new(
                Fault::InvalidRequest,
                format!("stream {} expected seq {}", p.stream, s.next_seq),
            ));
        }
        match s.kind {
            Some(StreamKind::Http | StreamKind::Rpc) if matches!(p.chunk, ChunkKind::Text | ChunkKind::Binary) => {
                return Err(FaultError::new(
                    Fault::InvalidRequest,
                    format!("{:?} chunk on a body stream", p.chunk),
                ));
            }
            Some(StreamKind::Http | StreamKind::Rpc) if p.continues.is_some() => {
                return Err(FaultError::new(Fault::InvalidRequest, "continues is for WebSocket messages"));
            }
            Some(StreamKind::Websocket) if p.chunk == ChunkKind::Data => {
                return Err(FaultError::new(Fault::InvalidRequest, "data chunk on a WebSocket stream"));
            }
            _ => {}
        }
        if p.chunk != ChunkKind::Close && s.unacked >= self.window {
            return Err(FaultError::new(
                Fault::ResourceExhausted,
                format!("stream {} has {} unacknowledged frames", p.stream, self.window),
            ));
        }
        s.next_seq += 1;
        s.unacked += 1;
        let disposition = if s.drop {
            Disposition::Drop
        } else {
            Disposition::Consume
        };
        if p.chunk == ChunkKind::Close {
            self.streams.remove(&p.stream);
        }
        Ok(disposition)
    }

    /// The application consumed one frame of `stream`.
    pub fn consumed(&mut self, stream: &str) {
        if let Some(s) = self.streams.get_mut(stream) {
            s.unacked = s.unacked.saturating_sub(1);
        }
    }

    pub fn close(&mut self, stream: &str) {
        self.streams.remove(stream);
    }
}
