// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! One paired worker, two replaceable slots. No HTTP or decoding on the UI thread.
use super::{Event, Sender, Server};
use crate::{
    view::media_art::{decode_png, Image},
    Model,
};
use std::sync::{mpsc, Arc, Mutex};

#[derive(Clone)]
struct Binding {
    generation: u64,
    fingerprint: String,
    origin: String,
    cookie: String,
    http: ureq::Agent,
}

impl Binding {
    fn fetch(&self, asset: &str) -> Option<Image> {
        if asset.len() != 64
            || !asset
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return None;
        }
        let mut response = self
            .http
            .post(format!("{}/display/preview", self.origin))
            .header("Origin", &self.origin)
            .header("Cookie", &self.cookie)
            .header("Content-Type", "text/plain")
            .header("Accept-Encoding", "identity")
            .send(format!("{}{asset}", self.fingerprint).as_bytes())
            .ok()?;
        let headers = response.headers();
        let size: usize = headers.get("content-length")?.to_str().ok()?.parse().ok()?;
        if response.status() != 200
            || headers.get("content-type")? != "image/png"
            || headers.contains_key("content-encoding")
            || !(1..=262144).contains(&size)
        {
            return None;
        }
        let bytes = response
            .body_mut()
            .with_config()
            .limit(262144)
            .read_to_vec()
            .ok()?;
        if bytes.len() != size {
            return None;
        }
        decode_png(&bytes)
    }
}

#[derive(Default)]
struct Slot {
    wanted: Option<Arc<str>>,
    pending: bool,
    ready: Option<Image>,
}

impl Slot {
    fn select(&mut self, asset: Option<&str>) -> bool {
        if self.wanted.as_deref() == asset {
            return false;
        }
        self.wanted = asset.map(Arc::from);
        self.ready = None;
        self.pending = asset.is_some();
        self.pending
    }

    fn complete(&mut self, request: &Arc<str>, image: Image) -> bool {
        // Even A -> B -> A creates a distinct request.
        if !self
            .wanted
            .as_ref()
            .is_some_and(|id| Arc::ptr_eq(id, request))
        {
            return false;
        }
        self.ready = Some(image);
        true
    }
}

#[derive(Default)]
struct State {
    binding: Option<Binding>,
    slots: [Slot; 2], // draft first, then focused feature
}

#[derive(Clone)]
pub(crate) struct Previews {
    state: Arc<Mutex<State>>,
    notify: mpsc::SyncSender<()>,
}

impl Previews {
    pub(crate) fn new(events: Sender<Event>) -> Result<Self, String> {
        let state = Arc::new(Mutex::new(State::default()));
        let shared = state.clone();
        let (notify, queue) = mpsc::sync_channel(1);
        let notify_ui = events.notifier();
        std::thread::Builder::new()
            .name("display-stills".into())
            .spawn(move || {
                while queue.recv().is_ok() {
                    loop {
                        let (binding, index, request) = {
                            let mut s = shared.lock().unwrap();
                            let Some(binding) = s.binding.clone() else {
                                break;
                            };
                            let Some((i, slot)) = s
                                .slots
                                .iter_mut()
                                .enumerate()
                                .find(|(_, slot)| slot.pending)
                            else {
                                break;
                            };
                            slot.pending = false;
                            (binding, i, slot.wanted.clone().unwrap())
                        };
                        if let Some(image) = binding.fetch(&request) {
                            if shared.lock().unwrap().slots[index].complete(&request, image) {
                                notify_ui();
                            }
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { state, notify })
    }

    pub(super) fn bind(
        &self,
        generation: u64,
        hash: Option<[u8; 32]>,
        server: &Server,
        cookie: &str,
    ) {
        let mut s = self.state.lock().unwrap();
        if s.binding
            .as_ref()
            .is_some_and(|b| b.generation == generation)
        {
            return;
        }
        *s = State::default();
        s.binding = hash.map(|bytes| Binding {
            generation,
            fingerprint: bytes.iter().map(|b| format!("{b:02x}")).collect(),
            origin: server.origin.clone(),
            cookie: cookie.into(),
            http: server.http.clone(),
        });
    }

    pub(super) fn clear(&self) {
        *self.state.lock().unwrap() = State::default();
    }

    pub(crate) fn update(&self, model: &mut Model) -> bool {
        let Event::Display(snapshot) = &model.event else {
            return false;
        };
        let mut s = self.state.lock().unwrap();
        if s.binding.as_ref().map(|b| b.generation) != Some(snapshot.generation) {
            return false;
        }
        let mut dirty = false;
        for (i, slot) in s.slots.iter_mut().enumerate() {
            let asset = if i == 0 {
                model.seek_preview_asset()
            } else {
                model.feature_asset()
            };
            if slot.select(asset) {
                let _ = self.notify.try_send(());
            }
            if let (Some(id), Some(image)) = (&slot.wanted, slot.ready.take()) {
                dirty |= if i == 0 {
                    model.install_seek_preview(id, Some(image))
                } else {
                    model.install_feature(id, Some(image))
                };
            }
        }
        dirty
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wake;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        time::Duration,
    };

    const PNG: &[u8] = include_bytes!("../../../web/display/tv-home/chapter-0.png");

    #[test]
    fn late_decode_cannot_replace_a_new_selection() {
        let mut slot = Slot::default();
        assert!(slot.select(Some("first")));
        let request = slot.wanted.clone().unwrap();
        assert!(!slot.select(Some("first")));
        assert!(slot.select(Some("second")));
        assert!(slot.select(Some("first")));
        assert!(!slot.complete(&request, decode_png(PNG).unwrap()));
        assert!(slot.ready.is_none());
        let current = slot.wanted.clone().unwrap();
        assert!(slot.complete(&current, decode_png(PNG).unwrap()));
        slot.select(None);
        assert!(slot.ready.is_none());
    }

    #[test]
    fn paired_worker_resolves_focused_still_and_wakes_renderer() {
        use ozma_display_definition::DisplayDefinitionDocument;
        use ozma_display_protocol::DisplayMessage;
        use rustls::{ServerConfig, ServerConnection, StreamOwned};
        let directory = tempfile::tempdir().unwrap();
        let generated = std::process::Command::new("openssl")
            .current_dir(directory.path())
            .args([
                "req",
                "-x509",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:P-256",
                "-nodes",
                "-days",
                "1",
                "-subj",
                "/CN=localhost",
                "-addext",
                "subjectAltName=IP:127.0.0.1",
                "-addext",
                "basicConstraints=critical,CA:FALSE",
                "-keyout",
                "key.pem",
                "-outform",
                "DER",
                "-out",
                "cert.der",
            ])
            .output()
            .unwrap();
        assert!(generated.status.success());
        let cert = std::fs::read(directory.path().join("cert.der")).unwrap();
        let key = std::process::Command::new("openssl")
            .current_dir(directory.path())
            .args([
                "pkcs8", "-topk8", "-nocrypt", "-in", "key.pem", "-outform", "DER",
            ])
            .output()
            .unwrap();
        assert!(key.status.success());
        #[allow(deprecated)] // Match the paired receiver's ARM-compatible provider.
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = ServerConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.clone().into()],
                rustls::pki_types::PrivatePkcs8KeyDer::from(key.stdout).into(),
            )
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("https://{}", listener.local_addr().unwrap());
        let mut server = Server::new(origin.clone()).unwrap();
        server.http = ureq::Agent::config_builder()
            .https_only(true)
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .unversioned_rustls_crypto_provider(provider)
                    .root_certs([ureq::tls::Certificate::from_der(&cert).to_owned()].into())
                    .build(),
            )
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(super::super::TIMEOUT))
            .build()
            .into();
        let document=DisplayDefinitionDocument::parse_str(&serde_json::json!({
            "id":"film","version":1,"fields":[],"actions":[{"id":7,"key":"movie"}],"layout":{"type":"row","children":[{"label":"Movie","action_id":7}]},
            "meta":{"ozma_ir":{"composition":{"mode":"feature","anchor":"focus","media":{"7":{"role":"backdrop","asset":"c".repeat(64)}}}}}
        }).to_string()).unwrap();
        let expected: String = document.hash().iter().map(|b| format!("{b:02x}")).collect();
        let mut display = super::super::display::Display::default();
        let frame = DisplayMessage::Definition(document.to_proto().unwrap())
            .encode()
            .unwrap();
        let event = display.receive(&frame).unwrap().unwrap();
        let Event::Display(snapshot) = &event else {
            panic!()
        };
        let peer = std::thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(super::super::TIMEOUT))
                .unwrap();
            let mut socket =
                StreamOwned::new(ServerConnection::new(Arc::new(config)).unwrap(), socket);
            let mut header = Vec::new();
            while !header.ends_with(b"\r\n\r\n") {
                assert!(header.len() < 4096);
                let mut byte = [0];
                socket.read_exact(&mut byte).unwrap();
                header.push(byte[0]);
            }
            let header = String::from_utf8(header).unwrap().to_lowercase();
            assert!(header.starts_with("post /display/preview http/1.1\r\n"));
            assert!(header.contains("\r\ncookie: fixture=paired\r\n"));
            assert!(header.contains(&format!("\r\norigin: {origin}\r\n")));
            let mut body = [0; 128];
            socket.read_exact(&mut body).unwrap();
            assert_eq!(
                &body[..],
                format!("{expected}{}", "c".repeat(64)).as_bytes()
            );
            write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",PNG.len()).unwrap();
            socket.write_all(PNG).unwrap();
            socket.flush().unwrap();
        });
        let (events, rx) = wake::channel(1).unwrap();
        let loader = Previews::new(events.clone()).unwrap();
        loader.bind(
            snapshot.generation,
            display.fingerprint(),
            &server,
            "fixture=paired",
        );
        let mut model = Model::default();
        model.update(event);
        assert!(model.feature_asset().is_some());
        assert!(!loader.update(&mut model));
        let mut fd = libc::pollfd {
            fd: rx.wake_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: rx owns the descriptor and fd is valid for this call.
        assert_eq!(
            unsafe { libc::poll(&mut fd, 1, Duration::from_secs(5).as_millis() as i32) },
            1
        );
        peer.join().unwrap();
        assert!(loader.update(&mut model));
        assert!(model.feature_image.is_some());
        assert!(!loader.update(&mut model));
        loader.clear();
        assert!(!loader.update(&mut model));
        model.update(Event::Status("Disconnected".into()));
        assert!(model.feature_image.is_none());
    }
}
