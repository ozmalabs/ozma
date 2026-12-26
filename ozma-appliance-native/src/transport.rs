// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
mod display;
mod registration;

use crate::{Action, Event};
use rustls::{pki_types::ServerName, ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use std::{
    io::{ErrorKind, Read, Write},
    net::{TcpStream, ToSocketAddrs},
    sync::{
        mpsc::{Receiver, RecvTimeoutError, SyncSender as Sender, TryRecvError},
        Arc,
    },
    time::{Duration, Instant},
};
use tungstenite::{
    client::{client_with_config, IntoClientRequest},
    http::uri::Authority,
    protocol::{frame::coding::CloseCode, WebSocketConfig},
    Message, WebSocket,
};

const TIMEOUT: Duration = Duration::from_secs(4);
const COOKIE: &str = "__Host-ozma-timer=";
fn paired_registration() -> String {
    serde_json::json!({"type":"register", "device_id":"remote", "protocol":"protobuf",
        "method":"browser-definition", "display":crate::capabilities::offer()})
    .to_string()
}
trait Transport: Read + Write {}
impl<T: Read + Write> Transport for T {}
type Socket = WebSocket<Box<dyn Transport>>;

struct Server {
    origin: String,
    authority: Authority,
    http: ureq::Agent,
    tls: Arc<ClientConfig>,
}

impl Server {
    fn new(origin: String) -> Result<Self, String> {
        let invalid = "Expected https://host[:port] without credentials or path";
        let raw = origin.strip_prefix("https://").ok_or(invalid)?;
        let authority = raw.parse::<Authority>().map_err(|_| invalid)?;
        let host = authority.host();
        let port = authority.port_u16().unwrap_or(443);
        if raw.contains('@') || port == 0 || (raw != host && raw != format!("{host}:{port}")) {
            return Err(invalid.into());
        }
        ServerName::try_from(host.trim_matches(['[', ']'])).map_err(|_| invalid)?;
        // ARMv7 build uses ring; post-quantum key exchange is unavailable.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let http = ureq::Agent::config_builder()
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .unversioned_rustls_crypto_provider(provider.clone())
                    .build(),
            )
            .https_only(true)
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(TIMEOUT))
            .build()
            .into();
        let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let tls = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|_| "TLS unavailable")?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(Self {
            origin,
            authority,
            http,
            tls: Arc::new(tls),
        })
    }

    fn pair(&self) -> Result<(String, String), ()> {
        let mut reply = self
            .http
            .post(format!("{}/pair", self.origin))
            .header("Origin", &self.origin)
            .send_empty()
            .map_err(|_| ())?;
        if reply.status() != 200 {
            return Err(());
        }
        let cookie = reply
            .headers()
            .get_all("set-cookie")
            .iter()
            .filter_map(|h| h.to_str().ok())
            .filter_map(|h| h.split(';').next())
            .find(|s| s.starts_with(COOKIE))
            .ok_or(())?
            .to_owned();
        let token = &cookie[COOKIE.len()..];
        if token.len() != 43
            || !token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(());
        }
        let json = body(&mut reply)?;
        let code = json["code"].as_str().ok_or(())?;
        if code.len() != 10 || !code.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(());
        }
        Ok((cookie, code.into()))
    }

    fn role(&self, cookie: &str) -> Result<Role, ()> {
        let mut reply = self
            .http
            .get(format!("{}/role", self.origin))
            .header("Cookie", cookie)
            .call()
            .map_err(|_| ())?;
        match reply.status().as_u16() {
            401 => Ok(Role::Expired),
            200 => match body(&mut reply)?.get("role") {
                Some(serde_json::Value::Null) => Ok(Role::Pending),
                Some(serde_json::Value::String(s)) if s == "remote" => Ok(Role::Remote),
                Some(serde_json::Value::String(_)) => Ok(Role::Wrong),
                _ => Err(()),
            },
            _ => Err(()),
        }
    }

    fn connect(&self, url: &str, cookie: Option<&str>, registration: &str) -> Result<Socket, ()> {
        let host = self.authority.host().trim_matches(['[', ']']);
        let secure = url.starts_with("wss://");
        let port = self
            .authority
            .port_u16()
            .unwrap_or(if secure { 443 } else { 80 });
        let addresses = (host, port).to_socket_addrs().map_err(|_| ())?;
        let tcp = addresses
            .into_iter()
            .find_map(|a| TcpStream::connect_timeout(&a, TIMEOUT).ok())
            .ok_or(())?;
        tcp.set_read_timeout(Some(TIMEOUT)).map_err(|_| ())?;
        tcp.set_write_timeout(Some(TIMEOUT)).map_err(|_| ())?;
        let control = tcp.try_clone().map_err(|_| ())?;
        let stream: Box<dyn Transport> = if secure {
            let name = ServerName::try_from(host.to_owned()).map_err(|_| ())?;
            let tls = ClientConnection::new(self.tls.clone(), name).map_err(|_| ())?;
            Box::new(StreamOwned::new(tls, tcp))
        } else {
            if !tcp.peer_addr().map_err(|_| ())?.ip().is_loopback() {
                return Err(());
            }
            Box::new(tcp)
        };
        let mut request = url.into_client_request().map_err(|_| ())?;
        if let Some(cookie) = cookie {
            request
                .headers_mut()
                .insert("origin", self.origin.parse().map_err(|_| ())?);
            request
                .headers_mut()
                .insert("cookie", cookie.parse().map_err(|_| ())?);
        }
        let config = WebSocketConfig::default()
            .read_buffer_size(8192)
            .write_buffer_size(4096)
            .max_message_size(Some(1024 * 1024))
            .max_frame_size(Some(1024 * 1024));
        let (mut socket, _) = client_with_config(request, stream, Some(config)).map_err(|_| ())?;
        socket
            .send(Message::text(registration.to_owned()))
            .map_err(|_| ())?;
        control
            .set_read_timeout(Some(Duration::from_millis(60)))
            .map_err(|_| ())?;
        Ok(socket)
    }
}

fn body(reply: &mut ureq::http::Response<ureq::Body>) -> Result<serde_json::Value, ()> {
    let bytes = reply
        .body_mut()
        .with_config()
        .limit(4096)
        .read_to_vec()
        .map_err(|_| ())?;
    serde_json::from_slice(&bytes).map_err(|_| ())
}

enum Role {
    Pending,
    Remote,
    Wrong,
    Expired,
}
enum End {
    Retry,
    Revoked,
    Quit,
}

fn channel(
    mut socket: Socket,
    actions: &Receiver<Action>,
    events: &Sender<Event>,
    backoff: &mut Duration,
) -> End {
    let mut display = display::Display::default();
    let mut scene_mode = false;
    let mut negotiated = false;
    let mut first = true;
    // Layouts can be static. Check the socket independently of display updates.
    let mut ping_at = Instant::now() + Duration::from_secs(15);
    let mut awaiting_pong = false;
    loop {
        if Instant::now() >= ping_at {
            if awaiting_pong || socket.send(Message::Ping(Default::default())).is_err() {
                return End::Retry;
            }
            awaiting_pong = true;
            ping_at = Instant::now() + Duration::from_secs(15);
        }
        match actions.try_recv() {
            Ok(Action::Quit) | Err(TryRecvError::Disconnected) => {
                let _ = socket.close(None);
                return End::Quit;
            }
            Ok(action) => {
                if let Some(frame) = display.invoke(action) {
                    if socket.send(Message::binary(frame)).is_err() {
                        return End::Retry;
                    }
                }
            }
            Err(TryRecvError::Empty) => (),
        }
        match socket.read() {
            Ok(Message::Binary(frame)) if scene_mode && frame.first() == Some(&0) => {
                match display.receive_resource(&frame) {
                    Ok(Some(event)) => {
                        if events.send(event).is_err() {
                            return End::Quit;
                        }
                    }
                    Ok(None) => (),
                    Err(()) => return End::Retry,
                }
            }
            Ok(Message::Binary(frame))
                if !matches!(
                    (scene_mode, frame.first()),
                    (true, Some(4 | 8)) | (false, Some(1 | 2 | 3 | 5))
                ) =>
            {
                return End::Retry
            }
            Ok(Message::Binary(frame)) => match display.receive(&frame) {
                Ok(Some(event)) => {
                    if first {
                        if quit_during(actions, Duration::ZERO) {
                            return End::Quit;
                        }
                        first = false;
                        *backoff = Duration::from_secs(1);
                    }
                    if events.send(event).is_err() {
                        return End::Quit;
                    }
                }
                Ok(None) => (),
                Err(()) => return End::Retry,
            },
            Ok(Message::Text(text)) => {
                if let Ok(reply) = serde_json::from_str::<serde_json::Value>(&text) {
                    if reply["type"] == "registered" && reply.get("method").is_some() {
                        if negotiated || !first {
                            return End::Revoked;
                        }
                        negotiated = true;
                        let Some(method) = reply["method"].as_str() else {
                            return End::Revoked;
                        };
                        let Ok(requirement) = serde_json::from_value(reply["requirement"].clone())
                        else {
                            return End::Revoked;
                        };
                        if !crate::capabilities::accepts(method, requirement) {
                            return End::Revoked;
                        }
                        scene_mode = method == "native-scene";
                    }
                }
            }
            Ok(Message::Pong(_)) => awaiting_pong = false,
            Ok(Message::Close(Some(c)))
                if c.code == CloseCode::Policy || u16::from(c.code) == 4001 =>
            {
                return End::Revoked
            }
            Ok(Message::Close(_)) => return End::Retry,
            Ok(_) => (), // tungstenite handles ping/pong; receipts never drive state.
            Err(tungstenite::Error::Io(e))
                if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) =>
            {
                continue;
            }
            Err(_) => return End::Retry,
        }
    }
}

// Drop inputs without a display. Never replay them after reconnect.
fn quit_during(actions: &Receiver<Action>, delay: Duration) -> bool {
    let deadline = Instant::now() + delay;
    loop {
        match actions.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Action::Quit) | Err(RecvTimeoutError::Disconnected) => return true,
            Err(RecvTimeoutError::Timeout) => return false,
            Ok(_) => (),
        }
    }
}

pub fn run(origin: String, actions: Receiver<Action>, events: Sender<Event>) -> Result<(), String> {
    let server = Server::new(origin)?;
    let mut session: Option<(String, String)> = None;
    let mut delay = Duration::ZERO;
    let mut backoff = Duration::from_secs(1);
    while !quit_during(&actions, delay) {
        let event = if let Some((cookie, code)) = &session {
            match server.role(cookie) {
                Ok(Role::Pending) => Event::Pair(code.clone()),
                Ok(Role::Wrong) => {
                    return Err("Expected remote grant; revoke incorrect role and restart".into())
                }
                Ok(Role::Expired) => {
                    session = None;
                    Event::Status("Pairing expired or revoked".into())
                }
                Ok(Role::Remote) => match server
                    .connect(
                        &format!("wss://{}/ws", server.authority),
                        Some(cookie),
                        &paired_registration(),
                    )
                    .map(|ws| channel(ws, &actions, &events, &mut backoff))
                {
                    Ok(End::Quit) => return Ok(()),
                    Ok(End::Revoked) => {
                        session = None;
                        Event::Status("Access revoked".into())
                    }
                    _ => Event::Status("Disconnected; reconnecting".into()),
                },
                Err(()) => Event::Status("Cannot check access; retrying".into()),
            }
        } else if let Ok((cookie, code)) = server.pair() {
            session = Some((cookie, code.clone()));
            Event::Pair(code)
        } else {
            Event::Status("Cannot pair over HTTPS; retrying".into())
        };
        if matches!(event, Event::Pair(_)) {
            delay = Duration::from_secs(1);
            backoff = delay;
        } else {
            delay = backoff;
            backoff = (backoff * 2).min(Duration::from_secs(8));
        }
        if events.send(event).is_err() {
            break;
        }
    }
    Ok(())
}

pub fn run_display(
    url: String,
    device_id: String,
    actions: Receiver<Action>,
    events: Sender<Event>,
) -> Result<(), String> {
    let token = registration::token()?;
    let (server, frame) = registration::prepare(&url, &device_id, token.as_deref())?;
    let mut delay = Duration::ZERO;
    let mut backoff = Duration::from_secs(1);
    while !quit_during(&actions, delay) {
        if let Ok(ws) = server.connect(&url, None, &frame) {
            match channel(ws, &actions, &events, &mut backoff) {
                End::Quit => return Ok(()),
                End::Revoked => return Err("Display access denied; check screen token".into()),
                End::Retry => (),
            }
        }
        if events
            .send(Event::Status("Display disconnected; retrying".into()))
            .is_err()
        {
            break;
        }
        delay = backoff;
        backoff = (backoff * 2).min(Duration::from_secs(8));
    }
    Ok(())
}

#[test]
fn loopback_registration_and_auth_denial() {
    use std::{net::TcpListener, sync::mpsc};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/screens", listener.local_addr().unwrap());
    let (server, frame) = registration::prepare(&url, "test-panel", Some("fixture")).unwrap();
    let peer = std::thread::spawn(move || {
        let (tcp, _) = listener.accept().unwrap();
        tcp.set_read_timeout(Some(TIMEOUT)).unwrap();
        let mut ws = tungstenite::accept(tcp).unwrap();
        let registration = ws.read().unwrap().into_text().unwrap();
        let payload: serde_json::Value = serde_json::from_str(&registration).unwrap();
        assert_eq!(payload["type"], "register");
        assert_eq!(payload["device_id"], "test-panel");
        assert_eq!(payload["protocol"], "protobuf");
        assert_eq!(payload["token"], "fixture");
        ws.close(Some(tungstenite::protocol::CloseFrame {
            code: CloseCode::from(4001),
            reason: "Authentication required".into(),
        }))
        .unwrap();
    });
    let ws = server.connect(&url, None, &frame).unwrap();
    let (_input, actions) = mpsc::channel();
    let (events, _output) = mpsc::sync_channel(2);
    let mut backoff = Duration::ZERO;
    assert!(matches!(
        channel(ws, &actions, &events, &mut backoff),
        End::Revoked
    ));
    peer.join().unwrap();
}

#[test]
fn rejects_unsafe_origins_before_connecting() {
    for origin in [
        "http://host",
        "https://user@host",
        "https://host/",
        "https://host?foo",
        "https://host:65536",
        "https://host#x",
    ] {
        assert!(Server::new(origin.into()).is_err(), "{origin}");
    }
    assert!(Server::new("https://timer.example:8765".into()).is_ok());
}
