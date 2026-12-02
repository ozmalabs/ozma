//! Server-side v2 admission for an already-open controller service channel.
//!
//! The caller owns SDP negotiation and must bind this function to the exact
//! `PendingServiceSession` whose offer was answered. The service payload never
//! passes through Connect: only the signed transcript is submitted to consume.

use std::{fmt, sync::Arc, time::Duration};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use bytes::Bytes;
use ring::signature::{Ed25519KeyPair, KeyPair};
use tokio::{sync::mpsc, time::timeout};
use uuid::Uuid;
use webrtc::{
    data_channel::{data_channel_state::RTCDataChannelState, RTCDataChannel},
    peer_connection::RTCPeerConnection,
};

use crate::{
    connect_adapter::{
        encode_transcript_field, ConnectAdapterClient, ConnectAdapterError, ConsumeServiceSession,
        PendingServiceSession, ServiceSessionLease,
    },
    service_channel_crypto::{
        adapter_channel_hello, decode_service_channel_control_message,
        decode_service_channel_handshake_message, encode_service_channel_control_message,
        encode_service_channel_handshake_message, ChannelRoleName, ServiceChannelCipher,
        ServiceChannelContext, ServiceChannelControlMessage, ServiceChannelCryptoError,
        ServiceChannelHandshakeMessage, MAX_SERVICE_CHANNEL_FRAME_BYTES,
        MAX_SERVICE_CHANNEL_HANDSHAKE_MESSAGE_BYTES,
    },
};

const CHANNEL_LABEL: &str = "ozma-service-rpc-v1";
const CHANNEL_OPEN_TIMEOUT: Duration = Duration::from_secs(30);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_QUEUED_MESSAGES: usize = 8;

#[derive(Debug)]
pub enum AdapterHandshakeError {
    WrongChannel,
    ChannelClosed,
    Timeout,
    InvalidMessage,
    Crypto,
    Connect(ConnectAdapterError),
    WebRtc,
}

impl fmt::Display for AdapterHandshakeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::WrongChannel => "service DataChannel is not supported",
            Self::ChannelClosed => "service DataChannel closed during admission",
            Self::Timeout => "service DataChannel admission timed out",
            Self::InvalidMessage => "service DataChannel admission message is invalid",
            Self::Crypto => "service DataChannel authentication failed",
            Self::Connect(_) => "Connect did not admit the service channel",
            Self::WebRtc => "service DataChannel transport failed",
        })
    }
}

impl std::error::Error for AdapterHandshakeError {}

impl From<ConnectAdapterError> for AdapterHandshakeError {
    fn from(error: ConnectAdapterError) -> Self {
        Self::Connect(error)
    }
}

/// An admitted service channel. The caller may dispatch only the fixed RPC
/// contract after receiving this value.
pub struct AdmittedServiceChannel {
    pub session_id: Uuid,
    pub lease: ServiceSessionLease,
    pub peer_connection: Arc<RTCPeerConnection>,
    pub data_channel: Arc<RTCDataChannel>,
    pub cipher: ServiceChannelCipher,
    incoming: mpsc::Receiver<Vec<u8>>,
}

impl AdmittedServiceChannel {
    /// Receive one bounded encrypted service frame.
    pub async fn receive(&mut self) -> Result<Vec<u8>, AdapterHandshakeError> {
        let frame = timeout(HANDSHAKE_TIMEOUT, self.incoming.recv())
            .await
            .map_err(|_| AdapterHandshakeError::Timeout)?
            .ok_or(AdapterHandshakeError::ChannelClosed)?;
        if frame.len() > MAX_SERVICE_CHANNEL_FRAME_BYTES {
            return Err(AdapterHandshakeError::InvalidMessage);
        }
        self.cipher
            .decrypt(&frame)
            .map_err(|_| AdapterHandshakeError::Crypto)
    }

    /// Encrypt and send one bounded service frame.
    pub async fn send(&mut self, plaintext: &[u8]) -> Result<(), AdapterHandshakeError> {
        let frame = self
            .cipher
            .encrypt(plaintext)
            .map_err(|_| AdapterHandshakeError::Crypto)?;
        self.data_channel
            .send(&Bytes::from(frame))
            .await
            .map_err(|_| AdapterHandshakeError::WebRtc)
            .map(|_| ())
    }

    /// Close this channel and its peer connection.
    pub async fn close(&self) {
        let _ = self.data_channel.close().await;
        let _ = self.peer_connection.close().await;
    }

    /// Renew the Connect lease until the channel closes. Any renewal failure
    /// closes both WebRTC objects before returning the sanitized error.
    pub async fn maintain_lease(
        self: Arc<Self>,
        connect: Arc<ConnectAdapterClient>,
    ) -> Result<(), AdapterHandshakeError> {
        loop {
            tokio::time::sleep(Duration::from_secs(3)).await;
            if self.data_channel.ready_state() == RTCDataChannelState::Closed {
                return Ok(());
            }
            let renewed = timeout(Duration::from_secs(4), connect.renew(self.session_id))
                .await
                .map_err(|_| AdapterHandshakeError::Timeout)
                .and_then(|result| result.map_err(AdapterHandshakeError::Connect));
            match renewed {
                Ok(lease) if lease.session_id == self.session_id => {}
                Ok(_) => {
                    self.close().await;
                    return Err(AdapterHandshakeError::InvalidMessage);
                }
                Err(error) => {
                    self.close().await;
                    return Err(error);
                }
            }
        }
    }
}

/// Authenticate a client's v2 handshake and consume its Connect grant.
///
/// Ordering is security-critical: verify the client's Finished MAC, send the
/// adapter Finished MAC, receive encrypted ClientReady, call private Connect
/// consume (which verifies the enrolled client signature and grant tuple),
/// then send encrypted Admitted. No RPC is enabled before this returns.
pub async fn admit_data_channel(
    connect: &ConnectAdapterClient,
    pending: &PendingServiceSession,
    app_signing_key: &Ed25519KeyPair,
    peer_connection: Arc<RTCPeerConnection>,
    data_channel: Arc<RTCDataChannel>,
) -> Result<AdmittedServiceChannel, AdapterHandshakeError> {
    if data_channel.label() != CHANNEL_LABEL {
        return Err(AdapterHandshakeError::WrongChannel);
    }
    let pinned_key = STANDARD
        .decode(&pending.adapter_channel_signing_public_key)
        .map_err(|_| AdapterHandshakeError::InvalidMessage)?;
    if pinned_key.as_slice() != app_signing_key.public_key().as_ref()
        || STANDARD.encode(&pinned_key) != pending.adapter_channel_signing_public_key
    {
        return Err(AdapterHandshakeError::InvalidMessage);
    }
    let mut incoming = install_bounded_message_receiver(&data_channel);
    wait_for_open(&data_channel).await?;

    let client_hello = match receive_handshake(&mut incoming).await? {
        ServiceChannelHandshakeMessage::ClientHello(hello) => hello,
        _ => return Err(AdapterHandshakeError::InvalidMessage),
    };
    let context = ServiceChannelContext {
        session_id: pending.session_id,
        device_id: pending.device_id,
        controller_id: pending.controller_id,
        adapter_id: pending.adapter_id,
        client_nonce: client_hello.client_nonce,
        adapter_challenge: [0; 32],
    };
    let (adapter_hello, mut cipher) =
        adapter_channel_hello(&context, &client_hello, app_signing_key)
            .map_err(|_| AdapterHandshakeError::Crypto)?;
    send_handshake(
        &data_channel,
        &ServiceChannelHandshakeMessage::AdapterHello(adapter_hello.clone()),
    )
    .await?;

    let proof = match receive_handshake(&mut incoming).await? {
        ServiceChannelHandshakeMessage::ClientProof { proof, finished } => {
            cipher
                .verify_finished(ChannelRoleName::Client, &finished)
                .map_err(|_| AdapterHandshakeError::Crypto)?;
            proof
        }
        _ => return Err(AdapterHandshakeError::InvalidMessage),
    };
    let adapter_finished = cipher.finished(ChannelRoleName::Adapter);
    send_handshake(
        &data_channel,
        &ServiceChannelHandshakeMessage::AdapterFinished(adapter_finished),
    )
    .await?;

    let ready_frame = receive_frame(&mut incoming).await?;
    let ready = cipher
        .decrypt(&ready_frame)
        .map_err(|_| AdapterHandshakeError::Crypto)?;
    if decode_service_channel_control_message(&ready)
        != Ok(ServiceChannelControlMessage::ClientReady)
    {
        return Err(AdapterHandshakeError::InvalidMessage);
    }

    let consume = ConsumeServiceSession {
        session_id: pending.session_id,
        client_nonce: encode_transcript_field(&client_hello.client_nonce),
        adapter_challenge: encode_transcript_field(&adapter_hello.adapter_challenge),
        client_ephemeral_key: encode_transcript_field(&client_hello.client_ephemeral_key),
        adapter_ephemeral_key: encode_transcript_field(&adapter_hello.adapter_ephemeral_key),
        signature: encode_transcript_field(&proof.signature),
        adapter_signature: encode_transcript_field(&adapter_hello.signature),
    };
    let lease = connect.consume(&consume).await?;
    if lease.session_id != pending.session_id {
        return Err(AdapterHandshakeError::InvalidMessage);
    }

    let admitted = encode_service_channel_control_message(ServiceChannelControlMessage::Admitted);
    let admitted_frame = cipher
        .encrypt(&admitted)
        .map_err(|_| AdapterHandshakeError::Crypto)?;
    data_channel
        .send(&Bytes::from(admitted_frame))
        .await
        .map_err(|_| AdapterHandshakeError::WebRtc)?;

    Ok(AdmittedServiceChannel {
        session_id: pending.session_id,
        lease,
        peer_connection,
        data_channel,
        cipher,
        incoming,
    })
}

async fn wait_for_open(channel: &RTCDataChannel) -> Result<(), AdapterHandshakeError> {
    timeout(CHANNEL_OPEN_TIMEOUT, async {
        loop {
            match channel.ready_state() {
                RTCDataChannelState::Open => return Ok(()),
                RTCDataChannelState::Closed => return Err(AdapterHandshakeError::ChannelClosed),
                _ => tokio::time::sleep(Duration::from_millis(25)).await,
            }
        }
    })
    .await
    .map_err(|_| AdapterHandshakeError::Timeout)?
}

fn install_bounded_message_receiver(channel: &Arc<RTCDataChannel>) -> mpsc::Receiver<Vec<u8>> {
    let (sender, receiver) = mpsc::channel(MAX_QUEUED_MESSAGES);
    let channel_for_callback = channel.clone();
    channel.on_message(Box::new(move |message| {
        let sender = sender.clone();
        let channel = channel_for_callback.clone();
        Box::pin(async move {
            if message.data.len() > MAX_SERVICE_CHANNEL_FRAME_BYTES
                || sender.try_send(message.data.to_vec()).is_err()
            {
                let _ = channel.close().await;
            }
        })
    }));
    receiver
}

async fn receive_handshake(
    incoming: &mut mpsc::Receiver<Vec<u8>>,
) -> Result<ServiceChannelHandshakeMessage, AdapterHandshakeError> {
    let frame = receive_frame(incoming).await?;
    if frame.len() > MAX_SERVICE_CHANNEL_HANDSHAKE_MESSAGE_BYTES {
        return Err(AdapterHandshakeError::InvalidMessage);
    }
    decode_service_channel_handshake_message(&frame).map_err(map_crypto_error)
}

async fn receive_frame(
    incoming: &mut mpsc::Receiver<Vec<u8>>,
) -> Result<Vec<u8>, AdapterHandshakeError> {
    timeout(HANDSHAKE_TIMEOUT, incoming.recv())
        .await
        .map_err(|_| AdapterHandshakeError::Timeout)?
        .ok_or(AdapterHandshakeError::ChannelClosed)
}

async fn send_handshake(
    channel: &RTCDataChannel,
    message: &ServiceChannelHandshakeMessage,
) -> Result<(), AdapterHandshakeError> {
    let encoded = encode_service_channel_handshake_message(message);
    channel
        .send(&Bytes::from(encoded))
        .await
        .map_err(|_| AdapterHandshakeError::WebRtc)
        .map(|_| ())
}

fn map_crypto_error(_error: ServiceChannelCryptoError) -> AdapterHandshakeError {
    AdapterHandshakeError::Crypto
}
