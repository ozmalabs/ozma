//! Same-user Linux chooser. Selection indices refer only to this connection's
//! pinned inventory. Neither the peer API nor Setup can request enumeration.
use super::*;
use std::net::SocketAddr;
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
    peer: NodeId,
    client: ClientId,
    display: String,
    output: PathBuf,
    minutes: u8,
}

pub(crate) struct Picker {
    policy: Policy,
    origin: SocketAddr,
    socket: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    window: usize,
    camera: usize,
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
                && mesh.peers.values().any(|id| id == &policy.peer)
                && !policy.client.is_empty()
                && (1..=30).contains(&policy.minutes),
            "Invalid mesh peer, client, listener or offer duration"
        );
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
        let mut response = serde_json::to_vec(&serde_json::json!({
            "windows": inventory.windows.iter().map(|v| &v.0).collect::<Vec<_>>(),
            "cameras": inventory.cameras.iter().map(|v| &v.0).collect::<Vec<_>>(),
            "recipient":p.peer, "client":p.client, "target":backend.capabilities().node_id, "minutes":p.minutes
        }))?;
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
        let (camera, registry) = inventory.select(choice)?;
        let selected = Selection {
            peer: p.peer.clone(),
            client: p.client.clone(),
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
            selected.issue(&backend, origin, Some(registry))
        })
        .await?
    }
}

async fn read_choice(reader: BufReader<&mut UnixStream>) -> Result<Choice> {
    let mut raw = Vec::new();
    reader.take(257).read_until(b'\n', &mut raw).await?;
    ensure!(
        raw.len() <= 256 && raw.ends_with(b"\n"),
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
        let mut stream = BufReader::new(UnixStream::connect(socket).await.unwrap());
        stream.get_mut().write_all(b"list\n").await.unwrap();
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        let inventory: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(inventory["windows"][0], "private title");
        assert_eq!(inventory["recipient"], "bob");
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
            socket: socket.clone(),
            origin: "10.0.0.1:17385".parse().unwrap(),
            policy: Policy {
                peer: NodeId::new("bob"),
                client: ClientId::new("viewer"),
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
