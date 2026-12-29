// SPDX-License-Identifier: AGPL-3.0-only
//! Native Ozma client library.
//!
//! Two independent surfaces are exposed:
//!
//! - [`ControllerClient`] speaks the controller's real node API
//!   (`/api/v1/nodes`, `/api/v1/nodes/{id}`, `/api/v1/nodes/{id}/activate`)
//!   over HTTP(S) with rustls and an optional bearer token.
//! - [`NativeSessionClient`] connects directly to a node over the native QUIC
//!   transport, sends `Hello`, consumes `HelloAck`, receives opaque video
//!   datagrams and session events, and sends input or `ReleaseAll`.
//!
//! [`NodeApiClient`] is the node control plane: it creates sessions
//! (`POST /api/v1/sessions`), approves consent
//! (`POST /api/v1/sessions/{id}/approve`), starts them
//! (`POST /api/v1/sessions/{id}/start`), and fetches
//! `GET /api/v1/transport` so a headless client can obtain the self-signed
//! certificate's DER (base64 in JSON) and use it to pin the QUIC connection. A
//! local `--cert` file remains a supported override.
//!
//! The library never decodes video and never requires a controller or capture
//! hardware for its tests.

#![forbid(unsafe_code)]

pub mod capture;
pub mod cert;
pub mod connect;
pub mod connect_key_store;
#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
pub mod connect_session_store;
#[cfg(target_os = "linux")]
pub mod connect_tunnel;
mod controller;
pub mod error;
pub mod frame_output;
pub mod handoff;
mod http;
mod node_api;
pub mod rdp;
pub mod scene_render;
pub mod service_channel_client;
pub mod service_channel_crypto;
pub mod service_rpc;
mod session;
pub mod video;
pub mod vnc;
pub mod xpra_peer;

pub use capture::{
    ClientCapture, ClientCaptureOptions, ClientCaptureState, CAMERA_FRAGMENT_PAYLOAD,
    CAMERA_TRACK_ID,
};
pub use cert::{
    certificate_der_from_base64, certificate_fingerprint, load_certificate, normalize_fingerprint,
    parse_certificate, verify_certificate_fingerprint, verify_descriptor_fingerprint,
};
pub use connect::{
    new_connect_registration_id, ConnectClient, ConnectClientBuilder, ConnectController,
    ConnectControllerProvisioningState, ConnectDevice, ConnectDeviceEnrollmentRequest,
    ConnectDeviceEnrollmentResponse, ConnectDeviceStatus, ConnectInvitationRedeemRequest,
    ConnectLoginRequest, ConnectQuicIdentityChallenge, ConnectQuicIdentityProof,
    ConnectQuicIdentityRegistration, ConnectQuicIdentityStatus, ConnectRemoteAccessConfig,
    ConnectRemoteConfigStatus, ConnectServiceId, ConnectServiceSessionAudience,
    ConnectServiceSessionOffer, ConnectServiceSessionRequest, ConnectServiceSessionTicket,
    ConnectServiceSignalBatch, ConnectServiceSignalEvent, ConnectServiceSignalPayload,
    ConnectServiceSignalSender, ConnectSession, ConnectUser,
};
#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
pub use connect_key_store::SecretServiceConnectDeviceKeyStore;
#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
pub use connect_key_store::SecretServiceConnectDeviceKeyStore as NativeConnectDeviceKeyStore;
pub use connect_key_store::{ConnectDeviceKeyStore, ConnectServiceProofKey};
#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
pub use connect_session_store::SecretServiceConnectSessionStore;
#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
pub use connect_session_store::SecretServiceConnectSessionStore as NativeConnectSessionStore;
#[cfg(target_os = "linux")]
pub use connect_tunnel::{
    create_connect_quic_identity_proof, register_connect_quic_identity, ConnectTunnelTransport,
    ConnectTunnelTransportError, ConnectTunnelTransportPreference, LinuxConnectDeviceInfo,
    LinuxConnectTunnel, LinuxConnectTunnelStatus,
};
pub use controller::{
    ActivateResponse, ControllerClient, ControllerClientBuilder, ControllerNode, NodeList,
};
pub use error::codes;
pub use node_api::{
    fetch_transport_info, FetchedTransportInfo, NodeApiClient, NodeApiClientBuilder,
};
pub use service_channel_client::{ServiceChannelClient, ServiceChannelClientOptions};
pub use service_channel_crypto::{
    adapter_channel_hello, adapter_signing_key, verify_client_channel_proof, AdapterChannelHello,
    ChannelRoleName, ClientChannelHandshake, ClientChannelHello, ClientChannelProof,
    ServiceChannelCipher, ServiceChannelContext, ServiceChannelCryptoError,
    MAX_SERVICE_CHANNEL_FRAME_BYTES,
};
pub use service_rpc::{
    ServiceRpcAuthResult, ServiceRpcControllerSummary, ServiceRpcErrorCode,
    ServiceRpcErrorResponse, ServiceRpcFrameError, ServiceRpcNodeSummary, ServiceRpcOperation,
    ServiceRpcReply, ServiceRpcRequest, ServiceRpcResponse, MAX_SERVICE_RPC_NODE_SUMMARIES,
    MAX_SERVICE_RPC_REQUEST_BYTES, MAX_SERVICE_RPC_RESPONSE_BYTES, SERVICE_RPC_CONTRACT_VERSION,
};
pub use session::{ClientEvent, MediaPacket, NativeClientConfig, NativeSessionClient};

pub use video::{VideoAssembler, VideoAssemblyError, VideoFrame};
