//! Minimal client for Ziggurat's published WebSocket binary protocol.
//!
//! Protocol revision is pinned to upstream commit
//! `b846c8e7092d3a545561f5bf79f7d50784f28cda`. This client deliberately offers
//! frame exchange only; it does not yet implement coordinator provisioning,
//! persistence event handling, ZCL, or Ozma graph projection.

use futures_util::{SinkExt, StreamExt};
use std::collections::VecDeque;
use tokio_tungstenite::{connect_async, tungstenite::Message};

pub const UPSTREAM_COMMIT: &str = "b846c8e7092d3a545561f5bf79f7d50784f28cda";
pub const PROTOCOL_VERSION: u8 = 2;
pub const MAX_FRAME_BYTES: usize = 4096;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("invalid websocket URL: {0}")]
    Url(String),
    #[error("WebSocket operation failed: {0}")]
    #[allow(clippy::result_large_err)]
    WebSocket(#[source] Box<tokio_tungstenite::tungstenite::Error>),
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
    #[error("malformed Ziggurat response")]
    MalformedResponse,
    #[error("response command or request ID did not match request")]
    ResponseMismatch,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProtocolFrame {
    pub header: Header,
    pub payload: Vec<u8>,
}

impl ProtocolFrame {
    pub fn decode(bytes: &[u8]) -> Result<Self, ClientError> {
        if bytes.len() > MAX_FRAME_BYTES {
            return Err(ClientError::FrameTooLarge);
        }
        let header = Header::decode(bytes)?;
        Ok(Self {
            header,
            payload: bytes[3..].to_vec(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResponseStatus {
    Ok,
    Error(u8),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProtocolResponse {
    pub frame: ProtocolFrame,
    pub status: ResponseStatus,
    pub body: Vec<u8>,
}

impl ProtocolResponse {
    pub fn decode(frame: ProtocolFrame) -> Result<Self, ClientError> {
        if frame.header.frame_type != FrameType::Response || frame.payload.is_empty() {
            return Err(ClientError::MalformedResponse);
        }
        let status = if frame.payload[0] == 0 {
            ResponseStatus::Ok
        } else {
            ResponseStatus::Error(frame.payload[0])
        };
        Ok(Self {
            body: frame.payload[1..].to_vec(),
            frame,
            status,
        })
    }
}

pub struct ZigguratClient {
    socket: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    next_request_id: u16,
    pending_frames: VecDeque<ProtocolFrame>,
}

impl ZigguratClient {
    #[allow(clippy::result_large_err)]
    pub async fn connect(url: &str) -> Result<Self, ClientError> {
        let (socket, _) = connect_async(url).await.map_err(|error| {
            if matches!(error, tokio_tungstenite::tungstenite::Error::Url(_)) {
                ClientError::Url(error.to_string())
            } else {
                ClientError::WebSocket(Box::new(error))
            }
        })?;
        Ok(Self {
            socket,
            next_request_id: 1,
            pending_frames: VecDeque::new(),
        })
    }

    /// Send one opaque protocol request and await its matching response.
    #[allow(clippy::result_large_err)]
    pub async fn request(&mut self, command: u8, payload: &[u8]) -> Result<Vec<u8>, ClientError> {
        let request_id = self.next_request_id;
        self.next_request_id = (request_id + 1) & 0x3fff;
        if self.next_request_id == 0 {
            self.next_request_id = 1;
        }
        let mut frame = Header {
            command,
            frame_type: FrameType::Request,
            request_id,
        }
        .encode()?
        .to_vec();
        frame.extend_from_slice(payload);
        self.send_frame(&frame).await?;
        self.request_matching(command, request_id).await
    }

    #[allow(clippy::result_large_err)]
    pub async fn request_matching(
        &mut self,
        command: u8,
        request_id: u16,
    ) -> Result<Vec<u8>, ClientError> {
        loop {
            let response = self.recv_frame().await?;
            let decoded = ProtocolFrame::decode(&response)?;
            match decoded.header.frame_type {
                FrameType::Response
                    if decoded.header.command == command
                        && decoded.header.request_id == request_id =>
                {
                    return Ok(response)
                }
                FrameType::Response => return Err(ClientError::ResponseMismatch),
                FrameType::Event | FrameType::Notification => {
                    self.pending_frames.push_back(decoded)
                }
                FrameType::Request => return Err(ClientError::UnexpectedMessage),
            }
        }
    }

    pub fn try_next_async_frame(&mut self) -> Option<ProtocolFrame> {
        self.pending_frames.pop_front()
    }

    #[allow(clippy::result_large_err)]
    pub async fn send_frame(&mut self, frame: &[u8]) -> Result<(), ClientError> {
        if frame.len() > MAX_FRAME_BYTES {
            return Err(ClientError::FrameTooLarge);
        }
        self.socket
            .send(Message::Binary(frame.to_vec().into()))
            .await
            .map_err(|error| ClientError::WebSocket(Box::new(error)))?;
        Ok(())
    }

    #[allow(clippy::result_large_err)]
    pub async fn recv_frame(&mut self) -> Result<Vec<u8>, ClientError> {
        match self.socket.next().await {
            Some(Ok(Message::Binary(frame))) if frame.len() <= MAX_FRAME_BYTES => {
                Ok(frame.to_vec())
            }
            Some(Ok(Message::Binary(_))) => Err(ClientError::FrameTooLarge),
            Some(Ok(Message::Close(_))) | None => Err(ClientError::UnexpectedMessage),
            Some(Ok(
                Message::Ping(_) | Message::Pong(_) | Message::Text(_) | Message::Frame(_),
            )) => Err(ClientError::UnexpectedMessage),
            Some(Err(error)) => Err(ClientError::WebSocket(Box::new(error))),
        }
    }

    #[allow(clippy::result_large_err)]
    pub async fn recv_async_frame(&mut self) -> Result<ProtocolFrame, ClientError> {
        if let Some(frame) = self.pending_frames.pop_front() {
            return Ok(frame);
        }
        ProtocolFrame::decode(&self.recv_frame().await?)
    }
}

/// Encode/decode the COBS zero-delimited framing used by the stdio/serial path.
pub fn encode_cobs_frame(frame: &[u8]) -> Result<Vec<u8>, ClientError> {
    if frame.len() > MAX_FRAME_BYTES {
        return Err(ClientError::FrameTooLarge);
    }
    let mut encoded = cobs::encode_vec(frame);
    encoded.push(0);
    Ok(encoded)
}

pub fn decode_cobs_frame(encoded: &[u8]) -> Result<Vec<u8>, ClientError> {
    let encoded = encoded.strip_suffix(&[0]).unwrap_or(encoded);
    let decoded = cobs::decode_vec(encoded).map_err(|_| ClientError::Cobs)?;
    if decoded.len() > MAX_FRAME_BYTES {
        return Err(ClientError::FrameTooLarge);
    }
    Ok(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_header_matches_upstream_layout() {
        let header = Header {
            command: 0x20,
            frame_type: FrameType::Response,
            request_id: 42,
        };
        let bytes = header.encode().unwrap();
        assert_eq!(
            bytes,
            [0x20, (42u16 << 2 | 1) as u8, ((42u16 << 2 | 1) >> 8) as u8]
        );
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
        assert!(matches!(
            encode_cobs_frame(&vec![1; MAX_FRAME_BYTES + 1]),
            Err(ClientError::FrameTooLarge)
        ));
    }

    #[test]
    fn response_decoder_requires_response_type_and_status_byte() {
        let frame = ProtocolFrame {
            header: Header {
                command: 0x20,
                frame_type: FrameType::Response,
                request_id: 4,
            },
            payload: vec![0, 9, 8],
        };
        let response = ProtocolResponse::decode(frame).unwrap();
        assert_eq!(response.status, ResponseStatus::Ok);
        assert_eq!(response.body, [9, 8]);
        let malformed = ProtocolFrame {
            header: Header {
                command: 1,
                frame_type: FrameType::Response,
                request_id: 1,
            },
            payload: vec![],
        };
        assert!(matches!(
            ProtocolResponse::decode(malformed),
            Err(ClientError::MalformedResponse)
        ));
    }
}
