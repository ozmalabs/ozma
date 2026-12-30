//! Same-user Linux chooser. Selection indices refer only to this connection's
//! pinned inventory. Neither the peer API nor Setup can request enumeration.
use super::*;
use std::collections::HashSet;
use std::io::Read;
use std::net::{IpAddr, SocketAddr};
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    #[serde(default, deserialize_with = "present")]
    peer: Option<NodeId>,
    #[serde(default, deserialize_with = "present")]
    client: Option<ClientId>,
    display: String,
    output: PathBuf,
    minutes: u8,
}

// Missing fields select the protocol mode; explicit null is never valid.
fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Recipient {
    recipient: NodeId,
    client: ClientId,
    peer_sha256: String,
    #[serde(skip_serializing)]
    address: String,
    #[serde(skip_serializing)]
    port: u16,
}

fn valid_name(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

impl Policy {
    fn recipients(&self, mesh: &Config, path: Option<&Path>) -> Result<Option<Vec<Recipient>>> {
        let Some(path) = path else {
            ensure!(
                self.peer
                    .as_ref()
                    .is_some_and(|peer| mesh.peers.values().any(|id| id == peer))
                    && self.client.as_ref().is_some_and(|c| !c.is_empty()),
                "Invalid picker peer or client"
            );
            return Ok(None);
        };
        ensure!(
            self.peer.is_none() && self.client.is_none(),
            "Omit peer and client with a recipient registry"
        );
        ensure!(
            path.is_absolute(),
            "Use an absolute recipient registry path"
        );
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let meta = file.metadata()?;
        ensure!(
            meta.is_file()
                && meta.len() <= 32768
                && meta.mode() & 0o7777 == 0o600
                && meta.uid() == unsafe { libc::geteuid() },
            "Use an owner-private recipient registry"
        );
        let mut raw = Vec::new();
        file.take(32769).read_to_end(&mut raw)?;
        ensure!(raw.len() <= 32768, "Recipient registry too large");
        // Serde also accepts positional arrays for structs. Require JSON objects.
        let shape: Vec<serde_json::Value> = serde_json::from_slice(&raw)?;
        ensure!(
            (1..=32).contains(&shape.len()) && shape.iter().all(serde_json::Value::is_object),
            "Expected 1..32 recipient objects"
        );
        let entries: Vec<Recipient> = serde_json::from_slice(&raw)?;
        let mut names = HashSet::new();
        let mut pins = HashSet::new();
        let mut addresses = HashSet::new();
        for entry in &entries {
            let addr: IpAddr = entry.address.parse()?;
            ensure!(
                matches!(addr, IpAddr::V4(ip) if ip.octets()[0] == 10)
                    && addr.to_string() == entry.address
                    && mesh.peers.get(&addr) == Some(&entry.recipient)
                    && entry.port >= 1024
                    && valid_name(entry.recipient.as_str())
                    && valid_name(entry.client.as_str())
                    && entry.peer_sha256.len() == 64
                    && entry
                        .peer_sha256
                        .bytes()
                        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                    && names.insert(&entry.recipient)
                    && pins.insert(&entry.peer_sha256)
                    && addresses.insert(addr),
                "Invalid or duplicate picker recipient"
            );
        }
        Ok(Some(entries))
    }
}

pub(crate) struct Picker {
    policy: Policy,
    recipients: Option<Vec<Recipient>>,
    origin: SocketAddr,
    socket: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    window: usize,
    camera: usize,
    #[serde(default, deserialize_with = "present")]
    recipient: Option<NodeId>,
}

struct Inventory<W = IsolatedWindowProvider, C = IsolatedCameraProvider> {
    windows: Vec<(String, W)>,
    cameras: Vec<(String, PathBuf, C)>,
}

impl Inventory {
    fn discover(display: &str) -> Result<Self> {
        let windows = IsolatedWindowProvider::candidates(display)
            .map_err(|_| anyhow::anyhow!("Window discovery failed"))?;
        let cameras = IsolatedCameraProvider::candidates()
            .map_err(|_| anyhow::anyhow!("Camera discovery failed"))?;
        Ok(Self { windows, cameras })
    }
}

impl<W: ozma_capture::CaptureProvider + 'static, C: ozma_capture::CaptureProvider + 'static>
    Inventory<W, C>
{
    fn select(mut self, choice: Choice) -> Result<(PathBuf, CaptureRegistry)> {
        ensure!(
            choice.window < self.windows.len() && choice.camera < self.cameras.len(),
            "Unknown selection"
        );
        let (_, window) = self.windows.swap_remove(choice.window);
        let (_, path, camera) = self.cameras.swap_remove(choice.camera);
        Ok((path, CaptureRegistry::new().with(window).with(camera)))
    }
}

impl Picker {
    pub(crate) fn load(mesh: Option<&Config>) -> Result<Option<Self>> {
        let Some(file) = std::env::var_os("OZMA_PAIR_PICKER_CONFIG") else {
            return Ok(None);
        };
        let mesh = mesh.context("Picker requires mesh admission")?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(file)?;
        let meta = file.metadata()?;
        ensure!(
            meta.is_file()
                && meta.len() <= 16384
                && meta.mode() & 0o777 == 0o600
                && meta.uid() == unsafe { libc::geteuid() },
            "Use an owner-private picker policy"
        );
        let policy: Policy = serde_json::from_reader(file)?;
        ensure!(
            matches!(mesh.listen.ip(), std::net::IpAddr::V4(ip) if ip.octets()[0]==10)
                && mesh.listen.port() == 17385
                && (1..=30).contains(&policy.minutes),
            "Invalid mesh peer, client, listener or offer duration"
        );
        let path = std::env::var_os("OZMA_PAIR_RECIPIENTS").map(PathBuf::from);
        let recipients = policy.recipients(mesh, path.as_deref())?;
        let socket = PathBuf::from(
            std::env::var_os("OZMA_PAIR_PICKER_SOCKET").context("Missing picker socket path")?,
        );
        private_parent(&socket)?;
        private_parent(&policy.output)?;
        ensure!(
            socket != policy.output,
            "Choose separate offer and socket paths"
        );
        Ok(Some(Self {
            policy,
            recipients,
            socket,
            origin: mesh.listen,
        }))
    }

    pub(crate) fn start(
        self,
        backend: Arc<SessionBackend>,
        shutdown: CancellationToken,
    ) -> Result<tokio::task::JoinHandle<()>> {
        self.serve(backend, shutdown, Inventory::discover)
    }

    fn serve<
        W: ozma_capture::CaptureProvider + 'static,
        C: ozma_capture::CaptureProvider + 'static,
    >(
        self,
        backend: Arc<SessionBackend>,
        shutdown: CancellationToken,
        discover: fn(&str) -> Result<Inventory<W, C>>,
    ) -> Result<tokio::task::JoinHandle<()>> {
        let listener = UnixListener::bind(&self.socket)?;
        fs::set_permissions(&self.socket, fs::Permissions::from_mode(0o600))?;
        Ok(tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    _ = shutdown.cancelled() => break,
                    accepted = listener.accept() => accepted,
                };
                let Ok((mut stream, _)) = accepted else { break };
                if !stream
                    .peer_cred()
                    .is_ok_and(|cred| cred.uid() == unsafe { libc::geteuid() })
                {
                    continue;
                }
                // Only one inventory at a time. A disconnected client drops
                // its pins; never reuse indices on a different connection.
                let result = self
                    .review(&mut stream, backend.clone(), &shutdown, discover)
                    .await;
                let reply = if result.is_ok() {
                    "{\"prepared\":true}\n"
                } else {
                    "{\"prepared\":false}\n"
                };
                let _ = timeout(Duration::from_secs(2), stream.write_all(reply.as_bytes())).await;
            }
            let _ = fs::remove_file(&self.socket);
        }))
    }

    async fn review<
        W: ozma_capture::CaptureProvider + 'static,
        C: ozma_capture::CaptureProvider + 'static,
    >(
        &self,
        stream: &mut UnixStream,
        backend: Arc<SessionBackend>,
        shutdown: &CancellationToken,
        discover: fn(&str) -> Result<Inventory<W, C>>,
    ) -> Result<()> {
        let mut reader = BufReader::new(stream);
        let mut request = Vec::new();
        timeout(
            Duration::from_secs(3),
            (&mut reader).take(6).read_until(b'\n', &mut request),
        )
        .await??;
        ensure!(
            request == b"list\n" && reader.buffer().is_empty(),
            "Expected discovery request"
        );
        let p = &self.policy;
        ensure!(!p.output.try_exists()?, "Outbox occupied");
        let display = p.display.clone();
        let inventory = tokio::task::spawn_blocking(move || discover(&display)).await??;
        let mut listing = serde_json::json!({
            "windows": inventory.windows.iter().map(|v| &v.0).collect::<Vec<_>>(),
            "cameras": inventory.cameras.iter().map(|v| &v.0).collect::<Vec<_>>(),
            "target":backend.capabilities().node_id, "minutes":p.minutes
        });
        if let Some(entries) = &self.recipients {
            listing["recipients"] = serde_json::to_value(entries)?;
        } else {
            listing["recipient"] = serde_json::to_value(&p.peer)?;
            listing["client"] = serde_json::to_value(&p.client)?;
        }
        let mut response = serde_json::to_vec(&listing)?;
        ensure!(response.len() < 65536, "Inventory too large");
        response.push(b'\n');
        timeout(
            Duration::from_secs(3),
            reader.get_mut().write_all(&response),
        )
        .await??;
        let choice = tokio::select! {
            _ = shutdown.cancelled() => anyhow::bail!("Shutting down"),
            result = timeout(Duration::from_secs(90), read_choice(reader)) => result??,
        };
        let (peer, client, pin) = match (&self.recipients, &choice.recipient) {
            (Some(entries), Some(name)) => {
                let entry = entries
                    .iter()
                    .find(|e| &e.recipient == name)
                    .context("Unknown recipient")?;
                (
                    entry.recipient.clone(),
                    entry.client.clone(),
                    Some(entry.peer_sha256.clone()),
                )
            }
            (None, None) => (
                p.peer.clone().context("Missing peer")?,
                p.client.clone().context("Missing client")?,
                None,
            ),
            _ => anyhow::bail!("Recipient choice does not match picker mode"),
        };
        let (camera, registry) = inventory.select(choice)?;
        let selected = Selection {
            peer,
            client,
            display: p.display.clone(),
            xid: 0,
            camera,
            generation: 0,
            expires_at: UNIX_EPOCH.elapsed()?.as_secs() + u64::from(p.minutes) * 60,
            output: p.output.clone(),
        };
        let origin = self.origin;
        tokio::task::spawn_blocking(move || {
            private_parent(&selected.output)?;
            ensure!(!selected.output.try_exists()?, "Outbox occupied");
            selected.issue(&backend, origin, Some(registry), pin.as_deref())
        })
        .await?
    }
}

async fn read_choice(reader: BufReader<&mut UnixStream>) -> Result<Choice> {
    let mut raw = Vec::new();
    reader.take(257).read_until(b'\n', &mut raw).await?;
    ensure!(
        raw.len() <= 256
            && raw.ends_with(b"\n")
            && raw.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{'),
        "Invalid choice frame"
    );
    Ok(serde_json::from_slice(&raw)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ozma_auth::{offline_grant::OfflineGrantStore, ConsentPolicy, MachineClass};
    use ozma_protocol::{ApiError, CaptureCapability, CaptureKind, NodeCapabilities};

    struct Pin(&'static str);
    impl ozma_capture::CaptureProvider for Pin {
        fn kind(&self) -> CaptureKind {
            CaptureKind::X11
        }
        fn enumerate(&self) -> Result<Vec<CaptureCapability>, ApiError> {
            let mut cap = NodeCapabilities::fake("fixture").capture.remove(0);
            cap.id = self.0.into();
            cap.kind = self.kind();
            Ok(vec![cap])
        }
        fn open(
            &self,
            _: &CaptureCapability,
        ) -> Result<Box<dyn ozma_media::CaptureSource>, ApiError> {
            panic!("Preparation must never capture frames")
        }
        fn isolated_incarnation(&self, id: &str) -> Option<String> {
            (id == self.0).then(|| format!("pin-{id}"))
        }
    }

    fn discover(_: &str) -> Result<Inventory<Pin, Pin>> {
        Ok(Inventory {
            windows: vec![("private title".into(), Pin("selected-window"))],
            cameras: vec![
                ("disconnected".into(), "/dev/video0".into(), Pin("missing")),
                (
                    "live".into(),
                    "/dev/video1".into(),
                    Pin("isolated:/dev/video1"),
                ),
            ],
        })
    }

    async fn prepare(socket: &Path, choice: &str) -> bool {
        request(socket, choice, false).await
    }

    async fn request(socket: &Path, choice: &str, multi: bool) -> bool {
        let mut stream = BufReader::new(UnixStream::connect(socket).await.unwrap());
        stream.get_mut().write_all(b"list\n").await.unwrap();
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        let inventory: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(inventory["windows"][0], "private title");
        if multi {
            assert!(inventory.get("recipient").is_none() && inventory.get("client").is_none());
            assert_eq!(
                inventory["recipients"],
                serde_json::json!([
                    {"recipient":"bob","client":"viewer","peer_sha256":"a".repeat(64)},
                    {"recipient":"eve","client":"tablet","peer_sha256":"b".repeat(64)}
                ])
            );
        } else {
            assert_eq!(inventory["recipient"], "bob");
            assert_eq!(inventory["client"], "viewer");
            assert!(inventory.get("recipients").is_none());
        }
        assert!(inventory.get("credentials").is_none());
        stream
            .get_mut()
            .write_all(format!("{choice}\n").as_bytes())
            .await
            .unwrap();
        line.clear();
        stream.read_line(&mut line).await.unwrap();
        line == "{\"prepared\":true}\n"
    }

    fn fixture(dir: &Path) -> (Config, Policy, PathBuf, serde_json::Value) {
        let mesh = serde_json::from_value(serde_json::json!({
            "listen":"10.0.0.1:17385", "peers":{"10.0.0.2":"bob","10.0.0.3":"eve","10.0.0.4":"bob","192.168.1.1":"eve"},
            "interface":"mesh", "quic_port":17386, "grant_file":dir.join("grants")
        })).unwrap();
        let policy = serde_json::from_value(
            serde_json::json!({"display":":99","minutes":5,"output":dir.join("out")}),
        )
        .unwrap();
        let entries = serde_json::json!([
            {"recipient":"bob","client":"viewer","peer_sha256":"a".repeat(64),"address":"10.0.0.2","port":1024},
            {"recipient":"eve","client":"tablet","peer_sha256":"b".repeat(64),"address":"10.0.0.3","port":65535}
        ]);
        let path = dir.join("recipients");
        fs::write(&path, entries.to_string()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        (mesh, policy, path, entries)
    }

    #[test]
    fn registry_requires_private_file_and_strict_mesh_entries() {
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let (mesh, mut policy, path, valid) = fixture(dir.path());
        assert!(policy.recipients(&mesh, None).is_err());
        assert!(policy
            .recipients(&mesh, Some(Path::new("relative")))
            .is_err());
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(policy.recipients(&mesh, Some(&link)).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(policy.recipients(&mesh, Some(&path)).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        policy.peer = Some("bob".into());
        assert!(policy.recipients(&mesh, Some(&path)).is_err());
        policy.peer = None;
        policy.client = Some("viewer".into());
        assert!(policy.recipients(&mesh, Some(&path)).is_err());
        policy.client = None;
        assert!(serde_json::from_value::<Policy>(
            json!({"display":":99","minutes":5,"output":"out","peer":null})
        )
        .is_err());
        let reject = |value: serde_json::Value| {
            fs::write(&path, value.to_string()).unwrap();
            assert!(policy.recipients(&mesh, Some(&path)).is_err(), "{value}");
        };
        reject(json!([]));
        reject(valid[0].clone());
        reject(json!([["bob", "viewer", "a".repeat(64), "10.0.0.2", 1024]]));
        for (key, value) in [
            ("client", json!(".bad")),
            ("client", json!("α")),
            ("client", json!("a".repeat(129))),
            ("peer_sha256", json!("a".repeat(64))),
            ("peer_sha256", json!("B".repeat(64))),
            ("peer_sha256", json!("b".repeat(63))),
            ("address", json!("10.0.0.2")),
            ("address", json!("10.0.0.03")),
            ("address", json!("192.168.1.1")),
            ("port", json!(1023)),
            ("port", json!(65536)),
            ("port", json!(1024.0)),
            ("extra", json!(true)),
        ] {
            let mut entries = valid.clone();
            entries[1][key] = value;
            reject(entries);
        }
        let mut duplicate = valid.clone();
        duplicate[1]["recipient"] = json!("bob");
        duplicate[1]["address"] = json!("10.0.0.4");
        reject(duplicate);
        fs::write(&path, format!("{valid}{}", " ".repeat(32768))).unwrap();
        assert!(policy.recipients(&mesh, Some(&path)).is_err());
    }

    #[tokio::test]
    async fn picker_scopes_both_grants_to_retained_recipient() {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let (mesh, policy, path, _) = fixture(dir.path());
        let socket = dir.path().join("picker.sock");
        let output = policy.output.clone();
        let runtime =
            crate::transport::QuicRuntime::bind_on("127.0.0.1:0".parse().unwrap()).unwrap();
        let backend = Arc::new(
            SessionBackend::new(
                NodeCapabilities::fake("lab"),
                ConsentPolicy::for_machine(MachineClass::Server),
            )
            .with_offline_grants(OfflineGrantStore::open(&mesh.grant_file).unwrap(), &runtime)
            .with_selected_pair(CaptureRegistry::new()),
        );
        let picker = Picker {
            recipients: policy.recipients(&mesh, Some(&path)).unwrap(),
            policy,
            socket: socket.clone(),
            origin: mesh.listen,
        };
        fs::remove_file(path).unwrap();
        let shutdown = CancellationToken::new();
        let task = picker.serve(backend, shutdown.clone(), discover).unwrap();
        for invalid in [
            r#"{"window":0,"camera":1}"#,
            r#"{"window":0,"camera":1,"recipient":1}"#,
            r#"{"window":0,"camera":1,"recipient":"unknown"}"#,
            r#"{"window":0,"camera":1,"recipient":"eve","client":"viewer"}"#,
            r#"{"window":0,"camera":1,"recipient":"eve","peer_sha256":"fake"}"#,
            r#"{"window":0,"camera":1,"recipient":"eve","recipient_sha256":"fake"}"#,
            r#"{"window":0,"camera":2,"recipient":"eve"}"#,
        ] {
            assert!(!request(&socket, invalid, true).await);
            assert!(!output.exists());
        }
        if std::env::var_os("OZMA_TEST_PICKER_TK").is_some() {
            let status = tokio::process::Command::new("/usr/bin/python3")
                .args(["-B", "tests/support/picker_ui.py"])
                .env("OZMA_PAIR_PICKER_SOCKET", &socket)
                .kill_on_drop(true)
                .status()
                .await
                .unwrap();
            assert!(status.success());
        } else {
            assert!(
                request(
                    &socket,
                    r#"{"window":0,"camera":1,"recipient":"eve"}"#,
                    true
                )
                .await
            );
        }
        let offer: serde_json::Value = serde_json::from_slice(&fs::read(output).unwrap()).unwrap();
        assert_eq!(offer["recipient"], "eve");
        assert_eq!(offer["client"], "tablet");
        assert_eq!(offer["recipient_sha256"], "b".repeat(64));
        let grants = OfflineGrantStore::open(&mesh.grant_file).unwrap();
        let now = UNIX_EPOCH.elapsed().unwrap().as_secs();
        let credentials = offer["credentials"].as_array().unwrap();
        assert_eq!(credentials.len(), 2);
        for credential in credentials {
            let (id, secret) = credential.as_str().unwrap().split_once('.').unwrap();
            assert!(grants
                .authenticate(id, secret, &NodeId::new("bob"), now)
                .is_err());
            let scope = grants
                .authenticate(id, secret, &NodeId::new("eve"), now)
                .unwrap();
            assert_eq!(scope.clients, [ClientId::new("tablet")].into());
        }
        shutdown.cancel();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn picker_reuses_running_node_only_after_retirement() {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let socket = dir.path().join("picker.sock");
        let output = dir.path().join("out");
        let grants = dir.path().join("grants");
        let runtime =
            crate::transport::QuicRuntime::bind_on("127.0.0.1:0".parse().unwrap()).unwrap();
        let backend = Arc::new(
            SessionBackend::new(
                NodeCapabilities::fake("lab"),
                ConsentPolicy::for_machine(MachineClass::Server),
            )
            .with_offline_grants(OfflineGrantStore::open(&grants).unwrap(), &runtime)
            .with_selected_pair(CaptureRegistry::new()),
        );
        let picker = Picker {
            recipients: None,
            socket: socket.clone(),
            origin: "10.0.0.1:17385".parse().unwrap(),
            policy: Policy {
                peer: Some(NodeId::new("bob")),
                client: Some(ClientId::new("viewer")),
                minutes: 5,
                display: ":99".into(),
                output: output.clone(),
            },
        };
        let shutdown = CancellationToken::new();
        let task = picker
            .serve(backend.clone(), shutdown.clone(), discover)
            .unwrap();
        assert_eq!(fs::metadata(&socket).unwrap().mode() & 0o777, 0o600);
        for invalid in [
            r#"{"window":1,"camera":1}"#,
            r#"{"window":0,"camera":0}"#,
            r#"{"window":0,"camera":1,"peer":"other"}"#,
            r#"{"window":0,"camera":1,"recipient":"bob"}"#,
            r#"{"window":0,"camera":1,"recipient":null}"#,
        ] {
            assert!(!prepare(&socket, invalid).await);
            assert!(!output.exists());
        }
        let choice = r#"{"window":0,"camera":1}"#;
        for generation in 1..=2 {
            if generation == 1 && std::env::var_os("OZMA_TEST_PICKER_TK").is_some() {
                let status = tokio::process::Command::new("/usr/bin/python3")
                    .args(["-B", "tests/support/picker_ui.py"])
                    .env("OZMA_PAIR_PICKER_SOCKET", &socket)
                    .kill_on_drop(true)
                    .status()
                    .await
                    .unwrap();
                assert!(status.success());
            } else {
                assert!(prepare(&socket, choice).await);
            }
            let raw = fs::read_to_string(&output).unwrap();
            assert!(!raw.contains("private title"));
            let offer: serde_json::Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(offer["camera"], "isolated:/dev/video1");
            assert!(offer.get("recipient_sha256").is_none());
            let ids = offer["credentials"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c.as_str().unwrap().split_once('.').unwrap())
                .collect::<Vec<_>>();
            let reopened = OfflineGrantStore::open(&grants).unwrap();
            assert_eq!(
                reopened.federation_binding(ids[0].0).unwrap().generation,
                generation
            );
            fs::remove_file(&output).unwrap();
            assert!(
                !prepare(&socket, choice).await,
                "deleting the outbox must not override live grants"
            );
            backend
                .revoke_required_pair([ids[0], ids[1]], &NodeId::new("bob"))
                .unwrap();
        }
        shutdown.cancel();
        task.await.unwrap();
        assert!(!socket.exists());
    }
}
