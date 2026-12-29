// SPDX-License-Identifier: AGPL-3.0-only
//! Disposable loopback SFU for ozma-video/endpoint/conference.py.
//! Each WebSocket message carries one opaque browser transport fragment.
#[path = "ov_sfu/motion.rs"]
mod motion;
#[path = "ov_sfu/regional.rs"]
mod regional;

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Path, Query, State,
    },
    http::StatusCode,
    response::Response,
    routing::get,
    Router,
};
use ozma_api::NodeBackend;
use ozma_auth::{ConsentPolicy, MachineClass, TokenIssuer, TokenVerifier};
use ozma_node::backend::SessionBackend;
use ozma_protocol::{
    ClientId, EndReason, NodeCapabilities, NodeId, Permission, SessionId, SessionSpec, TrackId,
    TrackKind, TrackSpec,
};
use rand::{rngs::OsRng, RngCore};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::HashMap,
    io::Write,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::TcpListener,
    sync::{broadcast, Mutex},
};
use tokio_util::sync::CancellationToken;

const MAX_FRAGMENT: usize = 1115;
const QUEUE_DEPTH: usize = 256;

const TTL_SECONDS: u64 = 600;
const NODE: &str = "ov-sfu";

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock")
        .as_secs()
}

#[derive(Clone)]
struct Link {
    backend: Arc<SessionBackend>,
    session: SessionId,
    client: ClientId,
    active: Arc<Mutex<()>>,
    revoked: CancellationToken,
}

impl Link {
    fn live(&self) -> bool {
        self.backend
            .manager()
            .allows_video(&self.session, &self.client)
    }

    async fn revoke(&self) -> anyhow::Result<()> {
        if !self.revoked.is_cancelled() {
            self.backend
                .stop_session(&self.session, EndReason::AdminTerminated)?;
        }
        self.revoked.cancel();
        // Wait for the socket and any pending write to be dropped before ACK.
        drop(self.active.lock().await);
        Ok(())
    }
}

struct Room {
    desktop: Link,
    mirror: Link,
    shared_desktop: regional::Desktop,
    camera: Link,
    motion: motion::Worker,
    motion_gallery: Link,
    motion_red: Link,
    verifier: TokenVerifier,
    red: broadcast::Sender<Vec<u8>>,
    blue: broadcast::Sender<Vec<u8>>,
    red_publish: Link,
    blue_publish: Link,
    red_to_gallery: Link,
    blue_to_red: Link,
    blue_to_gallery: Link,
}

impl Room {
    fn new() -> anyhow::Result<(Self, HashMap<&'static str, String>)> {
        let backend = Arc::new(SessionBackend::new(
            NodeCapabilities::fake(NODE),
            ConsentPolicy::for_machine(MachineClass::Server),
        ));
        let mut secret = [0; 32];
        OsRng.fill_bytes(&mut secret);
        let issuer = TokenIssuer::new(secret);
        let mut tokens = HashMap::new();
        let issued = now();
        // A role opens multiple sockets using one opaque query value. Bundle
        // independent signed session grants; each socket checks its own grant.
        let mut grant = |who: &'static str, source: &str| -> anyhow::Result<Link> {
            let client = ClientId::new(who);
            let spec = SessionSpec {
                client_id: client.clone(),
                principal: who.into(),
                tracks: vec![TrackSpec {
                    track_id: TrackId::new("video0"),
                    kind: TrackKind::Capture,
                    source_id: Some(source.into()),
                    display: None,
                    format: None,
                    mode: None,
                    hdr: false,
                }],
                audio: Default::default(),
                input: Default::default(),
                privacy: Default::default(),
                transport: Default::default(),
                quality: None,
                ttl_seconds: TTL_SECONDS,
            };
            let session =
                backend
                    .manager()
                    .create(spec, [Permission::View].into_iter().collect(), issued)?;
            let session = backend.start_session(&session.id)?;
            let (token, _) = issuer.issue_new(
                session.id.clone(),
                client.clone(),
                Some(NodeId::new(NODE)),
                session.permissions,
                TTL_SECONDS,
                issued,
            )?;
            let bundle: &mut String = tokens.entry(who).or_default();
            if !bundle.is_empty() {
                bundle.push('~');
            }
            bundle.push_str(&token);
            Ok(Link {
                backend: backend.clone(),
                session: session.id,
                client,
                active: Default::default(),
                revoked: Default::default(),
            })
        };
        let room = Self {
            desktop: grant("studio", "desktop")?,
            mirror: grant("mirror", "desktop")?,
            shared_desktop: Default::default(),
            camera: grant("studio", "camera")?,
            motion: motion::Worker::new(),
            verifier: TokenVerifier::new(secret),
            red: broadcast::channel(QUEUE_DEPTH).0,
            blue: broadcast::channel(QUEUE_DEPTH).0,
            red_publish: grant("red", "red")?,
            blue_publish: grant("blue", "blue")?,
            red_to_gallery: grant("gallery", "red")?,
            blue_to_red: grant("red", "blue")?,
            blue_to_gallery: grant("gallery", "blue")?,
            motion_gallery: grant("gallery", "motion")?,
            motion_red: grant("red", "motion")?,
        };
        Ok((room, tokens))
    }

    fn authorized(&self, link: &Link, bundle: &str) -> bool {
        let node = NodeId::new(NODE);
        let time = now();
        link.live()
            && bundle.split('~').take(3).any(|token| {
                self.verifier
                    .verify_for_node(token, time, &node)
                    .is_ok_and(|claims| {
                        claims
                            .ensure_session_binding(&link.session, &link.client)
                            .is_ok()
                            && claims.permissions.contains(Permission::View)
                    })
            })
    }
}

#[derive(Deserialize)]
struct Access {
    token: String,
}

async fn connect(
    State(room): State<Arc<Room>>,
    Path((who, source)): Path<(String, String)>,
    Query(access): Query<Access>,
    ws: WebSocketUpgrade,
) -> Result<Response, StatusCode> {
    // Only a source's own session may inject fragments for that source.
    let (link, stream) = match (who.as_str(), source.as_str()) {
        ("red", "red") => (&room.red_publish, &room.red),
        ("blue", "blue") => (&room.blue_publish, &room.blue),
        ("gallery", "red") => (&room.red_to_gallery, &room.red),
        ("red", "blue") => (&room.blue_to_red, &room.blue),
        ("gallery", "blue") => (&room.blue_to_gallery, &room.blue),
        _ => return Err(StatusCode::FORBIDDEN),
    };
    if !room.authorized(link, &access.token) {
        return Err(StatusCode::FORBIDDEN);
    }
    let slot = link
        .active
        .clone()
        .try_lock_owned()
        .map_err(|_| StatusCode::CONFLICT)?;
    let link = link.clone();
    // Subscribe before the handshake completes so the first fragment isn't lost.
    let viewer = (who != source).then(|| stream.subscribe());
    let stream = stream.clone();
    Ok(ws
        .max_frame_size(MAX_FRAGMENT)
        .max_message_size(MAX_FRAGMENT)
        .on_upgrade(move |socket| async move {
            let _slot = slot;
            tokio::select! {
                biased;
                _ = link.revoked.cancelled() => (),
                _ = async {
                    match viewer {
                        Some(rx) => forward(socket, rx, &link).await,
                        None => publish(socket, stream, &link).await,
                    }
                } => (),
            }
        }))
}

async fn publish(mut socket: WebSocket, stream: broadcast::Sender<Vec<u8>>, link: &Link) {
    while let Some(Ok(message)) = socket.recv().await {
        match message {
            Message::Binary(fragment) if link.live() => {
                // No replay: discard packets when there are no subscribers.
                let _ = stream.send(fragment);
            }
            Message::Ping(_) | Message::Pong(_) => continue,
            _ => break,
        }
    }
}

async fn forward(mut socket: WebSocket, mut rx: broadcast::Receiver<Vec<u8>>, link: &Link) {
    loop {
        tokio::select! {
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                _ => break, // Subscribers cannot publish.
            },
            packet = rx.recv() => {
                // Disconnect lagging viewers instead of forwarding a broken stream.
                let Ok(fragment) = packet else { break };
                if !link.live() || socket.send(Message::Binary(fragment)).await.is_err() {
                    break;
                }
            }
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let (room, tokens) = Room::new()?;
    let room = Arc::new(room);
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let port = listener.local_addr()?.port();
    let app = Router::new()
        .route("/regions/:source", get(regional::connect))
        .route("/motion/:who", get(motion::connect))
        .route("/room/:who/:source", get(connect))
        .with_state(room.clone());
    println!("{}", json!({"port": port, "tokens": tokens}));
    std::io::stdout().flush()?;
    let mut commands = BufReader::new(tokio::io::stdin()).lines();
    tokio::select! {
        result = axum::serve(listener, app).tcp_nodelay(true) => Ok(result?),
        result = async {
            while let Some(command) = commands.next_line().await? {
                match command.as_str() {
                    "withdraw-camera" => {
                        room.camera.revoke().await?;
                        println!("withdrawn");
                        std::io::stdout().flush()?;
                    }
                    "revoke" => {
                        room.blue_to_gallery.revoke().await?;
                        println!("revoked");
                        std::io::stdout().flush()?;
                    }
                    "withdraw-motion" => {
                        room.motion_gallery.revoke().await?;
                        println!("withdrawn");
                        std::io::stdout().flush()?;
                    }
                    "stats" => {
                        println!("{}",room.motion.stats().await);
                        std::io::stdout().flush()?;
                    }
                    "done" => break,
                    _ => eprintln!("unknown SFU command"),
                }
            }
            Ok(())
        } => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn studio_grants_revoke_independently() -> anyhow::Result<()> {
        let (room, tokens) = Room::new()?;
        let (desktop, camera) = tokens["studio"].split_once('~').unwrap();
        assert!(room.authorized(&room.desktop, desktop));
        assert!(!room.authorized(&room.desktop, camera));
        assert!(!room.authorized(&room.camera, desktop));
        assert!(!room.authorized(&room.camera, &tokens["gallery"]));
        assert!(room.authorized(&room.camera, camera));
        room.camera.revoke().await?;
        assert!(!room.authorized(&room.camera, camera));
        assert!(room.authorized(&room.desktop, desktop));
        Ok(())
    }

    #[tokio::test]
    async fn grants_are_session_bound_and_independently_revocable() -> anyhow::Result<()> {
        let (room, tokens) = Room::new()?;
        let blue = &room.blue_to_gallery;
        let gallery = &tokens["gallery"];
        assert!(room.authorized(blue, gallery));
        assert!(!room.authorized(blue, &tokens["red"]));
        assert!(!room.authorized(blue, gallery.split('~').next().unwrap()));
        assert!(!room.authorized(&room.red_publish, gallery));
        for token in tokens.values().flat_map(|bundle| bundle.split('~')) {
            let claims = room
                .verifier
                .verify_for_node(token, now() + 101, &NodeId::new(NODE))?;
            let session = blue.backend.manager().get(&claims.session_id)?;
            assert!(session.spec.ttl_seconds > 100);
        }
        blue.revoke().await?;
        blue.revoke().await?;
        assert!(!blue.live());
        assert!(!room.authorized(blue, gallery));
        assert!(room.authorized(&room.red_to_gallery, gallery));
        assert!(room.authorized(&room.blue_to_red, &tokens["red"]));
        assert!(room.authorized(&room.red_publish, &tokens["red"]));
        assert!(room.authorized(&room.blue_publish, &tokens["blue"]));
        Ok(())
    }
}
