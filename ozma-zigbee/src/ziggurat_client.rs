//! Minimal client for Ziggurat's published WebSocket binary protocol.
//!
//! Protocol revision is pinned to upstream commit
//! `b846c8e7092d3a545561f5bf79f7d50784f28cda`. This client deliberately offers
//! frame exchange only; it does not yet implement coordinator provisioning,
//! persistence event handling, ZCL, or Ozma graph projection.

use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::{connect_async, tungstenite::Message};

pub const UPSTREAM_COMMIT: &str = "b846c8e7092d3a545561f5bf79f7d50784f28cda";
pub const PROTOCOL_VERSION: u8 = 2;
pub const MAX_FRAME_BYTES: usize = 4096;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("invalid websocket URL: {0}")]
    Url(String),
    #[error("WebSocket operation failed: {0}")]
    WebSocket(#[from] tokio_tungstenite::tungstenite::Error),
    #[error("unexpected WebSocket message type")]
    UnexpectedMessage,
    #[error("Ziggurat frame exceeds {MAX_FRAME_BYTES} bytes")]
    FrameTooLarge,
    #[error("malformed Ziggurat header")]
    MalformedHeader,
    #[error("unsupported frame type {0}")]
    UnsupportedFrameType(u8),
    #[error("COBS decode failed")]
    Cobs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameType {
    Request = 0,
    Response = 1,
    Event = 2,
    Notification = 3,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub command: u8,
    pub frame_type: FrameType,
    pub request_id: u16,
}

impl Header {
    pub fn decode(frame: &[u8]) -> Result<Self, ClientError> {
        if frame.len() < 3 {
            return Err(ClientError::MalformedHeader);
        }
        let packed = u16::from_le_bytes([frame[1], frame[2]]);
        let frame_type = match packed & 0b11 {
            0 => FrameType::Request,
            1 => FrameType::Response,
            2 => FrameType::Event,
            3 => FrameType::Notification,
            value => return Err(ClientError::UnsupportedFrameType(value as u8)),
        };
        Ok(Self {
            command: frame[0],
            frame_type,
            request_id: packed >> 2,
        })
    }

    pub fn encode(&self) -> Result<[u8; 3], ClientError> {
        if self.request_id >= 0x4000 {
            return Err(ClientError::MalformedHeader);
        }
        let packed = (self.request_id << 2) | self.frame_type as u16;
        let [low, high] = packed.to_le_bytes();
        Ok([self.command, low, high])
    }
}

pub struct ZigguratClient {
    socket: tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    next_request_id: u16,
}

impl ZigguratClient {
    pub async fn connect(url: &str) -> Result<Self, ClientError> {
        let (socket, _) = connect_async(url)
            .await
            .map_err(|error| {
                if matches!(error, tokio_tungstenite::tungstenite::Error::Url(_)) {
                    ClientError::Url(error.to_string())
                } else {
                    ClientError::WebSocket(error)
                }
            })?;
        Ok(Self { socket, next_request_id: 1 })
    }

    /// Send one opaque protocol request and receive one binary frame. Callers
    /// must demultiplex notifications/events in future API layers; this first
    /// client rejects non-matching responses rather than silently losing them.
    pub async fn request(&mut self, command: u8, payload: &[u8]) -> Result<Vec<u8>, ClientError> {
        let request_id = self.next_request_id;
        self.next_request_id = (request_id + 1) & 0x3fff;
        if self.next_request_id == 0 { self.next_request_id = 1; }
        let mut frame = Header { command, frame_type: FrameType::Request, request_id }.encode()?.to_vec();
        frame.extend_from_slice(payload);
        self.send_frame(&frame).await?;
        loop {
            let response = self.recv_frame().await?;
            let header = Header::decode(&response)?;
            if header.frame_type == FrameType::Response
                && header.command == command
                && header.request_id == request_id
            {
                return Ok(response);
            }
            return Err(ClientError::UnexpectedMessage);
        }
    }

    pub async fn send_frame(&mut self, frame: &[u8]) -> Result<(), ClientError> {
        if frame.len() > MAX_FRAME_BYTES { return Err(ClientError::FrameTooLarge); }
        self.socket.send(Message::Binary(frame.to_vec().into())).await?;
        Ok(())
    }

    pub async fn recv_frame(&mut self) -> Result<Vec<u8>, ClientError> {
        match self.socket.next().await {
            Some(Ok(Message::Binary(frame))) if frame.len() <= MAX_FRAME_BYTES => Ok(frame.to_vec()),
            Some(Ok(Message::Binary(_))) => Err(ClientError::FrameTooLarge),
            Some(Ok(Message::Close(_))) | None => Err(ClientError::UnexpectedMessage),
            Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Text(_) | Message::Frame(_))) => Err(ClientError::UnexpectedMessage),
            Some(Err(error)) => Err(ClientError::WebSocket(error)),
        }
    }
}

/// Encode/decode the COBS zero-delimited framing used by the stdio/serial path.
pub fn encode_cobs_frame(frame: &[u8]) -> Result<Vec<u8>, ClientError> {
    if frame.len() > MAX_FRAME_BYTES { return Err(ClientError::FrameTooLarge); }
    let mut encoded = cobs::encode_vec(frame);
    encoded.push(0);
    Ok(encoded)
}

pub fn decode_cobs_frame(encoded: &[u8]) -> Result<Vec<u8>, ClientError> {
    let encoded = encoded.strip_suffix(&[0]).unwrap_or(encoded);
    let decoded = cobs::decode_vec(encoded).map_err(|_| ClientError::Cobs)?;
    if decoded.len() > MAX_FRAME_BYTES { return Err(ClientError::FrameTooLarge); }
    Ok(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_header_matches_upstream_layout() {
        let header = Header { command: 0x20, frame_type: FrameType::Response, request_id: 42 };
        let bytes = header.encode().unwrap();
        assert_eq!(bytes, [0x20, (42u16 << 2 | 1) as u8, ((42u16 << 2 | 1) >> 8) as u8]);
        assert_eq!(Header::decode(&bytes).unwrap(), header);
    }

    #[test]
    fn cobs_framing_round_trips_binary_frames() {
        let frame = [0, 0x20, 0xff, 0];
        let encoded = encode_cobs_frame(&frame).unwrap();
        assert_eq!(encoded.last(), Some(&0));
        assert_eq!(decode_cobs_frame(&encoded).unwrap(), frame);
    }

    #[test]
    fn cobs_framing_rejects_oversized_input() {
        assert!(matches!(encode_cobs_frame(&vec![1; MAX_FRAME_BYTES + 1]), Err(ClientError::FrameTooLarge)));
    }
}
