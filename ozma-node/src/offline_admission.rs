// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Explicit admission routes for a dedicated mesh-interface listener.

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::{ConnectInfo, Path, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use ozma_api::{error::ApiFailure, NodeBackend};
use ozma_protocol::{
    codes, ApiError, EndReason, NodeId, Session, SessionId, SessionOffer, SessionSpec,
};
use serde::{Deserialize, Serialize};

use crate::backend::SessionBackend;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    pub grant_file: PathBuf,
    pub listen: SocketAddr,
    pub quic_port: u16,
    pub interface: String,
    pub peers: BTreeMap<IpAddr, NodeId>,
}

impl Config {
    pub(crate) fn from_env() -> anyhow::Result<Option<Self>> {
        let Some(path) = std::env::var_os("OZMA_OFFLINE_ADMISSION_CONFIG") else {
            return Ok(None);
        };
        let config: Self = serde_json::from_reader(std::fs::File::open(path)?)?;
        let identities: std::collections::BTreeSet<_> = config.peers.values().collect();
        anyhow::ensure!(
            config.listen.is_ipv4() && config.listen.port() != 0 && config.quic_port != 0,
            "offline admission requires an IPv4 mesh address and fixed TCP and QUIC ports"
        );
        anyhow::ensure!(
            !identities.is_empty()
                && identities.len() == config.peers.len()
                && config.peers.iter().all(|(ip, id)| ip.is_ipv4()
                    && !ip.is_unspecified()
                    && !ip.is_loopback()
                    && !id.is_empty()),
            "offline admission requires a unique mesh IPv4 address for each peer identity"
        );
        Ok(Some(config))
    }

    pub(crate) async fn verify_mesh(
        &self,
        service: Option<&crate::mesh_service::MeshService>,
    ) -> anyhow::Result<()> {
        let service =
            service.ok_or_else(|| anyhow::anyhow!("offline admission requires a running mesh"))?;
        let status = service.status().await;
        let address = self.listen.ip();
        let matches_interface = status.dataplane.as_ref().is_some_and(|dataplane| {
            dataplane.up && dataplane.interface.as_deref() == Some(self.interface.as_str())
        }) || status
            .kernel
            .as_ref()
            .is_some_and(|kernel| kernel.up && kernel.interface == self.interface);
        anyhow::ensure!(
            status.available
                && matches_interface
                && status.identity.is_some_and(
                    |identity| identity.mesh_ip.parse::<IpAddr>().ok() == Some(address)
                ),
            "offline admission address and interface must belong to the running mesh"
        );
        anyhow::ensure!(
            status.discovery.is_none(),
            "offline admission requires static mesh peers with discovery disabled"
        );
        let peers = status.peers.unwrap_or_default();
        for (ip, id) in &self.peers {
            anyhow::ensure!(
                peers
                    .iter()
                    .any(|peer| peer.origin == ozma_mesh::PeerOrigin::Static
                        && peer.id == id.as_str()
                        && peer.mesh_ip.parse::<IpAddr>().ok() == Some(*ip)),
                "offline admission peer {id} at {ip} is not a static mesh peer"
            );
        }
        Ok(())
    }
}

/// Bind before serving any scoped routes. Reject wildcard and loopback
/// addresses and fail closed where interface binding isn't available.
#[cfg(target_os = "linux")]
pub fn bind_mesh_listener(
    address: SocketAddr,
    interface: &str,
) -> std::io::Result<tokio::net::TcpListener> {
    if address.ip().is_unspecified() || address.ip().is_loopback() || interface.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "offline admission needs a mesh address and interface",
        ));
    }
    let socket = if address.is_ipv4() {
        tokio::net::TcpSocket::new_v4()?
    } else {
        tokio::net::TcpSocket::new_v6()?
    };
    socket.bind_device(Some(interface.as_bytes()))?;
    socket.bind(address)?;
    socket.listen(128)
}

#[cfg(not(target_os = "linux"))]
pub fn bind_mesh_listener(_: SocketAddr, _: &str) -> std::io::Result<tokio::net::TcpListener> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "offline mesh admission requires Linux interface binding",
    ))
}

#[derive(Clone)]
struct OfflineApi {
    backend: Arc<SessionBackend>,
    peers: Arc<BTreeMap<IpAddr, NodeId>>,
}

#[derive(Serialize)]
struct Admission {
    session: Session,
    #[serde(skip_serializing_if = "Option::is_none")]
    offer: Option<SessionOffer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    transport: Option<ozma_protocol::transport::TransportInfo>,
}

/// Mount only on the configured authenticated mesh interface. The address
/// mapping must come from the target's local peer configuration.
pub fn router(backend: Arc<SessionBackend>, peers: BTreeMap<IpAddr, NodeId>) -> Router {
    Router::new()
        .route("/api/v1/sessions", post(create))
        .route("/api/v1/sessions/:id", get(inspect))
        .route("/api/v1/sessions/:id/start", post(start))
        .route("/api/v1/sessions/:id/resume", post(resume))
        .route("/api/v1/sessions/:id/stop", post(stop))
        .route("/api/v1/required-pair/revoke", post(revoke_pair))
        .with_state(OfflineApi {
            backend,
            peers: Arc::new(peers),
        })
}

/// Administrative revocation stays on the existing local-only consent boundary.
pub fn revoke_router(backend: Arc<SessionBackend>) -> Router {
    Router::new()
        .route("/api/v1/local/offline-grants/:id/revoke", post(revoke))
        .route(
            "/api/v1/local/offline-sessions/:from/handoff/:to",
            post(handoff),
        )
        .with_state(backend)
}

async fn handoff(
    State(backend): State<Arc<SessionBackend>>,
    Path((from, to)): Path<(String, String)>,
    request: Request,
) -> Result<StatusCode, ApiFailure> {
    ozma_api::router::ensure_local_request(&request)?;
    backend.transfer_offline_focus(&SessionId::new(from), &SessionId::new(to))?;
    Ok(StatusCode::NO_CONTENT)
}

fn credentials<'a>(
    api: &'a OfflineApi,
    headers: &'a HeaderMap,
    ip: IpAddr,
) -> Result<(&'a str, &'a str, &'a NodeId), ApiFailure> {
    let unauthorized = || {
        ApiFailure(ApiError::new(
            codes::UNAUTHORIZED,
            "Unknown offline peer credential",
        ))
    };
    let peer = api.peers.get(&ip).ok_or_else(unauthorized)?;
    let (id, secret) = headers
        .get(header::AUTHORIZATION)
        .and_then(|header| header.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .and_then(|value| value.split_once('.'))
        .ok_or_else(unauthorized)?;
    Ok((id, secret, peer))
}

fn partner(headers: &HeaderMap) -> Result<Option<(&str, &str)>, ApiFailure> {
    let mut values = headers.get_all("x-ozma-required-grant").iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    let invalid = || ApiFailure(ApiError::invalid("Invalid required grant header"));
    if values.next().is_some() {
        return Err(invalid());
    }
    value
        .to_str()
        .ok()
        .and_then(|v| v.split_once('.'))
        .map(Some)
        .ok_or_else(invalid)
}

#[derive(Serialize)]
struct RevocationReceipt {
    state: &'static str,
    target: NodeId,
    grants: [String; 2],
    sessions_terminal: bool,
}

async fn revoke_pair(
    State(api): State<OfflineApi>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
) -> Result<Json<RevocationReceipt>, ApiFailure> {
    let (parts, body) = request.into_parts();
    axum::body::to_bytes(body, 0)
        .await
        .map_err(|_| ApiError::invalid("Pair revocation requires an empty body"))?;
    tokio::task::spawn_blocking(move || {
        let headers = &parts.headers;
        if headers.get_all(header::AUTHORIZATION).iter().count() > 1 {
            return Err(ApiError::invalid("Duplicate authorization header").into());
        }
        let (id, secret, node) = credentials(&api, headers, peer.ip())?;
        let second = partner(headers)?
            .ok_or_else(|| ApiError::new(codes::UNAUTHORIZED, "Both grants required"))?;
        let target = api
            .backend
            .revoke_required_pair([(id, secret), second], node)?;
        Ok(Json(RevocationReceipt {
            state: "revoked",
            target,
            grants: [id.to_owned(), second.0.to_owned()],
            sessions_terminal: true,
        }))
    })
    .await
    .map_err(|_| ApiError::internal("Pair revocation task failed"))?
}

async fn create(
    State(api): State<OfflineApi>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(spec): Json<SessionSpec>,
) -> Result<(StatusCode, Json<Admission>), ApiFailure> {
    let (id, secret, node) = credentials(&api, &headers, peer.ip())?;
    let session = api.backend.create_offline_session(
        id,
        secret,
        node,
        partner(&headers)?,
        peer.ip(),
        spec,
    )?;
    Ok((
        StatusCode::CREATED,
        Json(Admission {
            session,
            offer: None,
            transport: None,
        }),
    ))
}

fn session_operation(
    api: &OfflineApi,
    peer: SocketAddr,
    headers: &HeaderMap,
    id: String,
    operation: impl FnOnce(Session) -> Result<Session, ApiError>,
) -> Result<Json<Admission>, ApiFailure> {
    let credential = credentials(api, headers, peer.ip())?;
    let (session, offer) = api.backend.with_offline_session(
        credential,
        partner(headers)?,
        &SessionId::new(id),
        operation,
    )?;
    let transport = offer
        .as_ref()
        .and_then(|_| api.backend.offline_transport_info());
    Ok(Json(Admission {
        session,
        offer,
        transport,
    }))
}

async fn inspect(
    State(api): State<OfflineApi>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Admission>, ApiFailure> {
    session_operation(&api, peer, &headers, id, Ok)
}

async fn start(
    State(api): State<OfflineApi>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Admission>, ApiFailure> {
    session_operation(&api, peer, &headers, id, |session| {
        api.backend.start_session(&session.id)
    })
}

#[derive(Deserialize)]
struct Resume {
    client_id: ozma_protocol::ClientId,
}

async fn resume(
    State(api): State<OfflineApi>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(request): Json<Resume>,
) -> Result<Json<Admission>, ApiFailure> {
    session_operation(&api, peer, &headers, id, |session| {
        if session.spec.client_id != request.client_id {
            return Err(ApiError::new(
                codes::FORBIDDEN,
                "Offline session belongs to another client",
            ));
        }
        api.backend.resume_session(&session.id, &request.client_id)
    })
}

async fn stop(
    State(api): State<OfflineApi>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Admission>, ApiFailure> {
    session_operation(&api, peer, &headers, id, |session| {
        api.backend
            .stop_session(&session.id, EndReason::AdminTerminated)
    })
}

async fn revoke(
    State(backend): State<Arc<SessionBackend>>,
    Path(id): Path<String>,
    request: Request,
) -> Result<StatusCode, ApiFailure> {
    ozma_api::router::ensure_local_request(&request)?;
    let revoked = tokio::task::spawn_blocking(move || backend.revoke_offline_grant(&id))
        .await
        .map_err(|error| ApiError::internal(error.to_string()))??;
    if !revoked {
        return Err(ApiError::new(codes::NOT_FOUND, "Unknown offline peer grant").into());
    }
    Ok(StatusCode::NO_CONTENT)
}
