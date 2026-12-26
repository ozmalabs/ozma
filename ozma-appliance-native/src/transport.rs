// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
mod display;

use crate::{Action, Event};
use rustls::{pki_types::ServerName, ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use std::{
    io::ErrorKind,
    net::{TcpStream, ToSocketAddrs},
    sync::{
        mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError},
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
const REGISTER: &str = r#"{"type":"register","device_id":"remote","protocol":"protobuf","method":"browser-definition"}"#;
type Socket = WebSocket<StreamOwned<ClientConnection, TcpStream>>;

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

    fn connect(&self, cookie: &str) -> Result<Socket, ()> {
        let host = self.authority.host().trim_matches(['[', ']']);
        let port = self.authority.port_u16().unwrap_or(443);
        let addresses = (host, port).to_socket_addrs().map_err(|_| ())?;
        let tcp = addresses
            .into_iter()
            .find_map(|a| TcpStream::connect_timeout(&a, TIMEOUT).ok())
            .ok_or(())?;
        tcp.set_read_timeout(Some(TIMEOUT)).map_err(|_| ())?;
        tcp.set_write_timeout(Some(TIMEOUT)).map_err(|_| ())?;
        let name = ServerName::try_from(host.to_owned()).map_err(|_| ())?;
        let tls = ClientConnection::new(self.tls.clone(), name).map_err(|_| ())?;
        let mut request = format!("wss://{}/ws", self.authority)
            .into_client_request()
            .map_err(|_| ())?;
        request
            .headers_mut()
            .insert("origin", self.origin.parse().map_err(|_| ())?);
        request
            .headers_mut()
            .insert("cookie", cookie.parse().map_err(|_| ())?);
        let config = WebSocketConfig::default()
            .read_buffer_size(8192)
            .write_buffer_size(4096)
            .max_message_size(Some(65536))
            .max_frame_size(Some(65536));
        let (mut socket, _) = client_with_config(request, StreamOwned::new(tls, tcp), Some(config))
            .map_err(|_| ())?;
        socket.send(Message::text(REGISTER)).map_err(|_| ())?;
        socket
            .get_mut()
            .sock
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
    let mut first = true;
    let mut deadline = Instant::now() + TIMEOUT;
    while Instant::now() < deadline {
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
            Ok(Message::Binary(frame)) => match display.receive(&frame) {
                Ok(Some(event)) => {
                    if first {
                        if quit_during(actions, Duration::ZERO) {
                            return End::Quit;
                        }
                        first = false;
                        *backoff = Duration::from_secs(1);
                    }
                    deadline = Instant::now() + Duration::from_secs(3);
                    if events.send(event).is_err() {
                        return End::Quit;
                    }
                }
                Ok(None) => (),
                Err(()) => return End::Retry,
            },
            Ok(Message::Close(Some(c))) if c.code == CloseCode::Policy => return End::Revoked,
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
    End::Retry
}

// Drop inputs while there is no observed timer. Never replay them after reconnect.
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
                    .connect(cookie)
                    .map(|ws| channel(ws, &actions, &events, &mut backoff))
                {
                    Ok(End::Quit) => return Ok(()),
                    Ok(End::Revoked) => {
                        session = None;
                        Event::Status("Access revoked".into())
                    }
                    _ => Event::Status("Disconnected; reconnecting".into()),
                },
                Err(()) => Event::Status("Cannot check timer access; retrying".into()),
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
