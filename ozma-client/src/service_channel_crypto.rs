// SPDX-License-Identifier: AGPL-3.0-only
//! Application-layer authenticated key exchange for service RPC DataChannels.
//!
//! DTLS protects a WebRTC DataChannel only to the peer connection endpoints.
//! A relay that terminates two peer connections can read and rewrite ordinary
//! DataChannel messages. This module binds an independent ECDH key to the
//! Connect grant, enrolled client proof key, and Connect-pinned adapter key,
//! then encrypts each RPC frame end to end.

use ring::{
    aead::{self, Aad, LessSafeKey, Nonce, UnboundKey},
    agreement::{self, EphemeralPrivateKey, UnparsedPublicKey as AgreementPublicKey, X25519},
    digest::{self, SHA256},
    hkdf::{self, KeyType, Salt},
    hmac,
    rand::{SecureRandom, SystemRandom},
    signature::{self, Ed25519KeyPair, KeyPair, UnparsedPublicKey as SignaturePublicKey},
};
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

const DOMAIN: &[u8] = b"ozma-service-channel-v2\0";
const KDF_INFO: &[u8] = b"ozma-service-channel-keys-v2";
const SERVICE_ID: &[u8] = b"ozma.controller.ui-api";
const FRAME_VERSION: u8 = 2;
const FRAME_HEADER_BYTES: usize = 10;
/// Largest encrypted frame accepted: the existing RPC response limit plus
/// protocol header and AEAD tag.
pub const MAX_SERVICE_CHANNEL_FRAME_BYTES: usize = 64 * 1024 + FRAME_HEADER_BYTES + 16;
/// Maximum handshake-message size. Current messages are fixed-width and no
/// handshake message exceeds 166 bytes including its header.
pub const MAX_SERVICE_CHANNEL_HANDSHAKE_MESSAGE_BYTES: usize = 256;
const HANDSHAKE_MAGIC: &[u8; 4] = b"OZSC";
const HANDSHAKE_VERSION: u8 = 2;
const HANDSHAKE_HEADER_BYTES: usize = 6;
const CONTROL_MAGIC: &[u8; 4] = b"OZSM";
const CONTROL_VERSION: u8 = 1;
const CONTROL_FRAME_BYTES: usize = 6;

/// One bounded wire message for the four-step service-channel handshake.
/// The codec uses fixed-width fields so it never allocates based on peer input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServiceChannelHandshakeMessage {
    ClientHello(ClientChannelHello),
    AdapterHello(AdapterChannelHello),
    ClientProof {
        proof: ClientChannelProof,
        finished: [u8; 32],
    },
    AdapterFinished([u8; 32]),
}

/// Post-handshake admission controls. They are sent only inside AEAD frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceChannelControlMessage {
    /// Client acknowledgement that it verified the adapter Finished MAC.
    ClientReady,
    /// Adapter acknowledgement that Connect consumed the grant.
    Admitted,
}

pub fn encode_service_channel_control_message(
    message: ServiceChannelControlMessage,
) -> [u8; CONTROL_FRAME_BYTES] {
    let kind = match message {
        ServiceChannelControlMessage::ClientReady => 1,
        ServiceChannelControlMessage::Admitted => 2,
    };
    [
        CONTROL_MAGIC[0],
        CONTROL_MAGIC[1],
        CONTROL_MAGIC[2],
        CONTROL_MAGIC[3],
        CONTROL_VERSION,
        kind,
    ]
}

pub fn decode_service_channel_control_message(
    wire: &[u8],
) -> Result<ServiceChannelControlMessage, ServiceChannelCryptoError> {
    if wire.len() != CONTROL_FRAME_BYTES
        || &wire[..4] != CONTROL_MAGIC
        || wire[4] != CONTROL_VERSION
    {
        return Err(ServiceChannelCryptoError::InvalidFrame);
    }
    match wire[5] {
        1 => Ok(ServiceChannelControlMessage::ClientReady),
        2 => Ok(ServiceChannelControlMessage::Admitted),
        _ => Err(ServiceChannelCryptoError::InvalidFrame),
    }
}

/// Encode a handshake message using the versioned OZSC wire format.
pub fn encode_service_channel_handshake_message(
    message: &ServiceChannelHandshakeMessage,
) -> Vec<u8> {
    let (kind, payload_len) = match message {
        ServiceChannelHandshakeMessage::ClientHello(_) => (1, 64),
        ServiceChannelHandshakeMessage::AdapterHello(_) => (2, 160),
        ServiceChannelHandshakeMessage::ClientProof { .. } => (3, 96),
        ServiceChannelHandshakeMessage::AdapterFinished(_) => (4, 32),
    };
    let mut wire = Vec::with_capacity(HANDSHAKE_HEADER_BYTES + payload_len);
    wire.extend_from_slice(HANDSHAKE_MAGIC);
    wire.push(HANDSHAKE_VERSION);
    wire.push(kind);
    match message {
        ServiceChannelHandshakeMessage::ClientHello(hello) => {
            wire.extend_from_slice(&hello.client_nonce);
            wire.extend_from_slice(&hello.client_ephemeral_key);
        }
        ServiceChannelHandshakeMessage::AdapterHello(hello) => {
            wire.extend_from_slice(&hello.adapter_challenge);
            wire.extend_from_slice(&hello.adapter_ephemeral_key);
            wire.extend_from_slice(&hello.adapter_signing_public_key);
            wire.extend_from_slice(&hello.signature);
        }
        ServiceChannelHandshakeMessage::ClientProof { proof, finished } => {
            wire.extend_from_slice(&proof.signature);
            wire.extend_from_slice(finished);
        }
        ServiceChannelHandshakeMessage::AdapterFinished(finished) => {
            wire.extend_from_slice(finished);
        }
    }
    wire
}

/// Decode exactly one handshake message. Trailing bytes, unknown versions or
/// kinds, and truncated fields are rejected; the input is size-checked first.
pub fn decode_service_channel_handshake_message(
    wire: &[u8],
) -> Result<ServiceChannelHandshakeMessage, ServiceChannelCryptoError> {
    if wire.len() > MAX_SERVICE_CHANNEL_HANDSHAKE_MESSAGE_BYTES {
        return Err(ServiceChannelCryptoError::FrameTooLarge);
    }
    if wire.len() < HANDSHAKE_HEADER_BYTES
        || &wire[..4] != HANDSHAKE_MAGIC
        || wire[4] != HANDSHAKE_VERSION
    {
        return Err(ServiceChannelCryptoError::InvalidFrame);
    }
    let (kind, payload_len) = match wire[5] {
        1 => (1, 64),
        2 => (2, 160),
        3 => (3, 96),
        4 => (4, 32),
        _ => return Err(ServiceChannelCryptoError::InvalidFrame),
    };
    if wire.len() != HANDSHAKE_HEADER_BYTES + payload_len {
        return Err(ServiceChannelCryptoError::InvalidFrame);
    }
    let payload = &wire[HANDSHAKE_HEADER_BYTES..];
    let message = match kind {
        1 => ServiceChannelHandshakeMessage::ClientHello(ClientChannelHello {
            client_nonce: payload[..32].try_into().expect("fixed-width checked"),
            client_ephemeral_key: payload[32..64].try_into().expect("fixed-width checked"),
        }),
        2 => ServiceChannelHandshakeMessage::AdapterHello(AdapterChannelHello {
            adapter_challenge: payload[..32].try_into().expect("fixed-width checked"),
            adapter_ephemeral_key: payload[32..64].try_into().expect("fixed-width checked"),
            adapter_signing_public_key: payload[64..96].try_into().expect("fixed-width checked"),
            signature: payload[96..160].try_into().expect("fixed-width checked"),
        }),
        3 => ServiceChannelHandshakeMessage::ClientProof {
            proof: ClientChannelProof {
                signature: payload[..64].try_into().expect("fixed-width checked"),
            },
            finished: payload[64..96].try_into().expect("fixed-width checked"),
        },
        4 => ServiceChannelHandshakeMessage::AdapterFinished(
            payload[..32].try_into().expect("fixed-width checked"),
        ),
        _ => unreachable!("handshake kind checked above"),
    };
    Ok(message)
}

/// Public identities and one-time values that every handshake signature binds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceChannelContext {
    pub session_id: Uuid,
    pub device_id: Uuid,
    pub controller_id: Uuid,
    pub adapter_id: Uuid,
    pub client_nonce: [u8; 32],
    pub adapter_challenge: [u8; 32],
}

/// Public first message from the client. The nonce and X25519 key are fresh for
/// every attempt; the adapter must not reuse either in a later handshake.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientChannelHello {
    pub client_nonce: [u8; 32],
    pub client_ephemeral_key: [u8; 32],
}

/// Adapter response authenticated by the app-signing key pinned in the
/// Connect offer. The offer must bind this key to `adapter_id` and the grant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdapterChannelHello {
    pub adapter_challenge: [u8; 32],
    pub adapter_ephemeral_key: [u8; 32],
    pub adapter_signing_public_key: [u8; 32],
    pub signature: [u8; 64],
}

/// Sanitized protocol failures. Do not include transcript, key, or frame bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceChannelCryptoError {
    RandomUnavailable,
    InvalidSignature,
    KeyAgreementFailed,
    InvalidFrame,
    FrameTooLarge,
    AuthenticationFailed,
    HandshakeIncomplete,
    SequenceExhausted,
}

impl std::fmt::Display for ServiceChannelCryptoError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::RandomUnavailable => "service channel cryptography is unavailable",
            Self::InvalidSignature => "service channel peer authentication failed",
            Self::KeyAgreementFailed => "service channel key agreement failed",
            Self::InvalidFrame => "service channel frame is invalid",
            Self::FrameTooLarge => "service channel frame exceeds the size limit",
            Self::AuthenticationFailed => "service channel frame authentication failed",
            Self::HandshakeIncomplete => "service channel key confirmation is incomplete",
            Self::SequenceExhausted => "service channel frame sequence is exhausted",
        })
    }
}

impl std::error::Error for ServiceChannelCryptoError {}

/// Fresh client-side X25519 state. The private key is consumed by
/// `complete`; this object cannot be reused across sessions.
pub struct ClientChannelHandshake {
    context: ServiceChannelContext,
    hello: ClientChannelHello,
    private_key: Option<EphemeralPrivateKey>,
}

impl ClientChannelHandshake {
    pub fn new(
        session_id: Uuid,
        device_id: Uuid,
        controller_id: Uuid,
        adapter_id: Uuid,
        client_nonce: [u8; 32],
    ) -> Result<Self, ServiceChannelCryptoError> {
        let rng = SystemRandom::new();
        let private_key = EphemeralPrivateKey::generate(&X25519, &rng)
            .map_err(|_| ServiceChannelCryptoError::RandomUnavailable)?;
        let public = private_key
            .compute_public_key()
            .map_err(|_| ServiceChannelCryptoError::KeyAgreementFailed)?;
        let client_ephemeral_key = public
            .as_ref()
            .try_into()
            .map_err(|_| ServiceChannelCryptoError::KeyAgreementFailed)?;
        let hello = ClientChannelHello {
            client_nonce,
            client_ephemeral_key,
        };
        Ok(Self {
            context: ServiceChannelContext {
                session_id,
                device_id,
                controller_id,
                adapter_id,
                client_nonce,
                adapter_challenge: [0; 32],
            },
            hello,
            private_key: Some(private_key),
        })
    }

    pub fn hello(&self) -> &ClientChannelHello {
        &self.hello
    }

    /// Verify the adapter's signature over both ephemeral keys, both fresh
    /// nonces, the grant identities, and the pinned adapter signing key. The
    /// returned client signature is made with the enrolled Ed25519 proof key.
    pub fn complete(
        mut self,
        adapter_hello: &AdapterChannelHello,
        expected_adapter_signing_key: &[u8; 32],
        sign_client: impl FnOnce(&[u8]) -> Result<[u8; 64], ServiceChannelCryptoError>,
    ) -> Result<(ClientChannelProof, ServiceChannelCipher), ServiceChannelCryptoError> {
        if &adapter_hello.adapter_signing_public_key != expected_adapter_signing_key {
            return Err(ServiceChannelCryptoError::InvalidSignature);
        }
        self.context.adapter_challenge = adapter_hello.adapter_challenge;
        let transcript = transcript(&self.context, &self.hello, adapter_hello);
        SignaturePublicKey::new(&signature::ED25519, expected_adapter_signing_key)
            .verify(&transcript, &adapter_hello.signature)
            .map_err(|_| ServiceChannelCryptoError::InvalidSignature)?;
        let signature = sign_client(&transcript)?;
        let private_key = self
            .private_key
            .take()
            .ok_or(ServiceChannelCryptoError::KeyAgreementFailed)?;
        let shared = agreement::agree_ephemeral(
            private_key,
            &AgreementPublicKey::new(&X25519, &adapter_hello.adapter_ephemeral_key),
            |material| material.to_vec(),
        )
        .map_err(|_| ServiceChannelCryptoError::KeyAgreementFailed)?;
        let shared = Zeroizing::new(shared);
        let cipher = derive_cipher(&shared, &transcript, ChannelRole::Client)?;
        Ok((ClientChannelProof { signature }, cipher))
    }
}

/// The client signature over the canonical v2 handshake transcript. The
/// adapter submits it to Connect's consume endpoint after verifying the
/// client's finished MAC; Connect checks it against the enrolled device key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientChannelProof {
    pub signature: [u8; 64],
}

/// Verify the enrolled client key's signature over the adapter-authenticated
/// transcript before checking the client Finished and consuming the grant.
pub fn verify_client_channel_proof(
    context: &ServiceChannelContext,
    client: &ClientChannelHello,
    adapter: &AdapterChannelHello,
    client_signing_public_key: &[u8; 32],
    proof: &ClientChannelProof,
) -> Result<(), ServiceChannelCryptoError> {
    if context.client_nonce != client.client_nonce
        || context.adapter_challenge != adapter.adapter_challenge
    {
        return Err(ServiceChannelCryptoError::InvalidSignature);
    }
    let transcript = transcript(context, client, adapter);
    SignaturePublicKey::new(&signature::ED25519, client_signing_public_key)
        .verify(&transcript, &proof.signature)
        .map_err(|_| ServiceChannelCryptoError::InvalidSignature)
}

/// Generate an adapter handshake response and matching server-side ephemeral
/// state. The adapter signing key must be separate from its mTLS key and its
/// public key must be returned by Connect in the authenticated offer.
pub fn adapter_channel_hello(
    context: &ServiceChannelContext,
    client_hello: &ClientChannelHello,
    adapter_signing_key: &Ed25519KeyPair,
) -> Result<(AdapterChannelHello, ServiceChannelCipher), ServiceChannelCryptoError> {
    if context.client_nonce != client_hello.client_nonce {
        return Err(ServiceChannelCryptoError::InvalidSignature);
    }
    let rng = SystemRandom::new();
    let private_key = EphemeralPrivateKey::generate(&X25519, &rng)
        .map_err(|_| ServiceChannelCryptoError::RandomUnavailable)?;
    let public = private_key
        .compute_public_key()
        .map_err(|_| ServiceChannelCryptoError::KeyAgreementFailed)?;
    let mut adapter_challenge = [0; 32];
    rng.fill(&mut adapter_challenge)
        .map_err(|_| ServiceChannelCryptoError::RandomUnavailable)?;
    let adapter_ephemeral_key = public
        .as_ref()
        .try_into()
        .map_err(|_| ServiceChannelCryptoError::KeyAgreementFailed)?;
    let adapter_signing_public_key: [u8; 32] = adapter_signing_key
        .public_key()
        .as_ref()
        .try_into()
        .map_err(|_| ServiceChannelCryptoError::InvalidSignature)?;
    let adapter_hello = AdapterChannelHello {
        adapter_challenge,
        adapter_ephemeral_key,
        adapter_signing_public_key,
        signature: [0; 64],
    };
    let mut context = context.clone();
    context.adapter_challenge = adapter_challenge;
    let transcript = transcript(&context, client_hello, &adapter_hello);
    let signature: [u8; 64] = adapter_signing_key
        .sign(&transcript)
        .as_ref()
        .try_into()
        .map_err(|_| ServiceChannelCryptoError::InvalidSignature)?;
    let adapter_hello = AdapterChannelHello {
        signature,
        ..adapter_hello
    };
    let shared = agreement::agree_ephemeral(
        private_key,
        &AgreementPublicKey::new(&X25519, &client_hello.client_ephemeral_key),
        |material| material.to_vec(),
    )
    .map_err(|_| ServiceChannelCryptoError::KeyAgreementFailed)?;
    let shared = Zeroizing::new(shared);
    let cipher = derive_cipher(&shared, &transcript, ChannelRole::Adapter)?;
    Ok((adapter_hello, cipher))
}

fn transcript(
    context: &ServiceChannelContext,
    client: &ClientChannelHello,
    adapter: &AdapterChannelHello,
) -> Vec<u8> {
    let mut output = Vec::with_capacity(256);
    output.extend_from_slice(DOMAIN);
    output.push(2);
    output.extend_from_slice(context.session_id.as_bytes());
    output.extend_from_slice(context.device_id.as_bytes());
    output.extend_from_slice(context.controller_id.as_bytes());
    output.extend_from_slice(context.adapter_id.as_bytes());
    output.extend_from_slice(&(SERVICE_ID.len() as u16).to_be_bytes());
    output.extend_from_slice(SERVICE_ID);
    output.extend_from_slice(&client.client_nonce);
    output.extend_from_slice(&adapter.adapter_challenge);
    output.extend_from_slice(&client.client_ephemeral_key);
    output.extend_from_slice(&adapter.adapter_ephemeral_key);
    output.extend_from_slice(&adapter.adapter_signing_public_key);
    output
}

#[derive(Clone, Copy)]
enum ChannelRole {
    Client,
    Adapter,
}

struct DirectionalKey {
    key: LessSafeKey,
    base_nonce: [u8; 12],
    next_sequence: u64,
    direction: u8,
}

impl Drop for DirectionalKey {
    fn drop(&mut self) {
        self.base_nonce.zeroize();
    }
}

/// Per-direction authenticated frame protection. DataChannel frames must be
/// passed through this object in both directions; sequence numbers are strict
/// and a replayed, reordered, or modified frame fails closed.
pub struct ServiceChannelCipher {
    send: DirectionalKey,
    receive: DirectionalKey,
    transcript_hash: [u8; 32],
    finished_key: [u8; 32],
    role: ChannelRole,
    peer_finished_verified: bool,
}

impl ServiceChannelCipher {
    /// MAC proving this endpoint derived the transcript-bound ECDH key. The
    /// adapter must verify `Client` before consuming the Connect grant; the
    /// client verifies `Adapter` before sending or accepting RPC frames.
    pub fn finished(&self, role: ChannelRoleName) -> [u8; 32] {
        let message = self.finished_message(role);
        hmac::sign(
            &hmac::Key::new(hmac::HMAC_SHA256, &self.finished_key),
            &message,
        )
        .as_ref()
        .try_into()
        .expect("HMAC-SHA256 output is 32 bytes")
    }

    fn finished_message(&self, role: ChannelRoleName) -> Vec<u8> {
        let label = match role {
            ChannelRoleName::Client => b"client-finished".as_slice(),
            ChannelRoleName::Adapter => b"adapter-finished".as_slice(),
        };
        let mut message = Vec::with_capacity(self.transcript_hash.len() + label.len());
        message.extend_from_slice(&self.transcript_hash);
        message.extend_from_slice(label);
        message
    }

    pub fn verify_finished(
        &mut self,
        role: ChannelRoleName,
        received: &[u8],
    ) -> Result<(), ServiceChannelCryptoError> {
        let expected_peer_role = match self.role {
            ChannelRole::Client => ChannelRoleName::Adapter,
            ChannelRole::Adapter => ChannelRoleName::Client,
        };
        if role != expected_peer_role {
            return Err(ServiceChannelCryptoError::InvalidFrame);
        }
        hmac::verify(
            &hmac::Key::new(hmac::HMAC_SHA256, &self.finished_key),
            &self.finished_message(role),
            received,
        )
        .map_err(|_| ServiceChannelCryptoError::AuthenticationFailed)?;
        self.peer_finished_verified = true;
        Ok(())
    }

    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, ServiceChannelCryptoError> {
        if !self.peer_finished_verified {
            return Err(ServiceChannelCryptoError::HandshakeIncomplete);
        }
        if plaintext.len() > MAX_SERVICE_CHANNEL_FRAME_BYTES - FRAME_HEADER_BYTES - 16 {
            return Err(ServiceChannelCryptoError::FrameTooLarge);
        }
        let sequence = self.send.next_sequence;
        self.send.next_sequence = sequence
            .checked_add(1)
            .ok_or(ServiceChannelCryptoError::SequenceExhausted)?;
        let mut frame = Vec::with_capacity(FRAME_HEADER_BYTES + plaintext.len() + 16);
        frame.push(FRAME_VERSION);
        frame.push(self.send.direction);
        frame.extend_from_slice(&sequence.to_be_bytes());
        let nonce = make_nonce(&self.send.base_nonce, sequence);
        let aad = make_aad(&self.transcript_hash, self.send.direction, sequence);
        let mut body = Zeroizing::new(plaintext.to_vec());
        let tag = self
            .send
            .key
            .seal_in_place_separate_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(aad),
                &mut body,
            )
            .map_err(|_| ServiceChannelCryptoError::AuthenticationFailed)?;
        frame.extend_from_slice(&body);
        frame.extend_from_slice(tag.as_ref());
        Ok(frame)
    }

    pub fn decrypt(&mut self, frame: &[u8]) -> Result<Vec<u8>, ServiceChannelCryptoError> {
        if !self.peer_finished_verified {
            return Err(ServiceChannelCryptoError::HandshakeIncomplete);
        }
        if frame.len() > MAX_SERVICE_CHANNEL_FRAME_BYTES {
            return Err(ServiceChannelCryptoError::FrameTooLarge);
        }
        if frame.len() < FRAME_HEADER_BYTES + 16 || frame[0] != FRAME_VERSION {
            return Err(ServiceChannelCryptoError::InvalidFrame);
        }
        if frame[1] != self.receive.direction {
            return Err(ServiceChannelCryptoError::InvalidFrame);
        }
        let sequence = u64::from_be_bytes(
            frame[2..FRAME_HEADER_BYTES]
                .try_into()
                .map_err(|_| ServiceChannelCryptoError::InvalidFrame)?,
        );
        if sequence != self.receive.next_sequence {
            return Err(ServiceChannelCryptoError::InvalidFrame);
        }
        let nonce = make_nonce(&self.receive.base_nonce, sequence);
        let aad = make_aad(&self.transcript_hash, self.receive.direction, sequence);
        let mut body = Zeroizing::new(frame[FRAME_HEADER_BYTES..].to_vec());
        let plaintext = self
            .receive
            .key
            .open_in_place(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(aad),
                &mut body,
            )
            .map_err(|_| ServiceChannelCryptoError::AuthenticationFailed)?;
        let plaintext = plaintext.to_vec();
        self.receive.next_sequence = sequence
            .checked_add(1)
            .ok_or(ServiceChannelCryptoError::SequenceExhausted)?;
        Ok(plaintext)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelRoleName {
    Client,
    Adapter,
}

impl Drop for ServiceChannelCipher {
    fn drop(&mut self) {
        self.finished_key.zeroize();
        self.transcript_hash.zeroize();
    }
}

fn make_nonce(base: &[u8; 12], sequence: u64) -> [u8; 12] {
    let mut nonce = *base;
    let sequence_bytes = sequence.to_be_bytes();
    for (target, value) in nonce[4..].iter_mut().zip(sequence_bytes) {
        *target ^= value;
    }
    nonce
}

fn make_aad(transcript_hash: &[u8; 32], direction: u8, sequence: u64) -> Vec<u8> {
    let mut aad = Vec::with_capacity(41);
    aad.extend_from_slice(transcript_hash);
    aad.push(direction);
    aad.extend_from_slice(&sequence.to_be_bytes());
    aad
}

fn derive_cipher(
    shared: &[u8],
    transcript: &[u8],
    role: ChannelRole,
) -> Result<ServiceChannelCipher, ServiceChannelCryptoError> {
    struct Length;
    impl KeyType for Length {
        fn len(&self) -> usize {
            120
        }
    }
    let transcript_hash: [u8; 32] = digest::digest(&SHA256, transcript)
        .as_ref()
        .try_into()
        .map_err(|_| ServiceChannelCryptoError::KeyAgreementFailed)?;
    let salt = Salt::new(hkdf::HKDF_SHA256, &transcript_hash);
    let prk = salt.extract(shared);
    let info: [&[u8]; 2] = [KDF_INFO, &transcript_hash];
    let okm = prk
        .expand(&info, Length)
        .map_err(|_| ServiceChannelCryptoError::KeyAgreementFailed)?;
    let mut material = Zeroizing::new([0; 120]);
    okm.fill(&mut material[..])
        .map_err(|_| ServiceChannelCryptoError::KeyAgreementFailed)?;
    let client_key = make_key(&material[0..32])?;
    let adapter_key = make_key(&material[32..64])?;
    let client_nonce: [u8; 12] = material[64..76]
        .try_into()
        .map_err(|_| ServiceChannelCryptoError::KeyAgreementFailed)?;
    let adapter_nonce: [u8; 12] = material[76..88]
        .try_into()
        .map_err(|_| ServiceChannelCryptoError::KeyAgreementFailed)?;
    let finished_key: [u8; 32] = material[88..120]
        .try_into()
        .map_err(|_| ServiceChannelCryptoError::KeyAgreementFailed)?;
    let (send, receive) = match role {
        ChannelRole::Client => (
            DirectionalKey {
                key: client_key,
                base_nonce: client_nonce,
                next_sequence: 0,
                direction: 0,
            },
            DirectionalKey {
                key: adapter_key,
                base_nonce: adapter_nonce,
                next_sequence: 0,
                direction: 1,
            },
        ),
        ChannelRole::Adapter => (
            DirectionalKey {
                key: adapter_key,
                base_nonce: adapter_nonce,
                next_sequence: 0,
                direction: 1,
            },
            DirectionalKey {
                key: client_key,
                base_nonce: client_nonce,
                next_sequence: 0,
                direction: 0,
            },
        ),
    };
    Ok(ServiceChannelCipher {
        send,
        receive,
        transcript_hash,
        finished_key,
        role,
        peer_finished_verified: false,
    })
}

fn make_key(key: &[u8]) -> Result<LessSafeKey, ServiceChannelCryptoError> {
    let unbound = UnboundKey::new(&aead::CHACHA20_POLY1305, key)
        .map_err(|_| ServiceChannelCryptoError::KeyAgreementFailed)?;
    Ok(LessSafeKey::new(unbound))
}

/// Parse an Ed25519 PKCS#8 adapter signing key. Keep the owning bytes in a
/// protected secret store; this function exists so the adapter can load it.
pub fn adapter_signing_key(pkcs8: &[u8]) -> Result<Ed25519KeyPair, ServiceChannelCryptoError> {
    Ed25519KeyPair::from_pkcs8(pkcs8).map_err(|_| ServiceChannelCryptoError::InvalidSignature)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_channel_control_codec_is_strict_and_round_trips() {
        for (message, kind) in [
            (ServiceChannelControlMessage::ClientReady, 1),
            (ServiceChannelControlMessage::Admitted, 2),
        ] {
            let encoded = encode_service_channel_control_message(message);
            assert_eq!(encoded.len(), CONTROL_FRAME_BYTES);
            assert_eq!(encoded[5], kind);
            assert_eq!(
                decode_service_channel_control_message(&encoded),
                Ok(message)
            );
        }

        let mut invalid =
            encode_service_channel_control_message(ServiceChannelControlMessage::ClientReady);
        invalid[5] = 3;
        assert_eq!(
            decode_service_channel_control_message(&invalid),
            Err(ServiceChannelCryptoError::InvalidFrame)
        );
        assert_eq!(
            decode_service_channel_control_message(&invalid[..5]),
            Err(ServiceChannelCryptoError::InvalidFrame)
        );
        invalid[4] = CONTROL_VERSION + 1;
        assert_eq!(
            decode_service_channel_control_message(&invalid),
            Err(ServiceChannelCryptoError::InvalidFrame)
        );
    }
    use ring::signature::Ed25519KeyPair;

    fn context() -> ServiceChannelContext {
        ServiceChannelContext {
            session_id: Uuid::new_v4(),
            device_id: Uuid::new_v4(),
            controller_id: Uuid::new_v4(),
            adapter_id: Uuid::new_v4(),
            client_nonce: [0; 32],
            adapter_challenge: [0; 32],
        }
    }

    fn signing_key() -> Ed25519KeyPair {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
            .expect("generate test signing key");
        Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).expect("parse test signing key")
    }

    #[test]
    fn handshake_wire_codec_round_trips_all_message_types() {
        let messages = [
            ServiceChannelHandshakeMessage::ClientHello(ClientChannelHello {
                client_nonce: [1; 32],
                client_ephemeral_key: [2; 32],
            }),
            ServiceChannelHandshakeMessage::AdapterHello(AdapterChannelHello {
                adapter_challenge: [3; 32],
                adapter_ephemeral_key: [4; 32],
                adapter_signing_public_key: [5; 32],
                signature: [6; 64],
            }),
            ServiceChannelHandshakeMessage::ClientProof {
                proof: ClientChannelProof { signature: [7; 64] },
                finished: [8; 32],
            },
            ServiceChannelHandshakeMessage::AdapterFinished([9; 32]),
        ];

        for message in messages {
            let wire = encode_service_channel_handshake_message(&message);
            assert!(wire.len() <= MAX_SERVICE_CHANNEL_HANDSHAKE_MESSAGE_BYTES);
            assert_eq!(decode_service_channel_handshake_message(&wire), Ok(message));
        }
    }

    #[test]
    fn handshake_wire_codec_rejects_malformed_and_oversized_messages() {
        let valid = encode_service_channel_handshake_message(
            &ServiceChannelHandshakeMessage::ClientHello(ClientChannelHello {
                client_nonce: [11; 32],
                client_ephemeral_key: [12; 32],
            }),
        );

        let mut bad_magic = valid.clone();
        bad_magic[0] ^= 0xff;
        assert_eq!(
            decode_service_channel_handshake_message(&bad_magic),
            Err(ServiceChannelCryptoError::InvalidFrame)
        );
        let mut bad_version = valid.clone();
        bad_version[4] = HANDSHAKE_VERSION + 1;
        assert_eq!(
            decode_service_channel_handshake_message(&bad_version),
            Err(ServiceChannelCryptoError::InvalidFrame)
        );
        let mut unknown_kind = valid.clone();
        unknown_kind[5] = 0xff;
        assert_eq!(
            decode_service_channel_handshake_message(&unknown_kind),
            Err(ServiceChannelCryptoError::InvalidFrame)
        );
        assert_eq!(
            decode_service_channel_handshake_message(&valid[..valid.len() - 1]),
            Err(ServiceChannelCryptoError::InvalidFrame)
        );
        let mut trailing = valid.clone();
        trailing.push(0);
        assert_eq!(
            decode_service_channel_handshake_message(&trailing),
            Err(ServiceChannelCryptoError::InvalidFrame)
        );
        assert_eq!(
            decode_service_channel_handshake_message(&[]),
            Err(ServiceChannelCryptoError::InvalidFrame)
        );
        assert_eq!(
            decode_service_channel_handshake_message(&vec![
                0;
                MAX_SERVICE_CHANNEL_HANDSHAKE_MESSAGE_BYTES
                    + 1
            ]),
            Err(ServiceChannelCryptoError::FrameTooLarge)
        );
    }

    #[test]
    fn v2_channel_transcript_matches_the_connect_conformance_vector() {
        let context = ServiceChannelContext {
            session_id: Uuid::parse_str("00112233-4455-6677-8899-aabbccddeeff").unwrap(),
            device_id: Uuid::parse_str("ffeeddcc-bbaa-9988-7766-554433221100").unwrap(),
            controller_id: Uuid::parse_str("01234567-89ab-cdef-0123-456789abcdef").unwrap(),
            adapter_id: Uuid::parse_str("fedcba98-7654-3210-fedc-ba9876543210").unwrap(),
            client_nonce: [0x11; 32],
            adapter_challenge: [0x22; 32],
        };
        let client = ClientChannelHello {
            client_nonce: [0x11; 32],
            client_ephemeral_key: [0x33; 32],
        };
        let adapter = AdapterChannelHello {
            adapter_challenge: [0x22; 32],
            adapter_ephemeral_key: [0x44; 32],
            adapter_signing_public_key: [0x55; 32],
            signature: [0; 64],
        };
        let transcript = transcript(&context, &client, &adapter);
        let hash = digest::digest(&SHA256, &transcript);
        let encoded = hash
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        assert_eq!(
            encoded,
            "402cfaa4526e0a7fceb18b4e99de9d7a953cf6f517ba887e49c15b26aa8fa9e2"
        );
    }

    fn pair() -> (ServiceChannelCipher, ServiceChannelCipher) {
        let context = context();
        let client = ClientChannelHandshake::new(
            context.session_id,
            context.device_id,
            context.controller_id,
            context.adapter_id,
            [41; 32],
        )
        .expect("new client handshake");
        let mut adapter_context = context;
        adapter_context.client_nonce = client.hello().client_nonce;
        let client_hello = client.hello().clone();
        let adapter_key = signing_key();
        let (adapter_hello, mut adapter_cipher) =
            adapter_channel_hello(&adapter_context, &client_hello, &adapter_key)
                .expect("new adapter handshake");
        let expected_key: [u8; 32] = adapter_key
            .public_key()
            .as_ref()
            .try_into()
            .expect("Ed25519 public key width");
        let client_signing_key = signing_key();
        let client_public: [u8; 32] = client_signing_key
            .public_key()
            .as_ref()
            .try_into()
            .expect("Ed25519 public key width");
        let (proof, mut client_cipher) = client
            .complete(&adapter_hello, &expected_key, |transcript| {
                client_signing_key
                    .sign(transcript)
                    .as_ref()
                    .try_into()
                    .map_err(|_| ServiceChannelCryptoError::InvalidSignature)
            })
            .expect("complete client handshake");
        let mut proof_context = adapter_context.clone();
        proof_context.adapter_challenge = adapter_hello.adapter_challenge;
        verify_client_channel_proof(
            &proof_context,
            &client_hello,
            &adapter_hello,
            &client_public,
            &proof,
        )
        .expect("verify enrolled client proof");
        let mut wrong_context = proof_context.clone();
        wrong_context.controller_id = Uuid::new_v4();
        assert_eq!(
            verify_client_channel_proof(
                &wrong_context,
                &client_hello,
                &adapter_hello,
                &client_public,
                &proof,
            ),
            Err(ServiceChannelCryptoError::InvalidSignature)
        );
        let mut wrong_finished = client_cipher.finished(ChannelRoleName::Client);
        wrong_finished[0] ^= 1;
        assert_eq!(
            adapter_cipher.verify_finished(ChannelRoleName::Client, &wrong_finished),
            Err(ServiceChannelCryptoError::AuthenticationFailed)
        );
        assert_eq!(
            client_cipher.finished(ChannelRoleName::Client),
            adapter_cipher.finished(ChannelRoleName::Client),
            "both endpoints must derive the same Finished MAC"
        );
        adapter_cipher
            .verify_finished(
                ChannelRoleName::Client,
                &client_cipher.finished(ChannelRoleName::Client),
            )
            .expect("verify client key confirmation before consume");
        client_cipher
            .verify_finished(
                ChannelRoleName::Adapter,
                &adapter_cipher.finished(ChannelRoleName::Adapter),
            )
            .expect("verify adapter key confirmation before RPC");
        (client_cipher, adapter_cipher)
    }

    #[test]
    fn authenticated_handshake_derives_opposite_directional_keys() {
        let (mut client, mut adapter) = pair();
        let frame = client.encrypt(b"rpc request").expect("encrypt request");
        assert_eq!(
            adapter.decrypt(&frame).expect("decrypt request"),
            b"rpc request"
        );
        let response = adapter.encrypt(b"rpc response").expect("encrypt response");
        assert_eq!(
            client.decrypt(&response).expect("decrypt response"),
            b"rpc response"
        );
    }

    #[test]
    fn rpc_frames_are_blocked_until_peer_finished_is_verified() {
        let mut cipher = derive_cipher(
            b"test shared secret",
            b"test transcript",
            ChannelRole::Client,
        )
        .expect("derive test cipher");
        assert_eq!(
            cipher.encrypt(b"rpc"),
            Err(ServiceChannelCryptoError::HandshakeIncomplete)
        );
        assert_eq!(
            cipher.decrypt(b"frame"),
            Err(ServiceChannelCryptoError::HandshakeIncomplete)
        );
    }

    #[test]
    fn wrong_adapter_pin_and_replayed_or_modified_frames_fail_closed() {
        let context = context();
        let client = ClientChannelHandshake::new(
            context.session_id,
            context.device_id,
            context.controller_id,
            context.adapter_id,
            [42; 32],
        )
        .expect("new client handshake");
        let mut adapter_context = context;
        adapter_context.client_nonce = client.hello().client_nonce;
        let adapter_key = signing_key();
        let (adapter_hello, _) =
            adapter_channel_hello(&adapter_context, client.hello(), &adapter_key)
                .expect("new adapter handshake");
        assert_eq!(
            client
                .complete(&adapter_hello, &[0; 32], |_| Ok([7; 64]))
                .err(),
            Some(ServiceChannelCryptoError::InvalidSignature)
        );

        let (mut client, mut adapter) = pair();
        let frame = client.encrypt(b"secret").expect("encrypt frame");
        let mut modified = frame.clone();
        *modified.last_mut().expect("tag byte") ^= 1;
        assert_eq!(
            adapter.decrypt(&modified),
            Err(ServiceChannelCryptoError::AuthenticationFailed)
        );
        assert_eq!(adapter.decrypt(&frame).expect("valid frame"), b"secret");
        assert_eq!(
            adapter.decrypt(&frame),
            Err(ServiceChannelCryptoError::InvalidFrame)
        );
        assert_eq!(
            adapter.decrypt(&vec![0; MAX_SERVICE_CHANNEL_FRAME_BYTES + 1]),
            Err(ServiceChannelCryptoError::FrameTooLarge)
        );
    }
}
