//! Server-side v2 admission for an already-open controller service channel.
//!
//! The caller owns SDP negotiation and must bind this function to the exact
//! `PendingServiceSession` whose offer was answered. The service payload never
//! passes through Connect: only the signed transcript is submitted to consume.

use std::{
    fmt,
    net::IpAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use bytes::Bytes;
use ring::signature::{Ed25519KeyPair, KeyPair};
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};
use uuid::Uuid;
use webrtc::{
    api::{media_engine::MediaEngine, setting_engine::SettingEngine, APIBuilder},
    data_channel::{data_channel_state::RTCDataChannelState, RTCDataChannel},
    ice::udp_network::{EphemeralUDP, UDPNetwork},
    ice_transport::{ice_candidate::RTCIceCandidateInit, ice_server::RTCIceServer},
    peer_connection::{
        configuration::RTCConfiguration, sdp::session_description::RTCSessionDescription,
        RTCPeerConnection,
    },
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
const SERVICE_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_QUEUED_MESSAGES: usize = 8;
const SIGNAL_SETUP_TIMEOUT: Duration = Duration::from_secs(120);
const ICE_GATHER_TIMEOUT: Duration = Duration::from_secs(30);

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

#[derive(Clone)]
pub struct ServiceLeaseGuard {
    session_id: Uuid,
    peer_connection: Arc<RTCPeerConnection>,
    data_channel: Arc<RTCDataChannel>,
}

impl ServiceLeaseGuard {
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

    pub async fn close(&self) {
        let _ = self.data_channel.close().await;
        let _ = self.peer_connection.close().await;
    }
}

/// Direct-ICE settings for the adapter answerer. STUN is optional; TURN is
/// intentionally absent until Connect provisions and enforces paired-peer
/// relay credentials.
#[derive(Clone, Default)]
pub struct AdapterWebRtcOptions {
    pub stun_urls: Vec<String>,
    pub udp_port_range: Option<(u16, u16)>,
}

impl AdapterWebRtcOptions {
    fn validate(&self) -> Result<(), AdapterHandshakeError> {
        if self.stun_urls.len() > 8
            || self.stun_urls.iter().any(|url| {
                url.len() > 512
                    || !(url.starts_with("stun:") || url.starts_with("stuns:"))
                    || url.chars().any(char::is_whitespace)
            })
            || self
                .udp_port_range
                .is_some_and(|(minimum, maximum)| minimum < 1024 || maximum < minimum)
        {
            return Err(AdapterHandshakeError::InvalidMessage);
        }
        Ok(())
    }
}

/// Negotiate the grant's bounded SDP/ICE exchange, answer its single ordered
/// DataChannel, then perform v2 admission. Remote ICE addresses must be public
/// unicast to prevent the adapter from probing private/LAN destinations.
pub async fn answer_pending_session(
    connect: &ConnectAdapterClient,
    pending: &PendingServiceSession,
    app_signing_key: &Ed25519KeyPair,
    options: AdapterWebRtcOptions,
) -> Result<AdmittedServiceChannel, AdapterHandshakeError> {
    options.validate()?;
    if pending.service_id != "ozma.controller.ui-api" {
        return Err(AdapterHandshakeError::InvalidMessage);
    }
    let mut setting_engine = SettingEngine::default();
    if let Some((minimum, maximum)) = options.udp_port_range {
        let udp = EphemeralUDP::new(minimum, maximum)
            .map_err(|_| AdapterHandshakeError::InvalidMessage)?;
        setting_engine.set_udp_network(UDPNetwork::Ephemeral(udp));
    }
    let api = APIBuilder::new()
        .with_media_engine(MediaEngine::default())
        .with_setting_engine(setting_engine)
        .build();
    let ice_servers = if options.stun_urls.is_empty() {
        Vec::new()
    } else {
        vec![RTCIceServer {
            urls: options.stun_urls,
            ..Default::default()
        }]
    };
    let peer_connection = Arc::new(
        api.new_peer_connection(RTCConfiguration {
            ice_servers,
            ..Default::default()
        })
        .await
        .map_err(|_| AdapterHandshakeError::WebRtc)?,
    );

    let result = answer_and_admit(connect, pending, app_signing_key, peer_connection.clone()).await;
    if result.is_err() {
        let _ = peer_connection.close().await;
    }
    result
}

async fn answer_and_admit(
    connect: &ConnectAdapterClient,
    pending: &PendingServiceSession,
    app_signing_key: &Ed25519KeyPair,
    peer_connection: Arc<RTCPeerConnection>,
) -> Result<AdmittedServiceChannel, AdapterHandshakeError> {
    let (channel_sender, mut channel_receiver) = oneshot::channel();
    let channel_sender = Arc::new(Mutex::new(Some(channel_sender)));
    peer_connection.on_data_channel(Box::new(move |channel| {
        let sender = channel_sender.clone();
        Box::pin(async move {
            let send = sender.lock().ok().and_then(|mut slot| slot.take());
            if let Some(send) = send {
                if send.send(channel.clone()).is_err() {
                    let _ = channel.close().await;
                }
            } else {
                let _ = channel.close().await;
            }
        })
    }));

    let mut cursor = 0;
    let mut offer_sdp = None;
    let mut queued_candidates = Vec::new();
    let mut end_of_candidates = false;
    timeout(SIGNAL_SETUP_TIMEOUT, async {
        while offer_sdp.is_none() {
            let (events, next_cursor) = connect
                .read_client_signals(pending.session_id, cursor, 15)
                .await?;
            cursor = next_cursor;
            for event in events {
                match event.kind.as_str() {
                    "offer" if offer_sdp.is_none() => {
                        let sdp = event.sdp.ok_or(AdapterHandshakeError::InvalidMessage)?;
                        offer_sdp = Some(filter_remote_sdp(&sdp)?);
                    }
                    "ice_candidate" => {
                        let Some(candidate) = to_candidate(&event)? else {
                            continue;
                        };
                        if queued_candidates.len() >= 64 {
                            return Err(AdapterHandshakeError::InvalidMessage);
                        }
                        queued_candidates.push(candidate);
                    }
                    "end_of_candidates" => end_of_candidates = true,
                    _ => return Err(AdapterHandshakeError::InvalidMessage),
                }
            }
        }
        Ok::<(), AdapterHandshakeError>(())
    })
    .await
    .map_err(|_| AdapterHandshakeError::Timeout)??;

    let offer = RTCSessionDescription::offer(offer_sdp.expect("offer loop completed"))
        .map_err(|_| AdapterHandshakeError::InvalidMessage)?;
    peer_connection
        .set_remote_description(offer)
        .await
        .map_err(|_| AdapterHandshakeError::WebRtc)?;
    for candidate in queued_candidates {
        peer_connection
            .add_ice_candidate(candidate)
            .await
            .map_err(|_| AdapterHandshakeError::WebRtc)?;
    }
    if end_of_candidates {
        peer_connection
            .add_ice_candidate(RTCIceCandidateInit::default())
            .await
            .map_err(|_| AdapterHandshakeError::WebRtc)?;
    }

    let answer = peer_connection
        .create_answer(None)
        .await
        .map_err(|_| AdapterHandshakeError::WebRtc)?;
    let mut gathering_complete = peer_connection.gathering_complete_promise().await;
    peer_connection
        .set_local_description(answer)
        .await
        .map_err(|_| AdapterHandshakeError::WebRtc)?;
    timeout(ICE_GATHER_TIMEOUT, gathering_complete.recv())
        .await
        .map_err(|_| AdapterHandshakeError::Timeout)?;
    let local_answer = peer_connection
        .local_description()
        .await
        .ok_or(AdapterHandshakeError::WebRtc)?;
    let public_answer_sdp = filter_local_sdp(&local_answer.sdp)?;
    connect
        .write_signal(
            pending.session_id,
            &crate::connect_adapter::AdapterSignal::Answer {
                sdp: &public_answer_sdp,
            },
        )
        .await?;

    let data_channel = timeout(SIGNAL_SETUP_TIMEOUT, async {
        loop {
            tokio::select! {
                channel = &mut channel_receiver => {
                    return channel.map_err(|_| AdapterHandshakeError::ChannelClosed);
                }
                result = connect.read_client_signals(pending.session_id, cursor, 1) => {
                    let (events, next_cursor) = result?;
                    cursor = next_cursor;
                    for event in events {
                        match event.kind.as_str() {
                            "ice_candidate" => {
                                let Some(candidate) = to_candidate(&event)? else {
                                    continue;
                                };
                                peer_connection.add_ice_candidate(candidate).await
                                    .map_err(|_| AdapterHandshakeError::WebRtc)?;
                            }
                            "end_of_candidates" => {
                                peer_connection.add_ice_candidate(RTCIceCandidateInit::default()).await
                                    .map_err(|_| AdapterHandshakeError::WebRtc)?;
                            }
                            "offer" => return Err(AdapterHandshakeError::InvalidMessage),
                            _ => return Err(AdapterHandshakeError::InvalidMessage),
                        }
                    }
                }
            }
        }
    })
    .await
    .map_err(|_| AdapterHandshakeError::Timeout)??;

    admit_data_channel(
        connect,
        pending,
        app_signing_key,
        peer_connection,
        data_channel,
    )
    .await
}

impl AdmittedServiceChannel {
    /// Receive one bounded encrypted service frame.
    pub async fn receive(&mut self) -> Result<Vec<u8>, AdapterHandshakeError> {
        let frame = timeout(SERVICE_IDLE_TIMEOUT, self.incoming.recv())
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

    pub fn lease_guard(&self) -> Arc<ServiceLeaseGuard> {
        Arc::new(ServiceLeaseGuard {
            session_id: self.session_id,
            peer_connection: self.peer_connection.clone(),
            data_channel: self.data_channel.clone(),
        })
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
    if data_channel.label() != CHANNEL_LABEL
        || !data_channel.ordered()
        || data_channel.max_packet_lifetime() != 0
        || data_channel.max_retransmits() != 0
    {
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

fn filter_remote_sdp(sdp: &str) -> Result<String, AdapterHandshakeError> {
    filter_public_candidates(sdp, AdapterHandshakeError::InvalidMessage)
}

fn filter_local_sdp(sdp: &str) -> Result<String, AdapterHandshakeError> {
    filter_public_candidates(sdp, AdapterHandshakeError::WebRtc)
}

fn filter_public_candidates(
    sdp: &str,
    no_candidate_error: AdapterHandshakeError,
) -> Result<String, AdapterHandshakeError> {
    if sdp.is_empty() || sdp.len() > 32 * 1024 {
        return Err(AdapterHandshakeError::InvalidMessage);
    }
    let mut candidate_count = 0usize;
    let mut public_candidates = 0usize;
    let mut sanitized = Vec::new();
    for line in sdp.lines() {
        if line.starts_with("a=candidate:") {
            candidate_count += 1;
            if candidate_count > 64 {
                return Err(AdapterHandshakeError::InvalidMessage);
            }
            if validate_candidate_line(line.strip_prefix("a=").unwrap_or(line))? {
                public_candidates += 1;
                sanitized.push(line);
            }
        } else {
            sanitized.push(line);
        }
    }
    if public_candidates == 0 {
        return Err(no_candidate_error);
    }
    Ok(format!("{}\r\n", sanitized.join("\r\n")))
}

fn validate_remote_candidate(candidate: &Option<String>) -> Result<bool, AdapterHandshakeError> {
    let candidate = candidate
        .as_deref()
        .ok_or(AdapterHandshakeError::InvalidMessage)?;
    if candidate.len() > 2 * 1024 {
        return Err(AdapterHandshakeError::InvalidMessage);
    }
    validate_candidate_line(candidate.strip_prefix("a=").unwrap_or(candidate))
}

fn validate_candidate_line(line: &str) -> Result<bool, AdapterHandshakeError> {
    let fields: Vec<_> = line.split_ascii_whitespace().collect();
    let address = fields.get(4).ok_or(AdapterHandshakeError::InvalidMessage)?;
    let Ok(address) = address.parse::<IpAddr>() else {
        return if address.ends_with(".local") {
            Ok(false)
        } else {
            Err(AdapterHandshakeError::InvalidMessage)
        };
    };
    Ok(is_public_unicast(address))
}

fn to_candidate(
    event: &crate::connect_adapter::SignalEvent,
) -> Result<Option<RTCIceCandidateInit>, AdapterHandshakeError> {
    if !validate_remote_candidate(&event.candidate)? {
        return Ok(None);
    }
    Ok(Some(RTCIceCandidateInit {
        candidate: event
            .candidate
            .clone()
            .ok_or(AdapterHandshakeError::InvalidMessage)?,
        sdp_mid: event.sdp_mid.clone(),
        sdp_mline_index: event.sdp_mline_index,
        username_fragment: None,
    }))
}

fn is_public_unicast(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let octets = ip.octets();
            !(ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_broadcast()
                || ip.is_multicast()
                || ip.is_unspecified()
                || octets[0] == 0
                || octets[0] >= 224
                || (octets[0] == 100 && (64..=127).contains(&octets[1]))
                || (octets[0] == 192 && octets[1] == 0 && octets[2] == 0)
                || (octets[0] == 192 && octets[1] == 0 && octets[2] == 2)
                || (octets[0] == 198 && (18..=19).contains(&octets[1]))
                || (octets[0] == 198 && octets[1] == 51 && octets[2] == 100)
                || (octets[0] == 203 && octets[1] == 0 && octets[2] == 113))
        }
        IpAddr::V6(ip) => {
            let segments = ip.segments();
            segments[0] & 0xe000 == 0x2000
                && !(segments[0] == 0x2001 && (segments[1] == 0x0db8 || segments[1] == 0))
                && segments[0] != 0x2002
        }
    }
}

fn map_crypto_error(_error: ServiceChannelCryptoError) -> AdapterHandshakeError {
    AdapterHandshakeError::Crypto
}
