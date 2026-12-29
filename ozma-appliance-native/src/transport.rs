// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
mod display;
mod previews;
pub(crate) use previews::Previews;
mod registration;

use crate::{
    wake::{Receiver, Sender},
    Action, Event,
};
use rustls::{pki_types::ServerName, ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use std::{
    io::{self, ErrorKind, Read, Write},
    net::{TcpStream, ToSocketAddrs},
    os::fd::AsRawFd,
    sync::{
        mpsc::{RecvTimeoutError, TryRecvError},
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
        "method":"browser-definition", "display":crate::capabilities::offer(), "media_receipts":true})
    .to_string()
}
// Only reads become nonblocking after the handshake. Keep writes (including
// rustls flushes and automatic pongs) subject to the TCP write timeout.
struct Tcp {
    stream: TcpStream,
    polling: bool,
}

impl Read for Tcp {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.polling {
            return self.stream.read(buf);
        }
        // SAFETY: stream owns the fd and buf is writable for its full length.
        let n = unsafe {
            libc::recv(
                self.stream.as_raw_fd(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                libc::MSG_DONTWAIT,
            )
        };
        if n < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(n as usize)
        }
    }
}

impl Write for Tcp {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

trait Transport: Read + Write {
    fn tcp(&mut self) -> &mut Tcp;
}
impl Transport for Tcp {
    fn tcp(&mut self) -> &mut Tcp {
        self
    }
}
impl Transport for StreamOwned<ClientConnection, Tcp> {
    fn tcp(&mut self) -> &mut Tcp {
        self.get_mut()
    }
}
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
        tcp.set_nodelay(true).map_err(|_| ())?;
        let tcp = Tcp {
            stream: tcp,
            polling: false,
        };
        let stream: Box<dyn Transport> = if secure {
            let name = ServerName::try_from(host.to_owned()).map_err(|_| ())?;
            let tls = ClientConnection::new(self.tls.clone(), name).map_err(|_| ())?;
            Box::new(StreamOwned::new(tls, tcp))
        } else {
            if !tcp.stream.peer_addr().map_err(|_| ())?.ip().is_loopback() {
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
        socket.get_mut().tcp().polling = true;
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

fn wait_for_input(
    tcp: &TcpStream,
    actions: &Receiver<Action>,
    deadline: Instant,
) -> io::Result<()> {
    let readable = |fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let mut fds = [readable(tcp.as_raw_fd()), readable(actions.wake_fd())];
    let remaining = deadline.saturating_duration_since(Instant::now());
    let ms = remaining
        .as_nanos()
        .div_ceil(1_000_000)
        .min(i32::MAX as u128) as i32;
    // SAFETY: both descriptors are borrowed for the call and fds has two entries.
    if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, ms) } < 0 {
        let error = io::Error::last_os_error();
        if error.kind() != ErrorKind::Interrupted {
            return Err(error);
        }
    } else if fds[1].revents & libc::POLLIN != 0 {
        // Drain before the next queue check so a concurrent send cannot be lost.
        actions.drain_wake();
    }
    Ok(())
}

fn channel(
    socket: Socket,
    actions: &Receiver<Action>,
    events: &Sender<Event>,
    backoff: &mut Duration,
) -> End {
    stream(socket, actions, events, backoff, None)
}

fn stream(
    mut socket: Socket,
    actions: &Receiver<Action>,
    events: &Sender<Event>,
    backoff: &mut Duration,
    preview: Option<(&Previews, &Server, &str)>,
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
        let handled_action = match actions.try_recv() {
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
                true
            }
            Err(TryRecvError::Empty) => false,
        };
        // Alternate actions and reads. Both tungstenite and rustls can hold
        // complete messages even when the kernel receive queue is empty.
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
                    if let (Some((loader, server, cookie)), Event::Display(snapshot)) =
                        (preview, &event)
                    {
                        loader.bind(snapshot.generation, display.fingerprint(), server, cookie);
                    }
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
                    if reply["type"] == "receipt" {
                        if let Some(key) = reply["key"].as_str().and_then(|s| s.parse().ok()) {
                            use crate::layout::Outcome;
                            let event = match reply["result"].as_str() {
                                Some("received") => Event::Receipt(key),
                                Some("confirmed") => Event::MediaResult(key, Outcome::Confirmed),
                                Some("denied") => Event::MediaResult(key, Outcome::Denied),
                                Some("unknown") => Event::MediaResult(key, Outcome::Unknown),
                                _ => continue,
                            };
                            if events.send(event).is_err() {
                                return End::Quit;
                            }
                        }
                    }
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
            Err(tungstenite::Error::Io(e)) if e.kind() == ErrorKind::WouldBlock => {
                if !handled_action
                    && wait_for_input(&socket.get_mut().tcp().stream, actions, ping_at).is_err()
                {
                    return End::Retry;
                }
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

pub fn run(
    origin: String,
    actions: Receiver<Action>,
    events: Sender<Event>,
    previews: Previews,
) -> Result<(), String> {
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
                    .map(|ws| {
                        let end = stream(
                            ws,
                            &actions,
                            &events,
                            &mut backoff,
                            Some((&previews, &server, cookie)),
                        );
                        previews.clear();
                        end
                    }) {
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
fn loopback_buffered_displays_and_idle_action_burst() {
    use ozma_display_definition::DisplayDefinitionDocument;
    use ozma_display_protocol::DisplayMessage;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/screens", listener.local_addr().unwrap());
    let (server, frame) = registration::prepare(&url, "test-panel", Some("fixture")).unwrap();
    let (input, actions) = crate::wake::channel(16).unwrap();
    let (events, output) = crate::wake::channel(2).unwrap();
    let peer = std::thread::spawn(move || {
        let (tcp, _) = listener.accept().unwrap();
        tcp.set_read_timeout(Some(TIMEOUT)).unwrap();
        let mut ws = tungstenite::accept(tcp).unwrap();
        assert!(ws.read().unwrap().is_text());
        // Flush both definitions together, then leave the network silent.
        for version in [1, 2] {
            let document = DisplayDefinitionDocument::parse_str(
                &serde_json::json!({
                    "id":"audio", "version":version, "layout":{"type":"row"},
                    "fields":[], "actions":[{"id":9,"key":"mute"}]
                })
                .to_string(),
            )
            .unwrap();
            let bytes = DisplayMessage::Definition(document.to_proto().unwrap())
                .encode()
                .unwrap();
            ws.write(Message::binary(bytes)).unwrap();
        }
        ws.flush().unwrap();
        let receive = |version: u32| {
            let Event::Display(snapshot) = output.recv_timeout(TIMEOUT).unwrap() else {
                panic!("expected display")
            };
            assert_eq!(snapshot.definition["version"], version);
            snapshot.generation
        };
        receive(1);
        let generation = receive(2);
        let start = Instant::now();
        // Exercise repeated idle wakeups as well as coalesced notifications.
        for _ in 0..8 {
            std::thread::sleep(Duration::from_millis(10));
            for _ in 0..2 {
                input
                    .send(Action::Invoke {
                        id: 9,
                        generation,
                        params: serde_json::json!({}),
                    })
                    .unwrap();
            }
            for _ in 0..2 {
                assert!(matches!(
                    DisplayMessage::decode(&ws.read().unwrap().into_data()),
                    Ok(DisplayMessage::InteractionEvent(_))
                ));
            }
        }
        // Allow scheduler jitter but catch a read timeout per action.
        assert!(start.elapsed() < Duration::from_millis(500));
        input.send(Action::Quit).unwrap();
        assert!(ws.read().unwrap().is_close());
    });
    let mut ws = server.connect(&url, None, &frame).unwrap();
    assert!(ws.get_mut().tcp().stream.nodelay().unwrap());
    let end = channel(ws, &actions, &events, &mut Duration::default());
    peer.join().unwrap();
    assert!(matches!(end, End::Quit));
}

#[test]
fn loopback_registration_and_auth_denial() {
    use std::net::TcpListener;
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
    let (_input, actions) = crate::wake::channel(1).unwrap();
    let (events, _output) = crate::wake::channel(2).unwrap();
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
