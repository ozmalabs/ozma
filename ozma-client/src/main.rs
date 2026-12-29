// SPDX-License-Identifier: AGPL-3.0-only
//! Headless native Ozma client.
//!
//! `list`, `get`, and `activate` exercise the controller control plane.
//! `connect` discovers a node through the controller, creates and starts a
//! node session, fetches the native QUIC transport, and runs the probe loop
//! against the live session. `probe` remains the lower-level M1 acceptance
//! harness: it takes an existing offer, performs `Hello`/`HelloAck`, waits for
//! one video datagram, sends `ReleaseAll`, and closes.
//! `probe --input-latency` additionally measures client send to the first
//! client-visible encoded frame. It does not measure decode, display scanout,
//! or input-to-photon latency.
//!
//! Neither command decodes live video or needs a GUI.

#![forbid(unsafe_code)]

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
#[cfg(target_os = "linux")]
use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand, ValueEnum};
use ozma_client::{
    codes, fetch_transport_info, load_certificate, ClientCaptureOptions, ClientCaptureState,
    ClientEvent, ControllerClient, ControllerNode, NativeClientConfig, NativeSessionClient,
    NodeApiClient, VideoAssembler, VideoFrame,
};
#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
use ozma_client::{
    new_connect_registration_id, ConnectClient, ConnectDeviceEnrollmentRequest,
    ConnectDeviceKeyStore, ConnectDeviceStatus, ConnectInvitationRedeemRequest,
    ConnectLoginRequest, ConnectServiceProofKey, ConnectSession, NativeConnectDeviceKeyStore,
    NativeConnectSessionStore, ServiceChannelClient, ServiceChannelClientOptions,
};
#[cfg(target_os = "linux")]
use ozma_client::{
    register_connect_quic_identity, ConnectTunnelTransportPreference, LinuxConnectTunnel,
};
#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
use ozma_client::{ServiceRpcReply, ServiceRpcRequest, ServiceRpcResponse};
use ozma_decode::VideoDecoder as _;
#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
use ozma_mesh::WgPrivateKey;
use ozma_protocol::{
    ApiError, AudioSpec, ChannelKind, ClientId, ConsentRequirement, DisplayMode, InputEvent,
    InputSpec, LocalDisplayAction, PointerMode, PrivacyPolicy, Session, SessionOffer, SessionSpec,
    SessionState, TrackId, TrackKind, TrackSpec, TransportPreference,
};
use serde_json::json;
#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
use zeroize::Zeroizing;

#[derive(Debug, Parser)]
#[command(
    name = "ozma-client",
    version,
    about = "Native Ozma controller and session client",
    long_about = None
)]
struct Cli {
    /// Controller base URL, for example http://controller:7380.
    #[arg(long, global = true, env = "OZMA_CONTROLLER_URL", value_name = "URL")]
    controller: Option<String>,

    /// Optional bearer token for the controller or node API.
    #[arg(
        long = "controller-token",
        global = true,
        env = "OZMA_CONTROLLER_TOKEN",
        value_name = "TOKEN"
    )]
    controller_token: Option<String>,

    /// Accept invalid TLS certificates for the controller/node HTTP API.
    ///
    /// QUIC pinning still requires the node certificate (--cert or --node).
    #[arg(long, global = true)]
    insecure: bool,

    /// Emit machine-readable JSON.
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Command,
}

/// Consent requirement requested in the session spec.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum ConsentArg {
    /// Never ask the node's local operator (unless node policy overrides it).
    Never,
    /// Ask only when the node is a workstation.
    Workstation,
    /// Always ask the node's local operator.
    Always,
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
#[derive(Clone, Copy, Debug, ValueEnum)]
enum ServiceOperationArg {
    ControllerSummary,
    NodesList,
    NodeStatus,
}

impl From<ConsentArg> for ConsentRequirement {
    fn from(value: ConsentArg) -> Self {
        match value {
            ConsentArg::Never => ConsentRequirement::Never,
            ConsentArg::Workstation => ConsentRequirement::Workstation,
            ConsentArg::Always => ConsentRequirement::Always,
        }
    }
}

#[derive(Debug, Subcommand)]
enum Command {
    /// List nodes known to the controller.
    List,

    /// Make a controller node active.
    Activate {
        /// Node id, exactly as returned by `list`.
        node: String,
    },

    /// Fetch one controller node.
    Get {
        /// Node id, exactly as returned by `list`.
        node: String,
    },

    /// Discover a node through the controller, start a session, and probe it.
    Connect {
        /// Node id, exactly as returned by `list`.
        #[arg(long, value_name = "ID")]
        node_id: String,

        /// Capture source id. Omit to let the node choose its default source.
        #[arg(long, value_name = "PATH|ID")]
        source: Option<String>,

        /// Publish this client's camera to the node. Optionally name a capture
        /// source; a bare flag uses the first available source.
        #[arg(long, value_name = "SOURCE", num_args = 0..=1, default_missing_value = "")]
        camera: Option<String>,

        /// Publish this client's microphone. Optionally name an ALSA device or
        /// `default`; a bare flag uses the default source. This also requests
        /// `audio.mic = true` when the session is created.
        #[arg(long, value_name = "SOURCE", num_args = 0..=1, default_missing_value = "")]
        mic: Option<String>,

        /// Requested capture width (with --height/--fps).
        #[arg(long, default_value_t = 1920, value_parser = clap::value_parser!(u32).range(1..))]
        width: u32,

        /// Requested capture height (with --width/--fps).
        #[arg(long, default_value_t = 1080, value_parser = clap::value_parser!(u32).range(1..))]
        height: u32,

        /// Requested capture refresh rate in Hz.
        #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u32).range(1..))]
        fps: u32,

        /// Request audio in addition to video.
        #[arg(long)]
        audio: bool,

        /// Write the first video payload to this file.
        #[arg(long, value_name = "FILE")]
        save_video: Option<PathBuf>,

        /// Decode the first complete access unit and write a PPM image here.
        #[arg(long, value_name = "FILE")]
        save_frame: Option<PathBuf>,

        /// Seconds to wait for HelloAck and for the first video datagram.
        #[arg(long, default_value_t = 10, value_name = "SECONDS")]
        timeout: u64,

        /// Consent policy to request from the node.
        #[arg(long, value_enum, default_value_t = ConsentArg::Never)]
        consent: ConsentArg,

        /// TLS server name for certificate validation.
        #[arg(long, default_value = "localhost")]
        server_name: String,
    },

    /// Connect to a node and measure receipt of a complete video frame.
    ///
    /// `--camera`/`--mic` are intentionally not accepted here: `probe` only
    /// receives, and the node owns capture in that flow.
    Probe {
        /// A SessionOffer JSON file, or inline JSON beginning with `{`.
        #[arg(long, value_name = "JSON|PATH")]
        offer: String,

        /// DER or PEM certificate file. Overrides --node certificate fetching.
        #[arg(long, value_name = "FILE")]
        cert: Option<PathBuf>,

        /// Node API base URL; fetch /api/v1/transport to obtain the DER cert.
        #[arg(long, env = "OZMA_NODE_URL", value_name = "URL")]
        node: Option<String>,

        /// Override the session token from the offer.
        #[arg(long, env = "OZMA_SESSION_TOKEN", value_name = "TOKEN")]
        token: Option<String>,

        /// TLS server name for certificate validation.
        #[arg(long, default_value = "localhost")]
        server_name: String,

        /// Seconds to wait for HelloAck and for the first video datagram.
        #[arg(long, default_value_t = 10, value_name = "SECONDS")]
        timeout: u64,

        /// Write the first video payload to this file.
        #[arg(long, value_name = "FILE")]
        save_video: Option<PathBuf>,

        /// Decode the first complete access unit and write a PPM image here.
        #[arg(long, value_name = "FILE")]
        save_frame: Option<PathBuf>,

        /// Negotiate scene support and wait for at least this overlay revision.
        #[arg(long, value_name = "REVISION", value_parser = clap::value_parser!(u64).range(1..))]
        scene_revision: Option<u64>,

        /// Measure input-to-encoded-frame latency with a harmless ReleaseAll
        /// probe instead of only waiting for the first video frame.
        ///
        /// This measures client send to client-visible encoded frame arrival,
        /// not decode, display scanout, or photon latency.
        #[arg(long)]
        input_latency: bool,
    },

    /// Manage an Ozma Connect account using the OS credential store.
    #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
    ConnectAccount {
        /// Private Connect API base URL; credentials are stored bound to this URL.
        #[arg(long, env = "OZMA_CONNECT_URL", value_name = "URL")]
        connect_url: String,

        #[command(subcommand)]
        command: ConnectAccountCommand,
    },
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
#[derive(Debug, Subcommand)]
enum ConnectAccountCommand {
    /// Activate an invitation. Code and password are read from hidden prompts.
    Redeem {
        #[arg(long, value_name = "EMAIL")]
        email: String,
    },
    /// Sign in. Password is read from a hidden prompt.
    Login {
        #[arg(long, value_name = "EMAIL")]
        email: String,
    },
    /// List controllers owned by the stored account session.
    Controllers,
    /// List devices owned by the stored account session.
    Devices,
    /// Register this client with Connect without creating a tunnel or changing host routes.
    Enroll {
        /// UUID of an active controller owned by this account.
        #[arg(long, value_name = "UUID")]
        controller_id: String,
        /// Friendly device name shown in Connect inventory.
        #[arg(long, value_name = "NAME")]
        name: String,
        /// Start a fresh registration instead of resuming the saved pending one.
        #[arg(long)]
        new_registration: bool,
    },
    /// Open the no-admin Connect service channel and issue one typed read-only RPC.
    Service {
        /// UUID of the enrolled Connect device on this client.
        #[arg(long, value_name = "UUID")]
        device_id: String,
        /// UUID of an owned controller.
        #[arg(long, value_name = "UUID")]
        controller_id: String,
        /// Local Ozma controller username (separate from the Connect account).
        #[arg(long, value_name = "USERNAME")]
        controller_username: String,
        /// Fixed service RPC operation.
        #[arg(long, value_enum, default_value = "controller-summary")]
        operation: ServiceOperationArg,
        /// Required only for `--operation node-status`.
        #[arg(long, value_name = "NODE-ID")]
        node_id: Option<String>,
        /// Optional direct ICE STUN URL. TURN is intentionally unavailable.
        #[arg(long = "stun-url", value_name = "URL")]
        stun_urls: Vec<String>,
    },
    /// Register the device's persistent QUIC client identity without creating
    /// a TUN or changing host routes. This proves key ownership only; Connect
    /// tunnel authorization and a serving QUIC gateway are separate features.
    #[cfg(target_os = "linux")]
    QuicIdentity {
        /// UUID of the already enrolled device.
        #[arg(long, value_name = "UUID")]
        device_id: String,
    },
    /// Show the device's current Connect QUIC identity registration state.
    #[cfg(target_os = "linux")]
    QuicIdentityStatus {
        /// UUID of the enrolled device.
        #[arg(long, value_name = "UUID")]
        device_id: String,
    },
    /// Revoke the device's Connect QUIC identity without revoking the device.
    #[cfg(target_os = "linux")]
    RevokeQuicIdentity {
        /// UUID of the enrolled device.
        #[arg(long, value_name = "UUID")]
        device_id: String,
    },
    /// Revoke the current account session and remove it from the OS credential store.
    Logout,
    /// Start the optional Linux IP tunnel for an enrolled device.
    #[cfg(target_os = "linux")]
    Tunnel {
        /// UUID of the enrolled device.
        #[arg(long, value_name = "UUID")]
        device_id: String,
        /// Controller `/health` URL reached through the `10.200.0.254/32` route.
        #[arg(long, value_name = "URL")]
        controller_health_url: String,
        /// Tunnel transport: auto prefers WireGuard and falls back to QUIC.
        #[arg(
            long,
            env = "OZMA_CONNECT_TRANSPORT",
            value_enum,
            default_value = "auto",
            value_name = "TRANSPORT"
        )]
        tunnel_transport: TunnelTransportArg,
        /// Seconds to wait for the link and controller health check.
        #[arg(long, default_value_t = 20, value_name = "SECONDS")]
        timeout: u64,
    },
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, ValueEnum)]
enum TunnelTransportArg {
    Auto,
    Wg,
    Quic,
}

#[cfg(target_os = "linux")]
impl From<TunnelTransportArg> for ConnectTunnelTransportPreference {
    fn from(value: TunnelTransportArg) -> Self {
        match value {
            TunnelTransportArg::Auto => Self::Auto,
            TunnelTransportArg::Wg => Self::WireGuard,
            TunnelTransportArg::Quic => Self::Quic,
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    init_tracing();
    let cli = Cli::parse();
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error [{}]: {}", error.code, error.message);
            if let Some(remediation) = &error.remediation {
                eprintln!("  remediation: {remediation}");
            }
            if !error.details.is_null() {
                eprintln!("  details: {}", error.details);
            }
            ExitCode::FAILURE
        }
    }
}

fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
}

#[derive(Clone, Debug)]
struct GlobalOptions {
    controller: Option<String>,
    controller_token: Option<String>,
    insecure: bool,
    json: bool,
}

async fn run(cli: Cli) -> Result<(), ApiError> {
    let options = GlobalOptions {
        controller: cli.controller,
        controller_token: cli.controller_token,
        insecure: cli.insecure,
        json: cli.json,
    };
    match cli.command {
        Command::List => list(&options).await,
        Command::Activate { node } => activate(&options, &node).await,
        Command::Get { node } => get(&options, &node).await,
        Command::Connect {
            node_id,
            source,
            camera,
            mic,
            width,
            height,
            fps,
            audio,
            save_video,
            save_frame,
            timeout,
            consent,
            server_name,
        } => {
            let args = ConnectArgs {
                node_id,
                source,
                camera,
                mic,
                width,
                height,
                fps,
                audio,
                save_video,
                save_frame,
                timeout,
                consent,
                server_name,
            };
            connect(&options, args).await
        }
        Command::Probe {
            offer,
            cert,
            node,
            token,
            server_name,
            timeout,
            save_video,
            save_frame,
            scene_revision,
            input_latency,
        } => {
            probe(
                &options,
                &offer,
                cert,
                node,
                token,
                server_name,
                timeout,
                save_video,
                save_frame,
                scene_revision,
                input_latency,
            )
            .await
        }
        #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
        Command::ConnectAccount {
            connect_url,
            command,
        } => connect_account(&connect_url, command, options.json).await,
    }
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
async fn connect_account(
    service_url: &str,
    command: ConnectAccountCommand,
    json_output: bool,
) -> Result<(), ApiError> {
    let client = ConnectClient::new(service_url)?;
    let sessions = NativeConnectSessionStore;
    match command {
        ConnectAccountCommand::Redeem { email } => {
            let invitation_code = prompt_hidden("Invitation code: ")?;
            let password = prompt_hidden("New password: ")?;
            let request = ConnectInvitationRedeemRequest {
                invitation_code: invitation_code.to_string(),
                email,
                password: password.to_string(),
            };
            let session = client.redeem_invitation(&request).await?;
            sessions.save_for_origin(&session, client.base_url())?;
            print_session_identity(
                &session.user.id,
                &session.user.email,
                &session.user.plan,
                json_output,
            );
            Ok(())
        }
        ConnectAccountCommand::Login { email } => {
            let password = prompt_hidden("Connect password: ")?;
            let request = ConnectLoginRequest {
                email,
                password: password.to_string(),
            };
            let session = client.login(&request).await?;
            sessions.save_for_origin(&session, client.base_url())?;
            print_session_identity(
                &session.user.id,
                &session.user.email,
                &session.user.plan,
                json_output,
            );
            Ok(())
        }
        ConnectAccountCommand::Controllers => {
            let session = load_connect_session(&client, &sessions).await?;
            let controllers = client.controllers(&session).await?;
            if json_output {
                println!("{}", json!({"items": controllers}));
                return Ok(());
            }
            for controller in controllers {
                println!(
                    "{}\t{}\t{}\t{}\t{}",
                    controller.id,
                    controller.name,
                    controller.status,
                    controller.provisioning_state,
                    controller.version.as_deref().unwrap_or("-")
                );
            }
            Ok(())
        }
        ConnectAccountCommand::Devices => {
            let session = load_connect_session(&client, &sessions).await?;
            let devices = client.devices(&session).await?;
            if json_output {
                println!("{}", json!({"items": devices}));
                return Ok(());
            }
            for device in devices {
                println!(
                    "{}\t{}\t{}\t{}\t{}",
                    device.id,
                    device.controller_id,
                    device.name,
                    device.status,
                    device.provisioning_state
                );
            }
            Ok(())
        }
        ConnectAccountCommand::Enroll {
            controller_id,
            name,
            new_registration,
        } => {
            let session = load_connect_session(&client, &sessions).await?;
            let key_store = NativeConnectDeviceKeyStore;
            let controller_id = uuid::Uuid::parse_str(&controller_id).map_err(|_| {
                ApiError::new(codes::CLIENT_CONFIG, "Controller ID must be a UUID.")
            })?;
            let account_id = session.user.id.clone();
            let pending_registration_id = key_store.pending_registration_id(&account_id)?;
            let registration_id = if new_registration {
                if pending_registration_id.is_some() {
                    return Err(ApiError::new(
                        codes::CLIENT_CONNECT_KEY_STORE,
                        "A pending Connect enrollment must be resumed before starting another.",
                    )
                    .with_remediation(
                        "Rerun enroll with the same controller ID and device name to finish the pending registration. Start a new registration after it becomes active and its keys are bound.",
                    ));
                }
                new_connect_registration_id()
            } else {
                pending_registration_id.unwrap_or_else(new_connect_registration_id)
            };
            let wireguard_key =
                match key_store.load_registration_key(&account_id, &registration_id)? {
                    Some(key) => key,
                    None => {
                        let key = WgPrivateKey::generate();
                        key_store.store_registration_key(&account_id, &registration_id, &key)?;
                        key
                    }
                };
            let proof_key = match key_store
                .load_registration_service_proof_key(&account_id, &registration_id)?
            {
                Some(key) => Some(key),
                None => {
                    let key = ConnectServiceProofKey::generate()?;
                    if key_store.store_registration_service_proof_key(
                        &account_id,
                        &registration_id,
                        &key,
                    )? {
                        Some(key)
                    } else {
                        None
                    }
                }
            };
            let request = ConnectDeviceEnrollmentRequest {
                controller_id: controller_id.to_string(),
                registration_id: registration_id.clone(),
                name,
                public_key: wireguard_key.public_key().0,
                service_proof_public_key: proof_key
                    .as_ref()
                    .map(ConnectServiceProofKey::public_key_base64)
                    .transpose()?,
                platform: std::env::consts::OS.to_owned(),
                client_version: env!("CARGO_PKG_VERSION").to_owned(),
            };
            let enrollment = client.enroll_device(&session, &request).await?;
            if enrollment.device.controller_id != request.controller_id {
                return Err(ApiError::new(
                    codes::CLIENT_CONNECT,
                    "Connect returned an enrolled device for a different controller.",
                ));
            }
            if enrollment.config.device_id != enrollment.device.id {
                return Err(ApiError::new(
                    codes::CLIENT_CONNECT,
                    "Connect returned remote configuration for a different device.",
                ));
            }
            let active = enrollment.device.provisioning_state == ConnectDeviceStatus::Active
                && enrollment.config.status == ozma_client::ConnectRemoteConfigStatus::Ready;
            let config_status = match &enrollment.config.status {
                ozma_client::ConnectRemoteConfigStatus::Pending => "pending",
                ozma_client::ConnectRemoteConfigStatus::Ready => "ready",
                ozma_client::ConnectRemoteConfigStatus::Revoked => "revoked",
            };
            if active {
                key_store.bind_registration(
                    &account_id,
                    &registration_id,
                    &enrollment.device.id,
                )?;
            }
            if json_output {
                println!(
                    "{}",
                    json!({
                        "device_id": enrollment.device.id,
                        "controller_id": enrollment.device.controller_id,
                        "registration_id": registration_id,
                        "name": enrollment.device.name,
                        "status": enrollment.device.provisioning_state,
                        "config_status": config_status,
                        "service_proof_key_stored": proof_key.is_some(),
                        "service_channel": "not_implemented",
                        "tunnel_started": false,
                    })
                );
            } else {
                println!("device_id: {}", enrollment.device.id);
                println!("registration_id: {registration_id}");
                println!("status: {}", enrollment.device.provisioning_state);
                println!("remote config: {config_status}");
                println!("service proof key stored: {}", proof_key.is_some());
                println!("tunnel started: no (enrollment does not change host networking)");
                println!("service channel: not implemented");
                if !active {
                    println!(
                        "device remains pending; re-run with the same controller and name to retry"
                    );
                }
                if proof_key.is_none() {
                    println!(
                        "this key store does not support service proof; the device is not eligible for service-session offers"
                    );
                }
            }
            Ok(())
        }
        ConnectAccountCommand::Service {
            device_id,
            controller_id,
            controller_username,
            operation,
            node_id,
            stun_urls,
        } => {
            let session = load_connect_session(&client, &sessions).await?;
            let device_id = uuid::Uuid::parse_str(&device_id)
                .map_err(|_| ApiError::new(codes::CLIENT_CONFIG, "Device ID must be a UUID."))?;
            let controller_id = uuid::Uuid::parse_str(&controller_id).map_err(|_| {
                ApiError::new(codes::CLIENT_CONFIG, "Controller ID must be a UUID.")
            })?;
            let key_store = NativeConnectDeviceKeyStore;
            let proof_key = key_store
                .load_service_proof_key(&session.user.id, &device_id.to_string())?
                .ok_or_else(|| {
                    ApiError::new(
                        codes::CLIENT_CONNECT_KEY_STORE,
                        "This enrolled device has no protected service proof key.",
                    )
                    .with_remediation("Re-enroll the device with a supported OS credential store.")
                })?;
            let request_id = uuid::Uuid::new_v4().to_string();
            let request = match operation {
                ServiceOperationArg::ControllerSummary => {
                    if node_id.is_some() {
                        return Err(ApiError::new(
                            codes::CLIENT_CONFIG,
                            "--node-id is only valid with --operation node-status.",
                        ));
                    }
                    ServiceRpcRequest::controller_summary(request_id)
                }
                ServiceOperationArg::NodesList => {
                    if node_id.is_some() {
                        return Err(ApiError::new(
                            codes::CLIENT_CONFIG,
                            "--node-id is only valid with --operation node-status.",
                        ));
                    }
                    ServiceRpcRequest::nodes_list(request_id)
                }
                ServiceOperationArg::NodeStatus => {
                    let node_id = node_id.ok_or_else(|| {
                        ApiError::new(
                            codes::CLIENT_CONFIG,
                            "--node-id is required with --operation node-status.",
                        )
                    })?;
                    ServiceRpcRequest::node_get_status(request_id, node_id)
                }
            }
            .map_err(|_| {
                ApiError::new(codes::CLIENT_CONFIG, "The service RPC request is invalid.")
            })?;
            let mut channel = ServiceChannelClient::open(
                &client,
                &session,
                device_id,
                controller_id,
                &proof_key,
                ServiceChannelClientOptions { stun_urls },
            )
            .await?;
            let channel_session_id = channel.session_id;
            let channel_controller_id = channel.controller_id;
            let channel_service_id = channel.service_id;
            let controller_password = prompt_hidden("Controller password: ")?;
            let login_request = ServiceRpcRequest::auth_login(
                uuid::Uuid::new_v4().to_string(),
                controller_username,
                controller_password.as_str(),
            )
            .map_err(|_| {
                ApiError::new(
                    codes::CLIENT_CONFIG,
                    "The controller login request is invalid.",
                )
            })?;
            let login_result = channel.request(&login_request).await;
            drop(login_request);
            drop(controller_password);
            let login_reply = match login_result {
                Ok(reply) => reply,
                Err(error) => {
                    let _ = channel.close().await;
                    return Err(error);
                }
            };
            if !matches!(
                login_reply,
                ServiceRpcReply::Success(ServiceRpcResponse::AuthLogin {
                    result: ozma_client::ServiceRpcAuthResult {
                        authenticated: true
                    },
                    ..
                })
            ) {
                let _ = channel.close().await;
                return Err(ApiError::new(
                    codes::CLIENT_CONNECT,
                    "Controller sign-in failed.",
                ));
            }
            let reply = channel.request(&request).await;
            let close = channel.close().await;
            let reply = reply?;
            close?;
            if json_output {
                let value = match &reply {
                    ServiceRpcReply::Success(response) => serde_json::to_value(response),
                    ServiceRpcReply::Error(response) => serde_json::to_value(response),
                }
                .map_err(|_| {
                    ApiError::new(
                        codes::CLIENT_CONNECT,
                        "Could not encode the service response.",
                    )
                })?;
                println!(
                    "{}",
                    json!({"status":"admitted","transport":"webrtc-datachannel","path":"direct","session_id":channel_session_id.to_string(),"controller_id":channel_controller_id.to_string(),"service_id":channel_service_id,"response":value})
                );
            } else {
                println!("service channel admitted: {channel_session_id}");
                println!("transport: WebRTC DataChannel (direct ICE)");
                println!("service: {channel_service_id:?}");
                println!("response: {reply:?}");
            }
            Ok(())
        }
        #[cfg(target_os = "linux")]
        ConnectAccountCommand::QuicIdentity { device_id } => {
            let session = load_connect_session(&client, &sessions).await?;
            let device_id = uuid::Uuid::parse_str(&device_id)
                .map_err(|_| ApiError::new(codes::CLIENT_CONFIG, "Device ID must be a UUID."))?;
            let registration =
                register_connect_quic_identity(&client, &session, &device_id.to_string()).await?;
            if json_output {
                print_json(&json!({
                    "status": "identity_registered",
                    "contract_version": registration.contract_version,
                    "device_id": registration.device_id,
                    "generation": registration.generation,
                    "client_certificate_fingerprint": registration.fingerprint,
                    "tunnel_authorized": false,
                }))?;
            } else {
                println!(
                    "QUIC client identity registered for device {}.",
                    registration.device_id
                );
                println!("generation: {}", registration.generation);
                println!(
                    "client certificate fingerprint: {}",
                    registration.fingerprint
                );
                println!("tunnel authorization: not granted by identity registration");
            }
            Ok(())
        }
        #[cfg(target_os = "linux")]
        ConnectAccountCommand::QuicIdentityStatus { device_id } => {
            let session = load_connect_session(&client, &sessions).await?;
            let device_id = uuid::Uuid::parse_str(&device_id)
                .map_err(|_| ApiError::new(codes::CLIENT_CONFIG, "Device ID must be a UUID."))?;
            let identity = client
                .quic_identity_status(&session, &device_id.to_string())
                .await?;
            if json_output {
                print_json(&identity)?;
            } else if let Some(fingerprint) = identity.fingerprint {
                println!(
                    "QUIC client identity registered for device {}.",
                    identity.device_id
                );
                println!("generation: {}", identity.generation);
                println!("client certificate fingerprint: {fingerprint}");
                if let Some(registered_at) = identity.registered_at {
                    println!("registered at: {registered_at}");
                }
            } else {
                println!(
                    "No QUIC client identity is registered for device {}.",
                    identity.device_id
                );
                println!("generation: {}", identity.generation);
            }
            Ok(())
        }
        #[cfg(target_os = "linux")]
        ConnectAccountCommand::RevokeQuicIdentity { device_id } => {
            let session = load_connect_session(&client, &sessions).await?;
            let device_id = uuid::Uuid::parse_str(&device_id)
                .map_err(|_| ApiError::new(codes::CLIENT_CONFIG, "Device ID must be a UUID."))?;
            client
                .revoke_quic_identity(&session, &device_id.to_string())
                .await?;
            if json_output {
                print_json(&json!({
                    "status": "identity_revoked",
                    "device_id": device_id.to_string(),
                    "tunnel_authorized": false,
                }))?;
            } else {
                println!("QUIC client identity revoked for device {device_id}.");
                println!("tunnel authorization: not issued by identity revocation");
            }
            Ok(())
        }
        #[cfg(target_os = "linux")]
        ConnectAccountCommand::Tunnel {
            device_id,
            controller_health_url,
            tunnel_transport,
            timeout,
        } => {
            let session = load_connect_session(&client, &sessions).await?;
            let mut tunnel = LinuxConnectTunnel::connect_existing_with_transport(
                client,
                &session,
                Arc::new(NativeConnectDeviceKeyStore),
                &device_id,
                &controller_health_url,
                Duration::from_secs(timeout),
                tunnel_transport.into(),
            )
            .await?;
            let status = tunnel.status().await?;
            if json_output {
                println!("{}", json!({"tunnel": status}));
            } else {
                println!("device_id: {}", status.device_id);
                println!("interface: {}", status.interface);
                println!("transport: {}", status.transport);
                println!("endpoint: {}", status.endpoint.as_deref().unwrap_or("-"));
                println!("mesh link: {}", status.mesh_link);
                println!("controller reachable: {}", status.controller_reachable);
                println!("connected: {}", status.connected);
                if let Some(fingerprint) = tunnel.quic_client_fingerprint() {
                    println!("quic client fingerprint: {fingerprint}");
                }
                println!("Press Ctrl-C to disconnect.");
            }
            if let Err(error) = tokio::signal::ctrl_c().await {
                return Err(ApiError::new(
                    codes::CLIENT_CONFIG,
                    format!("Could not wait for Ctrl-C: {error}"),
                ));
            }
            tunnel.disconnect()?;
            Ok(())
        }
        ConnectAccountCommand::Logout => {
            let session = load_connect_session(&client, &sessions).await?;
            let account_id = session.user.id.clone();
            client.logout(session).await?;
            sessions.delete(&account_id).map_err(|error| {
                error.with_remediation(
                    "Connect revoked the remote session, but the local credential remains in the OS credential store. Retry logout or remove the `io.ozmalabs.ozma-connect.session` credential for this account.",
                )
            })?;
            if json_output {
                println!("{}", json!({"status":"logged_out"}));
            } else {
                println!("Connect session revoked and removed from the OS credential store.");
            }
            Ok(())
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
async fn load_connect_session(
    client: &ConnectClient,
    sessions: &NativeConnectSessionStore,
) -> Result<ConnectSession, ApiError> {
    let session = sessions
        .load_last_for_origin(client.base_url())?
        .ok_or_else(|| {
            ApiError::new(
                codes::CLIENT_CONFIG,
                "No Connect session is stored for this service.",
            )
            .with_remediation(
                "Run `ozma-client connect-account --connect-url URL login --email EMAIL`.",
            )
        })?;
    client.session(&session).await.map_err(|error| {
        error.with_remediation(
            "The saved session is expired or revoked. Sign in again with the same Connect service URL.",
        )
    })?;
    Ok(session)
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
fn prompt_hidden(prompt: &str) -> Result<Zeroizing<String>, ApiError> {
    rpassword::prompt_password(prompt)
        .map(Zeroizing::new)
        .map_err(|_| {
            ApiError::new(
                codes::CLIENT_CONFIG,
                "Could not read a hidden secret from the terminal.",
            )
            .with_remediation("Run this command from an interactive terminal.")
        })
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
fn print_session_identity(account_id: &str, email: &str, plan: &str, json_output: bool) {
    if json_output {
        println!(
            "{}",
            json!({"account_id":account_id,"email":email,"plan":plan})
        );
    } else {
        println!("Connect session stored in the OS credential service.");
        println!("account_id: {account_id}");
        println!("email: {email}");
        println!("plan: {plan}");
    }
}

fn controller(options: &GlobalOptions) -> Result<ControllerClient, ApiError> {
    let base_url = options.controller.as_deref().ok_or_else(|| {
        ApiError::new(codes::CLIENT_CONFIG, "No controller URL configured")
            .with_remediation("Pass --controller URL or set OZMA_CONTROLLER_URL.")
    })?;
    let mut builder = ControllerClient::builder(base_url).insecure(options.insecure);
    if let Some(token) = options.controller_token.as_deref() {
        builder = builder.token(token);
    }
    builder.build()
}

async fn list(options: &GlobalOptions) -> Result<(), ApiError> {
    let client = controller(options)?;
    let list = client.list_nodes_response().await?;
    if options.json {
        print_json(&list)?;
        return Ok(());
    }

    if list.nodes.is_empty() {
        println!("No nodes are registered with the controller.");
        return Ok(());
    }
    println!(
        "{:<2}  {:<24}  {:<24}  {:<22}  {:<6}  {:<8}  CAPABILITIES",
        "", "ID", "NAME", "HOST", "PORT", "ONLINE"
    );
    for node in &list.nodes {
        let active = list.active_node_id.as_deref() == Some(node.id.as_str()) || node.active;
        println!(
            "{:<2}  {:<24}  {:<24}  {:<22}  {:<6}  {:<8}  {}",
            if active { "*" } else { "" },
            node.id,
            node.display_name(),
            node.host.as_deref().unwrap_or("-"),
            node.api_port
                .map(|port| port.to_string())
                .unwrap_or_else(|| "-".to_string()),
            if node.online { "online" } else { "offline" },
            node.capabilities.join(",")
        );
    }
    if let Some(active) = list.active_node_id {
        println!("\nActive node: {active}");
    }
    Ok(())
}

async fn activate(options: &GlobalOptions, node_id: &str) -> Result<(), ApiError> {
    let client = controller(options)?;
    let response = client.activate_node(node_id).await?;
    if options.json {
        print_json(&response)?;
    } else {
        println!(
            "Activated {}",
            response.active_node_id.as_deref().unwrap_or(node_id)
        );
    }
    Ok(())
}

async fn get(options: &GlobalOptions, node_id: &str) -> Result<(), ApiError> {
    let client = controller(options)?;
    let node = client.get_node(node_id).await?;
    if options.json {
        print_json(&node)?;
    } else {
        println!("id:            {}", node.id);
        println!("name:          {}", node.display_name());
        println!("host:          {}", node.host.as_deref().unwrap_or("-"));
        println!(
            "api_port:      {}",
            node.api_port
                .map(|port| port.to_string())
                .unwrap_or_else(|| "-".to_string())
        );
        println!("online:        {}", node.online);
        println!("active:        {}", node.active);
        println!("capabilities:  {}", node.capabilities.join(","));
        if let Some(role) = &node.role {
            println!("role:          {role}");
        }
        if let Some(machine_class) = &node.machine_class {
            println!("machine_class: {machine_class}");
        }
    }
    Ok(())
}

#[derive(Clone, Debug)]
struct ConnectArgs {
    node_id: String,
    source: Option<String>,
    camera: Option<String>,
    mic: Option<String>,
    width: u32,
    height: u32,
    fps: u32,
    audio: bool,
    save_video: Option<PathBuf>,
    save_frame: Option<PathBuf>,
    timeout: u64,
    consent: ConsentArg,
    server_name: String,
}

/// The M1 control-plane loop: controller discovery + activation, node session
/// creation (and consent), transport discovery, then the existing QUIC probe.
async fn connect(options: &GlobalOptions, args: ConnectArgs) -> Result<(), ApiError> {
    let controller = controller(options)?;
    ozma_transport::quic::prepare_session_tls_in_background();
    let node = controller
        .get_node(&args.node_id)
        .await
        .map_err(|error| step_error("look up the node in the controller", error))?;
    if !node.online {
        return Err(ApiError::new(
            codes::CLIENT_CONTROLLER,
            format!(
                "The controller reports node '{}' as offline",
                node.display_name()
            ),
        )
        .with_details(json!({ "node_id": node.id, "host": node.host }))
        .with_remediation(
            "Power on the node, confirm its registration, then retry `ozma-client list`.",
        ));
    }

    let activation = controller
        .activate_node(&node.id)
        .await
        .map_err(|error| step_error("activate the node in the controller", error))?;
    if !activation.ok && activation.active_node_id.as_deref() != Some(node.id.as_str()) {
        return Err(ApiError::new(
            codes::CLIENT_CONTROLLER,
            format!("The controller did not activate node '{}'", node.id),
        )
        .with_details(json!({ "response": activation }))
        .with_remediation("Check the controller's node registry and activation policy."));
    }

    let node_url = node_api_url(&node)?;
    let mut builder = NodeApiClient::builder(&node_url).insecure(options.insecure);
    if let Some(token) = options.controller_token.as_deref() {
        builder = builder.token(token);
    }
    let node_api = builder.build().map_err(|error| {
        step_error(
            &format!("build a client for the node API at {node_url}"),
            error,
        )
    })?;

    let spec = build_session_spec(&args);
    let (mut session, mut offer) = node_api
        .create_session(&spec)
        .await
        .map_err(|error| step_error(&format!("create a session on {node_url}"), error))?;

    if session.state == SessionState::PendingConsent {
        session = node_api
            .approve_consent(&session.id, "ozma-client")
            .await
            .map_err(|error| {
                step_error(
                    &format!("approve consent for session '{}'", session.id),
                    error,
                )
            })?;
        if session.state == SessionState::PendingConsent {
            return Err(ApiError::new(
                ozma_protocol::codes::CONSENT_REQUIRED,
                "The node still requires local consent after the approval request",
            )
            .with_details(json!({ "session_id": session.id }))
            .with_remediation(
                "Approve the session on the node's local console, or request --consent never \
                 where node policy allows it.",
            ));
        }
    }

    if session.state.is_terminal() {
        return Err(session_failure(&session, "creating the session"));
    }

    if matches!(
        session.state,
        SessionState::Created | SessionState::Offered | SessionState::Preparing
    ) {
        session = node_api.start_session(&session.id).await.map_err(|error| {
            step_error(
                &format!("start session '{}' on {node_url}", session.id),
                error,
            )
        })?;
    }

    if session.state.is_terminal() {
        return Err(session_failure(&session, "starting the session"));
    }
    if !session.state.is_active() {
        return Err(ApiError::new(
            codes::CLIENT_PROTOCOL,
            format!(
                "The node left session '{}' in state {:?} instead of starting it",
                session.id, session.state
            ),
        )
        .with_details(json!({ "session": session }))
        .with_remediation(
            "Check the node session log and whether another client holds the session.",
        ));
    }

    if offer.is_none() {
        offer = node_api
            .get_session_with_offer(&session.id)
            .await
            .map_err(|error| {
                step_error(
                    &format!("fetch the transport offer for session '{}'", session.id),
                    error,
                )
            })?
            .1;
    }
    let offer = offer.ok_or_else(|| {
        ApiError::new(
            ozma_protocol::codes::TRANSPORT_UNAVAILABLE,
            format!(
                "The node created session '{}' but returned no transport offer",
                session.id
            ),
        )
        .with_details(json!({ "session_id": session.id, "node_url": node_url }))
        .with_remediation(
            "Confirm the node has the native QUIC transport enabled by fetching \
             GET /api/v1/transport from the node.",
        )
    })?;

    let transport = node_api.transport_info().await.map_err(|error| {
        step_error(
            &format!("fetch the native transport from {node_url}"),
            error,
        )
    })?;

    let timeout = Duration::from_secs(args.timeout.max(1));
    let mut config = NativeClientConfig::new().with_server_name(args.server_name.clone());
    config.hello_timeout = timeout;
    config.handshake_timeout = timeout.min(Duration::from_secs(5));
    let started = Instant::now();

    if !options.json {
        println!("node:         {} ({})", node.display_name(), node.id);
        println!("controller:   {}", controller.base_url());
        println!("node api:     {node_url}");
        println!(
            "activated:    {}",
            activation.active_node_id.as_deref().unwrap_or(&node.id)
        );
        println!("session:      {} ({:?})", session.id, session.state);
        println!("transport:    {}", transport.endpoint());
    }

    let mut client =
        NativeSessionClient::connect_with_config(&offer, &transport.certificate_der, config)
            .await
            .map_err(|error| {
                step_error(
                    &format!(
                        "connect to the node QUIC endpoint '{}' for session '{}'",
                        transport.endpoint(),
                        offer.session_id
                    ),
                    error,
                )
            })?;

    let session_id = client
        .session()
        .map(|session| session.id.clone())
        .unwrap_or_else(|| offer.session_id.clone());
    let state = client.state();
    let permissions = client.permissions();
    let endpoint = client
        .transport_descriptor()
        .endpoint
        .clone()
        .unwrap_or_else(|| transport.endpoint().to_string());

    let capture_requested = args.camera.is_some() || args.mic.is_some();
    if capture_requested {
        let options = capture_options(&args);
        client.start_capture(options).await.map_err(|error| {
            step_error(
                &format!("start camera/microphone capture for session '{session_id}'"),
                error,
            )
        })?;
    }

    let measurement = wait_for_probe(&mut client, timeout, started, None).await;

    // Stop publishing before releasing input and closing on every path.
    let stop_capture = if capture_requested {
        client.stop_capture().await
    } else {
        Ok(())
    };
    let capture_state = client.capture_state();

    // Release before closing on every path. Input may be view-only, in which
    // case release_all is a no-op.
    let release = client.release_all().await;
    let close = client.close().await;

    let ProbeMeasurement {
        packet,
        frame,
        video_ms,
        ..
    } = measurement.map_err(|error| {
        step_error(
            &format!(
                "wait for video from session '{}' on {}",
                session_id,
                transport.endpoint()
            ),
            error,
        )
    })?;
    stop_capture?;
    release?;
    close?;

    let outputs = write_outputs(
        &frame,
        args.save_video.as_deref(),
        args.save_frame.as_deref(),
    )
    .await?;

    if options.json {
        let report = json!({
            "controller": controller.base_url(),
            "node": {
                "id": node.id,
                "name": node.display_name(),
                "host": node.host,
                "api_port": node.api_port,
            },
            "session_id": session_id,
            "state": state,
            "permissions": permissions,
            "endpoint": endpoint,
            "offer": {
                "session_id": offer.session_id,
                "expires_at": offer.expires_at,
            },
            "video": {
                "ready_ms": video_ms,
                "channel": packet.channel.raw(),
                "kind": packet.kind,
                "track_id": packet.track_id,
                "sequence": frame.sequence,
                "keyframe": frame.keyframe,
                "payload_len": frame.data.len(),
                "saved_to": outputs.video_path,
                "decoded": outputs.decoded.as_ref().map(|decoded| json!({
                    "width": decoded.width,
                    "height": decoded.height,
                    "frame_saved_to": outputs.frame_path,
                })),
            },
            "capture": capture_state,
        });
        print_json(&report)?;
    } else {
        println!("session id:   {session_id}");
        println!(
            "state:        {}",
            state
                .map(|state| format!("{state:?}"))
                .unwrap_or_else(|| "-".into())
        );
        println!(
            "permissions:  {}",
            permissions
                .iter()
                .map(|permission| permission.to_string())
                .collect::<Vec<_>>()
                .join(",")
        );
        println!("endpoint:     {endpoint}");
        println!(
            "video:        channel {} kind {:?} track {} sequence {} payload {} bytes (keyframe {})",
            packet.channel.raw(),
            packet.kind,
            packet
                .track_id
                .as_ref()
                .map(|track| track.as_str())
                .unwrap_or("-"),
            frame.sequence,
            frame.data.len(),
            frame.keyframe
        );
        println!("video ready:  {video_ms} ms");
        if let Some(path) = &outputs.video_path {
            println!("saved:        {path}");
        }
        if let Some(decoded) = &outputs.decoded {
            println!(
                "decoded:      {}x{} ({} bytes YUV)",
                decoded.width, decoded.height, decoded.yuv_len
            );
        }
        if let Some(state) = &capture_state {
            print_capture_state(state);
        }
        println!("released all held input and closed the session.");
    }
    Ok(())
}

fn node_api_url(node: &ControllerNode) -> Result<String, ApiError> {
    let host = node
        .host
        .as_deref()
        .map(str::trim)
        .filter(|host| !host.is_empty())
        .ok_or_else(|| {
            ApiError::new(
                codes::CLIENT_CONFIG,
                format!(
                    "The controller did not report a host address for node '{}'",
                    node.id
                ),
            )
            .with_remediation("Check the node's registration and refresh `ozma-client list`.")
        })?;

    let host = if host.contains("://") {
        host.to_string()
    } else if host.contains(':') && !host.starts_with('[') {
        // Bare IPv6 address: the URL parser requires brackets.
        format!("http://[{host}]")
    } else {
        format!("http://{host}")
    };
    let mut url = reqwest::Url::parse(&host).map_err(|error| {
        ApiError::new(
            codes::CLIENT_CONFIG,
            format!("The controller returned an invalid node address '{host}': {error}"),
        )
        .with_remediation("Check the node's host and API port in the controller.")
    })?;
    if let Some(port) = node.api_port {
        url.set_port(Some(port)).map_err(|_| {
            ApiError::new(
                codes::CLIENT_CONFIG,
                format!(
                    "The controller returned an invalid API port for node '{}'",
                    node.id
                ),
            )
        })?;
    } else if url.port().is_none() {
        return Err(ApiError::new(
            codes::CLIENT_CONFIG,
            format!(
                "The controller did not report an API port for node '{}'",
                node.id
            ),
        )
        .with_remediation("Confirm the node advertises its HTTP API in mDNS/registration."));
    }
    Ok(url.to_string().trim_end_matches('/').to_string())
}

/// Map CLI capture flags onto runtime options. A bare flag produces an empty
/// string, which means "default source" for both camera and microphone.
fn capture_options(args: &ConnectArgs) -> ClientCaptureOptions {
    ClientCaptureOptions {
        camera: args.camera.as_ref().map(|source| {
            if source.is_empty() {
                "default".to_owned()
            } else {
                source.clone()
            }
        }),
        mic: args.mic.as_ref().map(|source| {
            if source.is_empty() {
                "default".to_owned()
            } else {
                source.clone()
            }
        }),
        width: args.width,
        height: args.height,
        fps: args.fps,
        bitrate_kbps: 4_000,
    }
}

fn print_capture_state(state: &ClientCaptureState) {
    println!(
        "capture:      video {} ({} frames, {} bytes, {} dropped), mic {} ({} packets, {} bytes), errors {}",
        state.video_codec.as_deref().unwrap_or("off"),
        state.frames_sent,
        state.bytes_sent,
        state.dropped,
        if state.audio { "on" } else { "off" },
        state.mic_packets,
        state.mic_bytes,
        state.errors
    );
    if let (Some(width), Some(height)) = (state.width, state.height) {
        println!("capture size: {width}x{height}");
    }
}

fn build_session_spec(args: &ConnectArgs) -> SessionSpec {
    let mode = DisplayMode::new(args.width, args.height, args.fps);
    let track = TrackSpec {
        track_id: TrackId::new("video0"),
        kind: TrackKind::Capture,
        source_id: args.source.clone(),
        display: None,
        format: None,
        mode: Some(mode),
        hdr: false,
    };
    SessionSpec {
        client_id: ClientId::new("ozma-client"),
        principal: "ozma-client".to_string(),
        tracks: vec![track],
        audio: AudioSpec {
            enabled: args.audio,
            mic: args.mic.is_some(),
            ..Default::default()
        },
        input: InputSpec {
            keyboard: true,
            pointer: PointerMode::Absolute,
            owner_only: true,
            ..Default::default()
        },
        privacy: PrivacyPolicy {
            local_display: LocalDisplayAction::Unchanged,
            consent: args.consent.into(),
            indicate: true,
            disconnect_on_local_unlock: false,
        },
        transport: TransportPreference::Quic,
        quality: None,
        ttl_seconds: 300,
    }
}

fn session_failure(session: &Session, phase: &str) -> ApiError {
    if let Some(error) = &session.error {
        return error.clone();
    }
    ApiError::new(
        codes::CLIENT_PROTOCOL,
        format!(
            "The node rejected session '{}' while {phase} (state {:?})",
            session.id, session.state
        ),
    )
    .with_details(json!({ "session": session }))
    .with_remediation(
        "Check the node log and session policy; the controller did not grant the request.",
    )
}

fn step_error(context: &str, error: ApiError) -> ApiError {
    let mut error = error;
    if error.remediation.is_none() {
        error.remediation = Some(format!(
            "Check that the controller/node is reachable and that --controller-token is valid, \
             then retry after: {context}."
        ));
    }
    error
}

struct DecodedSummary {
    width: u32,
    height: u32,
    yuv_len: usize,
}

struct SavedOutputs {
    video_path: Option<String>,
    frame_path: Option<String>,
    decoded: Option<DecodedSummary>,
}

/// Write the first video payload and, when requested, one decoded PPM frame.
/// This is the only place the CLI decodes anything; live video is never
/// presented or decoded by `connect`/`probe`.
async fn write_outputs(
    frame: &VideoFrame,
    save_video: Option<&Path>,
    save_frame: Option<&Path>,
) -> Result<SavedOutputs, ApiError> {
    let decoded = if let Some(path) = save_frame {
        let mut decoder = ozma_decode::H264Decoder::new().map_err(|error| {
            ApiError::new(
                codes::CLIENT_PROTOCOL,
                format!("could not start the H.264 decoder: {error}"),
            )
        })?;
        let meta = ozma_decode::DecodeMeta::new(0, frame.sequence, frame.keyframe);
        let mut decoded = ozma_decode::VideoDecoder::decode(&mut decoder, &frame.data, meta)
            .await
            .map_err(|error| {
                ApiError::new(
                    codes::CLIENT_PROTOCOL,
                    format!("could not decode the first video frame: {error}"),
                )
            })?;
        if decoded.is_none() {
            // Some hardware encoders emit a picture the decoder holds until
            // flush (for example a High-profile first frame).
            decoded = decoder
                .flush()
                .await
                .map_err(|error| {
                    ApiError::new(
                        codes::CLIENT_PROTOCOL,
                        format!("could not flush the first video frame: {error}"),
                    )
                })?
                .into_iter()
                .next();
        }
        let decoded = decoded.ok_or_else(|| {
            ApiError::new(
                codes::CLIENT_PROTOCOL,
                "the decoder did not produce a picture for the first access unit",
            )
        })?;
        decoded.write_ppm(path).map_err(|error| {
            ApiError::new(
                codes::CLIENT_CONFIG,
                format!("Could not write '{}': {error}", path.display()),
            )
        })?;
        Some(DecodedSummary {
            width: decoded.width,
            height: decoded.height,
            yuv_len: decoded.yuv_len(),
        })
    } else {
        None
    };

    if let Some(path) = save_video {
        std::fs::write(path, &frame.data).map_err(|error| {
            ApiError::new(
                codes::CLIENT_CONFIG,
                format!("Could not write '{}': {error}", path.display()),
            )
        })?;
    }

    Ok(SavedOutputs {
        video_path: save_video.map(|path| path.display().to_string()),
        frame_path: save_frame.map(|path| path.display().to_string()),
        decoded,
    })
}

#[allow(clippy::too_many_arguments)]
async fn probe(
    options: &GlobalOptions,
    offer_input: &str,
    cert_path: Option<PathBuf>,
    node_url: Option<String>,
    token: Option<String>,
    server_name: String,
    timeout_secs: u64,
    save_video: Option<PathBuf>,
    save_frame: Option<PathBuf>,
    scene_revision: Option<u64>,
    input_latency: bool,
) -> Result<(), ApiError> {
    let mut offer = load_offer(offer_input)?;
    if let Some(token) = token {
        offer.token = token;
    }

    // --cert is the explicit override. Otherwise the node API supplies the
    // base64 DER certificate from GET /api/v1/transport.
    let certificate_der = match cert_path {
        Some(path) => load_certificate(&path)?,
        None => {
            let node_url = node_url.as_deref().ok_or_else(|| {
                ApiError::new(
                    codes::CLIENT_CERTIFICATE,
                    "No node certificate was supplied",
                )
                .with_remediation(
                    "Pass --cert FILE, or pass --node URL so the client can fetch \
                     /api/v1/transport and decode the DER certificate.",
                )
            })?;
            ozma_transport::quic::prepare_session_tls_in_background();
            let fetched = fetch_transport_info(
                node_url,
                options.controller_token.as_deref(),
                options.insecure,
            )
            .await?;
            fetched.certificate_der
        }
    };

    let timeout = Duration::from_secs(timeout_secs.max(1));
    let mut config = NativeClientConfig::new().with_server_name(server_name);
    config.hello_timeout = timeout;
    config.handshake_timeout = timeout.min(Duration::from_secs(5));
    config.scene_cache_bytes = scene_revision.map(|_| 4 * 1024 * 1024);
    let started = Instant::now();

    let mut client =
        NativeSessionClient::connect_with_config(&offer, &certificate_der, config).await?;

    let session_id = client
        .session()
        .map(|session| session.id.clone())
        .unwrap_or_else(|| offer.session_id.clone());
    let state = client.state();
    let permissions = client.permissions();
    let endpoint = client
        .transport_descriptor()
        .endpoint
        .clone()
        .unwrap_or_else(|| "-".to_string());

    if !options.json {
        println!("session:      {session_id}");
        println!(
            "state:        {}",
            state
                .map(|state| format!("{state:?}"))
                .unwrap_or_else(|| "-".into())
        );
        println!(
            "permissions:  {}",
            permissions
                .iter()
                .map(|permission| permission.to_string())
                .collect::<Vec<_>>()
                .join(",")
        );
        println!("endpoint:     {endpoint}");
    }

    if input_latency {
        // Wait for one live frame first so the probe starts from a warm media
        // path rather than racing session startup. Then send a harmless
        // ReleaseAll through the latency path. This measures client send to
        // client-visible encoded frame, not decode/scanout/display latency.
        let readiness = wait_for_probe(&mut client, timeout, started, scene_revision).await;
        let measurement = match readiness {
            Ok(_) => {
                client
                    .measure_input_latency(&InputEvent::ReleaseAll, timeout)
                    .await
            }
            Err(error) => Err(error),
        };

        // Release before closing on every path. Input may be view-only, in
        // which case release_all is a no-op.
        let release = client.release_all().await;
        let close = client.close().await;
        let report = measurement?;
        release?;
        close?;

        if options.json {
            print_json(&json!({
                "session_id": session_id,
                "state": state,
                "permissions": permissions,
                "endpoint": endpoint,
                "input_latency": report,
            }))?;
        } else {
            println!("ack RTT:      {:.3} ms", report.ack_rtt_ms);
            println!(
                "input->frame: {:.3} ms (encoded frame, not display scanout)",
                report.input_to_frame_ms
            );
            match report.server_to_frame_ms {
                Some(ms) => println!("server->frame:{ms:.3} ms"),
                None => println!("server->frame: unavailable (client/server clocks are skewed)"),
            }
            println!(
                "frame:        sequence {} (latest at ack {})",
                report.frame_sequence, report.latest_frame_sequence
            );
            println!("accepted:     {}", report.event_accepted);
            println!(
                "note:         send -> client-visible encoded frame; decode, presentation, \
                 scanout, and panel latency are not included."
            );
        }
        return Ok(());
    }

    let measurements = wait_for_probe(&mut client, timeout, started, scene_revision).await;

    // Release before closing on every path. Input may be view-only, in which
    // case release_all is a no-op.
    let release = client.release_all().await;
    let close = client.close().await;

    let ProbeMeasurement {
        packet,
        frame,
        video_ms,
        scene,
    } = measurements?;
    release?;
    close?;

    let decoded = if let Some(path) = save_frame.as_deref() {
        let mut decoder = ozma_decode::H264Decoder::new().map_err(|error| {
            ApiError::new(
                codes::CLIENT_PROTOCOL,
                format!("could not start the H.264 decoder: {error}"),
            )
        })?;
        let meta = ozma_decode::DecodeMeta::new(0, frame.sequence, frame.keyframe);
        let mut decoded = ozma_decode::VideoDecoder::decode(&mut decoder, &frame.data, meta)
            .await
            .map_err(|error| {
                ApiError::new(
                    codes::CLIENT_PROTOCOL,
                    format!("could not decode the first video frame: {error}"),
                )
            })?;
        if decoded.is_none() {
            // Some hardware encoders emit a picture the decoder holds until
            // flush (for example a High-profile first frame).
            decoded = decoder
                .flush()
                .await
                .map_err(|error| {
                    ApiError::new(
                        codes::CLIENT_PROTOCOL,
                        format!("could not flush the first video frame: {error}"),
                    )
                })?
                .into_iter()
                .next();
        }
        let decoded = decoded.ok_or_else(|| {
            ApiError::new(
                codes::CLIENT_PROTOCOL,
                "the decoder did not produce a picture for the first access unit",
            )
        })?;
        decoded.write_ppm(path).map_err(|error| {
            ApiError::new(
                codes::CLIENT_CONFIG,
                format!("Could not write '{}': {error}", path.display()),
            )
        })?;
        Some(decoded)
    } else {
        None
    };

    if let Some(path) = save_video.as_deref() {
        std::fs::write(path, &frame.data).map_err(|error| {
            ApiError::new(
                codes::CLIENT_CONFIG,
                format!("Could not write '{}': {error}", path.display()),
            )
        })?;
    }

    if options.json {
        let report = json!({
            "session_id": session_id,
            "state": state,
            "permissions": permissions,
            "endpoint": endpoint,
            "scene": scene.map(|(revision, ready_ms)| json!({ "revision": revision, "ready_ms": ready_ms })),
            "video": {
                "ready_ms": video_ms,
                "channel": packet.channel.raw(),
                "kind": packet.kind,
                "track_id": packet.track_id,
                "sequence": frame.sequence,
                "keyframe": frame.keyframe,
                "payload_len": frame.data.len(),
                "saved_to": save_video.map(|path| path.display().to_string()),
                "decoded": decoded.as_ref().map(|frame| json!({
                    "width": frame.width,
                    "height": frame.height,
                    "frame_saved_to": save_frame.map(|path| path.display().to_string()),
                })),
            }
        });
        print_json(&report)?;
    } else {
        println!(
            "video:        channel {} kind {:?} track {} sequence {} payload {} bytes (keyframe {})",
            packet.channel.raw(),
            packet.kind,
            packet
                .track_id
                .as_ref()
                .map(|track| track.as_str())
                .unwrap_or("-"),
            frame.sequence,
            frame.data.len(),
            frame.keyframe
        );
        println!("video ready:  {video_ms} ms");
        if let Some((revision, ready_ms)) = scene {
            println!("scene ready:  revision {revision} after {ready_ms} ms");
        }
        if let Some(path) = save_video {
            println!("saved:        {}", path.display());
        }
        if let Some(frame) = &decoded {
            println!(
                "decoded:      {}x{} ({} bytes YUV)",
                frame.width,
                frame.height,
                frame.yuv_len()
            );
        }
        println!("released all held input and closed the session.");
    }
    Ok(())
}

struct ProbeMeasurement {
    packet: ozma_client::MediaPacket,
    frame: VideoFrame,
    video_ms: u128,
    scene: Option<(u64, u128)>,
}

async fn wait_for_probe(
    client: &mut NativeSessionClient,
    timeout: Duration,
    started: Instant,
    target_revision: Option<u64>,
) -> Result<ProbeMeasurement, ApiError> {
    if target_revision.is_some() && client.scene().is_none() {
        return Err(ApiError::new(
            codes::CLIENT_PROTOCOL,
            "The node did not negotiate the requested scene profile",
        ));
    }

    let mut assembler = VideoAssembler::default();
    let mut video = None;
    let mut scene = None;
    tokio::time::timeout(timeout, async {
        loop {
            match client.recv_event().await? {
                ClientEvent::Media(packet) if packet.kind == ChannelKind::Video && video.is_none() => {
                    let frame = assembler.push_or_complete(&packet.payload).map_err(|error| {
                        ApiError::new(codes::CLIENT_PROTOCOL, format!("invalid video fragment: {error}"))
                    })?;
                    if let Some(frame) = frame {
                        video = Some((packet, frame, started.elapsed().as_millis()));
                    }
                }
                ClientEvent::ScenePresented { revision }
                    if scene.is_none() && target_revision.is_some_and(|target| revision >= target) =>
                {
                    scene = Some((revision, started.elapsed().as_millis()));
                }
                ClientEvent::Error { error } => return Err(error),
                ClientEvent::Closed { reason } => {
                    return Err(ApiError::new(
                        codes::CLIENT_DISCONNECTED,
                        format!("The session closed before the requested video and scene arrived ({})", reason.as_str()),
                    ).retryable());
                }
                ClientEvent::Bye { reason } => {
                    return Err(ApiError::new(
                        codes::CLIENT_DISCONNECTED,
                        format!("The node ended the session before the requested video and scene arrived ({reason:?})"),
                    ));
                }
                _ => {}
            }
            if target_revision.is_none() || scene.is_some() {
                if let Some((packet, frame, video_ms)) = video {
                    return Ok(ProbeMeasurement { packet, frame, video_ms, scene });
                }
            }
        }
    })
    .await
    .map_err(|_| {
        ApiError::new(
            codes::CLIENT_TIMEOUT,
            format!("Timed out waiting for the requested video and scene after {} ms", timeout.as_millis()),
        )
        .with_remediation("Check that the session is streaming and the node can supply the requested scene revision.")
        .retryable()
    })?
}

fn load_offer(input: &str) -> Result<SessionOffer, ApiError> {
    let trimmed = input.trim();
    let text = if trimmed.starts_with('{') {
        trimmed.to_string()
    } else {
        let file = std::fs::File::open(input).map_err(|error| {
            ApiError::new(
                codes::CLIENT_CONFIG,
                format!("Could not read the session offer '{input}': {error}"),
            )
        })?;
        read_bounded_text(file, input)?
    };
    serde_json::from_str(&text).map_err(|error| {
        ApiError::new(
            codes::CLIENT_CONFIG,
            format!("The session offer is not valid JSON: {error}"),
        )
    })
}

const MAX_SESSION_OFFER_BYTES: u64 = 1024 * 1024;

fn read_bounded_text(reader: impl Read, source: &str) -> Result<String, ApiError> {
    let mut bytes = Vec::with_capacity(MAX_SESSION_OFFER_BYTES as usize);
    reader
        .take(MAX_SESSION_OFFER_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            ApiError::new(
                codes::CLIENT_CONFIG,
                format!("Could not read the session offer '{source}': {error}"),
            )
        })?;
    if bytes.len() as u64 > MAX_SESSION_OFFER_BYTES {
        return Err(ApiError::new(
            codes::CLIENT_CONFIG,
            format!(
                "The session offer '{source}' exceeds the {MAX_SESSION_OFFER_BYTES}-byte limit"
            ),
        ));
    }
    String::from_utf8(bytes).map_err(|error| {
        ApiError::new(
            codes::CLIENT_CONFIG,
            format!("The session offer '{source}' is not valid UTF-8: {error}"),
        )
    })
}

fn print_json(value: &impl serde::Serialize) -> Result<(), ApiError> {
    let text = serde_json::to_string_pretty(value).map_err(|error| {
        ApiError::new(
            codes::CLIENT_CONFIG,
            format!("Could not encode JSON output: {error}"),
        )
    })?;
    println!("{text}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn session_offer_file_read_is_bounded() {
        let body = vec![b'x'; MAX_SESSION_OFFER_BYTES as usize + 1];
        let error = read_bounded_text(Cursor::new(body), "offer.json").unwrap_err();
        assert_eq!(error.code, codes::CLIENT_CONFIG);
        assert!(error.message.contains("exceeds"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn quic_identity_command_is_separate_from_the_privileged_tunnel_command() {
        let cli = Cli::try_parse_from([
            "ozma-client",
            "connect-account",
            "--connect-url",
            "https://connect.example.test",
            "quic-identity",
            "--device-id",
            "00000000-0000-4000-8000-000000000001",
        ])
        .expect("parse non-tunnel QUIC identity command");
        assert!(matches!(
            cli.command,
            Command::ConnectAccount {
                command: ConnectAccountCommand::QuicIdentity { .. },
                ..
            }
        ));

        let status = Cli::try_parse_from([
            "ozma-client",
            "connect-account",
            "--connect-url",
            "https://connect.example.test",
            "quic-identity-status",
            "--device-id",
            "00000000-0000-4000-8000-000000000001",
        ])
        .expect("parse identity status command");
        assert!(matches!(
            status.command,
            Command::ConnectAccount {
                command: ConnectAccountCommand::QuicIdentityStatus { .. },
                ..
            }
        ));

        let revoke = Cli::try_parse_from([
            "ozma-client",
            "connect-account",
            "--connect-url",
            "https://connect.example.test",
            "revoke-quic-identity",
            "--device-id",
            "00000000-0000-4000-8000-000000000001",
        ])
        .expect("parse identity revocation command");
        assert!(matches!(
            revoke.command,
            Command::ConnectAccount {
                command: ConnectAccountCommand::RevokeQuicIdentity { .. },
                ..
            }
        ));
    }
}
