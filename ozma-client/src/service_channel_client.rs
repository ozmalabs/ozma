//! Unprivileged WebRTC offerer for the fixed controller service channel.
//!
//! The client owns signaling and the DataChannel, but Connect and the paired
//! controller adapter remain the authorization and service-side boundaries.
//! The channel is not returned until the adapter has consumed the grant.

use std::{sync::Arc, time::Duration};

use base64::Engine as _;
use bytes::Bytes;
use ozma_protocol::ApiError;
use ring::rand::{SecureRandom, SystemRandom};
use tokio::{sync::mpsc, time::timeout};
use uuid::Uuid;
use webrtc::{
    api::{media_engine::MediaEngine, setting_engine::SettingEngine, APIBuilder},
    data_channel::{
        data_channel_init::RTCDataChannelInit, data_channel_state::RTCDataChannelState,
        RTCDataChannel,
    },
    ice_transport::{ice_candidate::RTCIceCandidateInit, ice_server::RTCIceServer},
    peer_connection::{
        configuration::RTCConfiguration, peer_connection_state::RTCPeerConnectionState,
        sdp::session_description::RTCSessionDescription, RTCPeerConnection,
    },
};
use zeroize::Zeroizing;

use crate::{
    connect::{
        ConnectClient, ConnectServiceSessionOffer, ConnectServiceSessionRequest,
        ConnectServiceSignalPayload, ConnectServiceSignalSender, ConnectSession,
    },
    connect_key_store::ConnectServiceProofKey,
    error,
    service_channel_crypto::{
        decode_service_channel_control_message, decode_service_channel_handshake_message,
        encode_service_channel_control_message, encode_service_channel_handshake_message,
        ChannelRoleName, ClientChannelHandshake, ServiceChannelCipher,
        ServiceChannelControlMessage, ServiceChannelHandshakeMessage,
    },
    service_rpc::{ServiceRpcReply, ServiceRpcRequest, MAX_SERVICE_RPC_RESPONSE_BYTES},
};

const DATA_CHANNEL_LABEL: &str = "ozma-service-rpc-v1";
const MAX_ICE_URLS: usize = 8;
const MAX_REMOTE_ICE_CANDIDATES: usize = 64;
const MAX_SIGNAL_EVENTS: u8 = 64;
const SIGNAL_WAIT_SECONDS: u8 = 1;
const SETUP_TIMEOUT: Duration = Duration::from_secs(120);
const MESSAGE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Default)]
pub struct ServiceChannelClientOptions {
    /// Optional STUN URLs for direct ICE. TURN is intentionally not enabled by
    /// this client until Connect's paired-peer relay policy is implemented.
    pub stun_urls: Vec<String>,
}

enum DataChannelEvent {
    Open,
    Message(Vec<u8>),
    Closed,
}

/// Established application service channel. It contains no IP tunnel and
/// exposes only the fixed typed RPC request/response contract.
pub struct ServiceChannelClient {
    peer: Arc<RTCPeerConnection>,
    channel: Arc<RTCDataChannel>,
    events: mpsc::Receiver<DataChannelEvent>,
    cipher: ServiceChannelCipher,
    pub session_id: Uuid,
    pub controller_id: Uuid,
    pub service_id: crate::connect::ConnectServiceId,
}

impl ServiceChannelClient {
    /// Request a Connect grant, negotiate a DataChannel through Connect's
    /// bounded SDP/ICE rendezvous, authenticate the adapter, and wait until the
    /// adapter confirms single-use grant consumption.
    pub async fn open(
        connect: &ConnectClient,
        session: &ConnectSession,
        device_id: Uuid,
        controller_id: Uuid,
        proof_key: &ConnectServiceProofKey,
        options: ServiceChannelClientOptions,
    ) -> Result<Self, ApiError> {
        validate_stun_urls(&options.stun_urls)?;
        let mut nonce = [0u8; 32];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| error::connect("Could not generate a service-channel nonce"))?;
        let request = ConnectServiceSessionRequest::new(
            device_id,
            controller_id,
            proof_key.public_key_base64()?,
            nonce,
        );
        let offer = connect
            .create_service_session_offer(session, &request)
            .await?;
        let session_id = Uuid::parse_str(&offer.session_id)
            .map_err(|_| error::connect("Connect returned an invalid service-session ID"))?;
        let controller_id = Uuid::parse_str(&offer.controller_id)
            .map_err(|_| error::connect("Connect returned an invalid controller ID"))?;

        let media_engine = MediaEngine::default();
        let mut setting_engine = SettingEngine::default();
        setting_engine.set_ice_timeouts(
            Some(Duration::from_secs(5)),
            Some(Duration::from_secs(15)),
            Some(Duration::from_secs(2)),
        );
        let api = APIBuilder::new()
            .with_media_engine(media_engine)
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
        let peer = Arc::new(
            api.new_peer_connection(RTCConfiguration {
                ice_servers,
                ..Default::default()
            })
            .await
            .map_err(|_| error::connect("Could not initialize the service DataChannel"))?,
        );
        let channel = peer
            .create_data_channel(
                DATA_CHANNEL_LABEL,
                Some(RTCDataChannelInit {
                    ordered: Some(true),
                    ..Default::default()
                }),
            )
            .await
            .map_err(|_| error::connect("Could not create the service DataChannel"))?;
        let (event_tx, events) = mpsc::channel(16);
        install_data_channel_events(&channel, event_tx);

        let result = Self::establish(
            connect,
            session,
            &offer,
            &request,
            proof_key,
            peer.clone(),
            channel.clone(),
            events,
            session_id,
            controller_id,
        )
        .await;
        if result.is_err() {
            let _ = peer.close().await;
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn establish(
        connect: &ConnectClient,
        session: &ConnectSession,
        offer: &ConnectServiceSessionOffer,
        request: &ConnectServiceSessionRequest,
        proof_key: &ConnectServiceProofKey,
        peer: Arc<RTCPeerConnection>,
        channel: Arc<RTCDataChannel>,
        mut events: mpsc::Receiver<DataChannelEvent>,
        session_id: Uuid,
        controller_id: Uuid,
    ) -> Result<Self, ApiError> {
        let local_offer = peer
            .create_offer(None)
            .await
            .map_err(|_| error::connect("Could not create the service DataChannel offer"))?;
        let mut gathering_complete = peer.gathering_complete_promise().await;
        peer.set_local_description(local_offer)
            .await
            .map_err(|_| error::connect("Could not start ICE gathering"))?;
        timeout(SETUP_TIMEOUT, gathering_complete.recv())
            .await
            .map_err(|_| error::connect("Timed out gathering direct ICE candidates"))?;
        let local_offer = peer
            .local_description()
            .await
            .ok_or_else(|| error::connect("The local service offer is unavailable"))?;
        connect
            .write_service_session_signal(
                session,
                &offer.session_id,
                &ConnectServiceSignalPayload::Offer {
                    sdp: local_offer.sdp,
                },
            )
            .await?;

        timeout(
            SETUP_TIMEOUT,
            wait_for_adapter_answer(connect, session, &offer.session_id, &peer),
        )
        .await
        .map_err(|_| error::connect("Timed out waiting for the controller adapter answer"))??;

        timeout(
            SETUP_TIMEOUT,
            wait_for_data_channel_open(&channel, &mut events),
        )
        .await
        .map_err(|_| error::connect("Timed out opening the service DataChannel"))??;

        let client = ClientChannelHandshake::new(
            session_id,
            Uuid::parse_str(&offer.device_id)
                .map_err(|_| error::connect("Connect returned an invalid device ID"))?,
            controller_id,
            Uuid::parse_str(&offer.adapter_id)
                .map_err(|_| error::connect("Connect returned an invalid adapter ID"))?,
            *request.client_nonce_bytes(),
        )
        .map_err(|_| error::connect("Could not initialize service-channel authentication"))?;
        send_message(
            &channel,
            &encode_service_channel_handshake_message(
                &ServiceChannelHandshakeMessage::ClientHello(client.hello().clone()),
            ),
        )
        .await?;

        let adapter_hello = match decode_service_channel_handshake_message(
            &receive_message(&mut events, MESSAGE_TIMEOUT).await?,
        )
        .map_err(|_| error::connect("The controller adapter handshake is invalid"))?
        {
            ServiceChannelHandshakeMessage::AdapterHello(hello) => hello,
            _ => {
                return Err(error::connect(
                    "The controller adapter handshake is out of order",
                ))
            }
        };
        let adapter_signing_key = base64::engine::general_purpose::STANDARD
            .decode(&offer.adapter_channel_signing_public_key)
            .map_err(|_| error::connect("Connect returned an invalid adapter signing key"))?;
        let adapter_signing_key: [u8; 32] = adapter_signing_key
            .try_into()
            .map_err(|_| error::connect("Connect returned an invalid adapter signing key"))?;
        let (proof, mut cipher) = client
            .complete(&adapter_hello, &adapter_signing_key, |transcript| {
                proof_key
                    .sign_channel_transcript(offer, transcript)
                    .map_err(|_| {
                        crate::service_channel_crypto::ServiceChannelCryptoError::InvalidSignature
                    })
            })
            .map_err(|_| error::connect("The controller adapter identity could not be verified"))?;
        let finished = cipher.finished(ChannelRoleName::Client);
        send_message(
            &channel,
            &encode_service_channel_handshake_message(
                &ServiceChannelHandshakeMessage::ClientProof { proof, finished },
            ),
        )
        .await?;

        match decode_service_channel_handshake_message(
            &receive_message(&mut events, MESSAGE_TIMEOUT).await?,
        )
        .map_err(|_| error::connect("The controller adapter handshake is invalid"))?
        {
            ServiceChannelHandshakeMessage::AdapterFinished(finished) => cipher
                .verify_finished(ChannelRoleName::Adapter, &finished)
                .map_err(|_| error::connect("The controller adapter could not be authenticated"))?,
            _ => {
                return Err(error::connect(
                    "The controller adapter handshake is out of order",
                ))
            }
        }

        let ready =
            encode_service_channel_control_message(ServiceChannelControlMessage::ClientReady);
        let encrypted = cipher
            .encrypt(&ready)
            .map_err(|_| error::connect("Could not protect service-channel admission"))?;
        send_message(&channel, &encrypted).await?;
        let admitted_frame = cipher
            .decrypt(&receive_message(&mut events, MESSAGE_TIMEOUT).await?)
            .map_err(|_| error::connect("The service-channel admission response is invalid"))?;
        if decode_service_channel_control_message(&admitted_frame)
            != Ok(ServiceChannelControlMessage::Admitted)
        {
            return Err(error::connect("Connect did not admit the service channel"));
        }

        Ok(Self {
            peer,
            channel,
            events,
            cipher,
            session_id,
            controller_id,
            service_id: offer.service_id,
        })
    }

    /// Send exactly one bounded typed RPC request and wait for its matching
    /// typed response. Calls are sequential to preserve AEAD frame ordering.
    pub async fn request(
        &mut self,
        request: &ServiceRpcRequest,
    ) -> Result<ServiceRpcReply, ApiError> {
        let frame = Zeroizing::new(
            request
                .to_frame()
                .map_err(|_| error::connect("The service RPC request is invalid"))?,
        );
        let encrypted = self
            .cipher
            .encrypt(&frame)
            .map_err(|_| error::connect("Could not protect the service RPC request"))?;
        send_message(&self.channel, &encrypted).await?;
        let frame = self
            .cipher
            .decrypt(&receive_message(&mut self.events, MESSAGE_TIMEOUT).await?)
            .map_err(|_| error::connect("The service RPC response failed authentication"))?;
        if frame.len() > MAX_SERVICE_RPC_RESPONSE_BYTES {
            return Err(error::connect("The service RPC response is too large"));
        }
        ServiceRpcReply::from_frame(&frame, request)
            .map_err(|_| error::connect("The service RPC response is invalid"))
    }

    pub async fn close(self) -> Result<(), ApiError> {
        self.peer
            .close()
            .await
            .map_err(|_| error::connect("Could not close the service DataChannel"))
    }
}

fn validate_stun_urls(urls: &[String]) -> Result<(), ApiError> {
    if urls.len() > MAX_ICE_URLS
        || urls.iter().any(|url| {
            url.len() > 512
                || !(url.starts_with("stun:") || url.starts_with("stuns:"))
                || url.chars().any(char::is_whitespace)
        })
    {
        return Err(error::connect(
            "The direct ICE server configuration is invalid",
        ));
    }
    Ok(())
}

fn install_data_channel_events(
    channel: &Arc<RTCDataChannel>,
    events: mpsc::Sender<DataChannelEvent>,
) {
    let opened = events.clone();
    channel.on_open(Box::new(move || {
        let opened = opened.clone();
        Box::pin(async move {
            let _ = opened.send(DataChannelEvent::Open).await;
        })
    }));
    let messages = events.clone();
    channel.on_message(Box::new(move |message| {
        let messages = messages.clone();
        Box::pin(async move {
            let _ = messages
                .send(DataChannelEvent::Message(message.data.to_vec()))
                .await;
        })
    }));
    channel.on_close(Box::new(move || {
        let events = events.clone();
        Box::pin(async move {
            let _ = events.send(DataChannelEvent::Closed).await;
        })
    }));
}

async fn wait_for_adapter_answer(
    connect: &ConnectClient,
    session: &ConnectSession,
    service_session_id: &str,
    peer: &RTCPeerConnection,
) -> Result<(), ApiError> {
    let mut cursor = 0;
    let mut answer_set = false;
    let mut pending_candidates = Vec::new();
    let mut pending_end = false;
    loop {
        let batch = connect
            .read_service_session_signals(
                session,
                service_session_id,
                cursor,
                MAX_SIGNAL_EVENTS,
                SIGNAL_WAIT_SECONDS,
            )
            .await?;
        cursor = batch.next_cursor;
        for event in batch.items {
            if event.sender != ConnectServiceSignalSender::Adapter {
                continue;
            }
            match event.payload {
                ConnectServiceSignalPayload::Answer { sdp } if !answer_set => {
                    let answer = RTCSessionDescription::answer(sdp)
                        .map_err(|_| error::connect("The controller adapter SDP is invalid"))?;
                    peer.set_remote_description(answer).await.map_err(|_| {
                        error::connect("Could not apply the controller adapter SDP")
                    })?;
                    answer_set = true;
                    for candidate in pending_candidates.drain(..) {
                        peer.add_ice_candidate(candidate).await.map_err(|_| {
                            error::connect("Could not apply a controller ICE candidate")
                        })?;
                    }
                    if pending_end {
                        peer.add_ice_candidate(RTCIceCandidateInit::default())
                            .await
                            .map_err(|_| error::connect("Could not complete controller ICE"))?;
                        pending_end = false;
                    }
                }
                ConnectServiceSignalPayload::IceCandidate {
                    candidate,
                    sdp_mid,
                    sdp_mline_index,
                } => {
                    let candidate = RTCIceCandidateInit {
                        candidate,
                        sdp_mid,
                        sdp_mline_index,
                        username_fragment: None,
                    };
                    if answer_set {
                        peer.add_ice_candidate(candidate).await.map_err(|_| {
                            error::connect("Could not apply a controller ICE candidate")
                        })?;
                    } else {
                        if pending_candidates.len() >= MAX_REMOTE_ICE_CANDIDATES {
                            return Err(error::connect(
                                "The controller sent too many ICE candidates",
                            ));
                        }
                        pending_candidates.push(candidate);
                    }
                }
                ConnectServiceSignalPayload::EndOfCandidates => {
                    if answer_set {
                        peer.add_ice_candidate(RTCIceCandidateInit::default())
                            .await
                            .map_err(|_| error::connect("Could not complete controller ICE"))?;
                    } else {
                        pending_end = true;
                    }
                }
                ConnectServiceSignalPayload::Answer { .. } => {
                    return Err(error::connect("The controller sent multiple SDP answers"));
                }
                _ => {}
            }
        }
        match peer.connection_state() {
            RTCPeerConnectionState::Connected if answer_set => return Ok(()),
            RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed => {
                return Err(error::connect(
                    "The controller service ICE connection failed",
                ));
            }
            _ => {}
        }
        if answer_set {
            // Continue polling for trickled adapter candidates until ICE has
            // connected; the one-second long poll keeps state changes prompt.
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

async fn wait_for_data_channel_open(
    channel: &RTCDataChannel,
    events: &mut mpsc::Receiver<DataChannelEvent>,
) -> Result<(), ApiError> {
    if channel.ready_state() == RTCDataChannelState::Open {
        return Ok(());
    }
    loop {
        match events.recv().await {
            Some(DataChannelEvent::Open) => return Ok(()),
            Some(DataChannelEvent::Closed) | None => {
                return Err(error::connect(
                    "The service DataChannel closed during setup",
                ));
            }
            _ => {}
        }
    }
}

async fn send_message(channel: &RTCDataChannel, message: &[u8]) -> Result<(), ApiError> {
    channel
        .send(&Bytes::copy_from_slice(message))
        .await
        .map(|_| ())
        .map_err(|_| error::connect("Could not send a service DataChannel message"))
}

async fn receive_message(
    events: &mut mpsc::Receiver<DataChannelEvent>,
    duration: Duration,
) -> Result<Vec<u8>, ApiError> {
    match timeout(duration, events.recv())
        .await
        .map_err(|_| error::connect("Timed out waiting for a service DataChannel message"))?
    {
        Some(DataChannelEvent::Message(message)) => Ok(message),
        Some(DataChannelEvent::Closed) | None => {
            Err(error::connect("The service DataChannel was closed"))
        }
        Some(DataChannelEvent::Open) => Err(error::connect(
            "The service DataChannel message order is invalid",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stun_configuration_is_bounded_and_never_enables_turn() {
        assert!(validate_stun_urls(&[]).is_ok());
        assert!(validate_stun_urls(&["stun:stun.example.test:3478".to_owned()]).is_ok());
        assert!(validate_stun_urls(&["stuns:stun.example.test".to_owned()]).is_ok());
        assert!(validate_stun_urls(&["turn:relay.example.test".to_owned()]).is_err());
        assert!(validate_stun_urls(&["stun:bad host".to_owned()]).is_err());
        assert!(
            validate_stun_urls(&vec!["stun:example.test".to_owned(); MAX_ICE_URLS + 1]).is_err()
        );
    }
}
