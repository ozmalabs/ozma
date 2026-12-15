// SPDX-License-Identifier: AGPL-3.0-only
//! Startup, serving and ordered shutdown.

use std::ffi::OsString;
use std::net::SocketAddr;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Context};
use ozma_capability::edge::{Anonymous, Edge};
use ozma_capability::host::{Host, HostConfig, NoCoreService};
use ozma_capability::manifest::ManifestDocument;
use ozma_capability::signing::ManifestVerifier;
use ozma_capability::workload::{
    desired_for, DesiredPhase, LaunchSecret, ObservedPhase, WorkloadBackend, WorkloadDesired, WorkloadId,
};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::{error, info, warn};

use crate::config::Config;
use crate::devkey::{ensure_private_dir, DevKey};
use crate::edge::{ConnInfo, ControllerEdge};
use crate::launcher::{ProcessBackend, ProcessSpec};
use crate::legacy;

/// Longest Unix socket path (`sun_path` is 108 bytes with the NUL).
const MAX_SOCKET_PATH: usize = 107;

/// A running controller core.
pub struct Controller {
    pub local_addr: SocketAddr,
    pub host: Host,
    stop: watch::Sender<bool>,
    task: JoinHandle<anyhow::Result<()>>,
}

impl Controller {
    /// Ask for an ordered shutdown and wait for it.
    pub async fn shutdown(self) -> anyhow::Result<()> {
        let _ = self.stop.send(true);
        self.task.await.context("controller task")?
    }

    /// Wait until the controller stops by itself (the legacy worker exited)
    /// or `signal` resolves, then shut down in order.
    pub async fn run_until(self, signal: impl std::future::Future<Output = ()>) -> anyhow::Result<()> {
        let Controller { stop, mut task, .. } = self;
        tokio::select! {
            r = &mut task => return r.context("controller task")?,
            () = signal => {}
        }
        let _ = stop.send(true);
        task.await.context("controller task")?
    }
}

/// Paths under the state directory.
struct Layout {
    keys: PathBuf,
    launcher: PathBuf,
    manifest: PathBuf,
    socket: PathBuf,
}

impl Layout {
    fn new(state: &Path) -> anyhow::Result<Self> {
        ensure_private_dir(state)?;
        for d in ["keys", "legacy", "run"] {
            ensure_private_dir(&state.join(d))?;
        }
        let socket = state.join("run").join("capability.sock");
        if socket.as_os_str().len() > MAX_SOCKET_PATH {
            bail!("capability socket path {} is longer than {MAX_SOCKET_PATH} bytes; use a shorter --state-dir", socket.display());
        }
        Ok(Self {
            keys: state.join("keys"),
            launcher: state.join("legacy").join(legacy::LAUNCHER_FILE),
            manifest: state.join("legacy").join("manifest.json"),
            socket,
        })
    }
}

fn write_private(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .with_context(|| format!("create {}", tmp.display()))?;
    f.write_all(bytes)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path).with_context(|| format!("rename to {}", path.display()))?;
    Ok(())
}

/// Start the core: sign and admit the legacy manifest, start the Python
/// worker, wait for it to serve, then accept HTTP.
pub async fn start(config: Config) -> anyhow::Result<Controller> {
    config.validate()?;
    let layout = Layout::new(&config.state_dir)?;

    let key = DevKey::load_or_create(&layout.keys)?;
    warn!(
        key_id = %key.key_id, path = %key.path.display(), created = key.created,
        "DEVELOPMENT ONLY: the legacy manifest is signed with a local development key generated on first run \
         and trusted only by this core; production manifests are signed in the release step"
    );

    // The worker artifact: the embedded launcher, hashed into the manifest.
    write_private(&layout.launcher, legacy::LAUNCHER_SOURCE.as_bytes())?;
    let digest = legacy::launcher_digest();
    let mut doc = legacy::document(&digest)?;
    let trusted = key.sign(&mut doc)?;
    let doc = ManifestDocument::from_value(doc.to_value()).map_err(|e| anyhow::anyhow!("signed manifest: {e}"))?;
    write_private(&layout.manifest, serde_json::to_vec_pretty(&doc.to_value())?.as_slice())?;

    let verifier = ManifestVerifier::default_policy(&[trusted]).map_err(|e| anyhow::anyhow!("verifier: {e}"))?;
    let mut host_config = HostConfig::new(legacy::core_descriptor());
    host_config.route_policy = legacy::route_policy();
    host_config.connect_timeout = config.connect_timeout();
    let host = Host::new(host_config, verifier, Arc::new(NoCoreService));

    // Bind first, so a busy port fails before the controller starts. The
    // listener accepts nothing until the legacy capability serves; clients
    // wait in the backlog as they did while main.py started.
    let listener = tokio::net::TcpListener::bind(config.listen)
        .await
        .with_context(|| format!("bind {}", config.listen))?;
    let local_addr = listener.local_addr()?;

    let socket_task = host.serve_unix(&layout.socket).context("capability socket")?;
    let ticket = host.admit(&doc).map_err(|e| anyhow::anyhow!("admit legacy manifest: {e}"))?;
    if ticket.capability != legacy::LEGACY_ID {
        bail!("legacy_passthrough applies only to the capability {}", legacy::LEGACY_ID);
    }
    if config.legacy_passthrough {
        warn!(
            capability = legacy::LEGACY_ID,
            "TRANSITIONAL legacy_passthrough is on (removed at C1): legacy routes are auth:none at the edge, \
             authorization/cookie/proxy-authorization headers and the client address are forwarded, and the \
             Python controller authenticates every request"
        );
    }

    let backend = Arc::new(Mutex::new(ProcessBackend::new(config.stop_timeout())));
    let spec = worker_spec(&config, &layout, local_addr)?;
    let workload = WorkloadId::for_generation(&ticket.capability, ticket.generation)
        .map_err(|e| anyhow::anyhow!("workload id: {e}"))?;
    {
        let mut b = backend.lock().expect("backend lock");
        b.register_artifact(&digest, spec);
        b.prepare_launch(&workload, LaunchSecret { environment: host.launch_environment(&ticket) })
            .map_err(|e| anyhow::anyhow!("prepare launch: {e}"))?;
        // Started from this task's thread: see the launcher's PDEATHSIG note.
        let desired = desired_for(&ticket.capability, ticket.generation, &digest, DesiredPhase::Running, 1)
            .map_err(|e| anyhow::anyhow!("desired workload: {e}"))?;
        b.apply(&desired).map_err(|e| anyhow::anyhow!("start legacy worker: {e}"))?;
    }
    let stop_desired = desired_for(&ticket.capability, ticket.generation, &digest, DesiredPhase::Stopped, 2)
        .map_err(|e| anyhow::anyhow!("desired workload: {e}"))?;

    // Wait for register → health → serve, failing fast if the worker dies.
    let activation = {
        let activate = host.activate(&ticket);
        tokio::pin!(activate);
        loop {
            tokio::select! {
                r = &mut activate => break r,
                () = tokio::time::sleep(Duration::from_millis(250)) => {
                    if !worker_running(&backend, &workload) {
                        break Err(ozma_capability::fault::FaultError::new(
                            ozma_capability::fault::Fault::Unavailable,
                            "legacy worker exited before it served",
                        ).into());
                    }
                }
            }
        }
    };
    if let Err(e) = activation {
        stop_worker(&backend, &stop_desired).await;
        socket_task.abort();
        let _ = std::fs::remove_file(&layout.socket);
        bail!("legacy capability did not start: {e}");
    }
    info!(listen = %local_addr, generation = ticket.generation, "controller API serving through the legacy capability");

    let edge = ControllerEdge {
        edge: Edge::new(host.clone(), Arc::new(Anonymous)),
        legacy_passthrough: config.legacy_passthrough,
    };
    let (stop_tx, stop_rx) = watch::channel(false);
    let task = tokio::spawn(serve(ServeParts {
        listener,
        edge,
        host: host.clone(),
        backend,
        workload,
        stop_desired,
        stop: stop_rx,
        socket: layout.socket,
        socket_task,
    }));
    Ok(Controller {
        local_addr,
        host,
        stop: stop_tx,
        task,
    })
}

fn worker_spec(config: &Config, layout: &Layout, listen: SocketAddr) -> anyhow::Result<ProcessSpec> {
    let controller_dir = std::fs::canonicalize(&config.controller_dir)
        .with_context(|| format!("controller dir {}", config.controller_dir.display()))?;
    if config.legacy_asgi_app.is_none() && !controller_dir.join("main.py").is_file() {
        bail!("{} has no main.py", controller_dir.display());
    }
    let mut args: Vec<OsString> = vec![
        "-u".into(),
        layout.launcher.clone().into(),
        "--manifest".into(),
        layout.manifest.clone().into(),
        "--controller-dir".into(),
        controller_dir.clone().into(),
    ];
    if let Some(app) = &config.legacy_asgi_app {
        args.push("--asgi-app".into());
        args.push(app.into());
    }
    args.push("--".into());
    args.extend(config.controller_args.iter().map(OsString::from));
    let mut env: Vec<(OsString, OsString)> = vec![
        ("OZMA_API_HOST".into(), listen.ip().to_string().into()),
        ("OZMA_API_PORT".into(), listen.port().to_string().into()),
    ];
    if let Some(sdk) = &config.capability_sdk {
        let sdk = std::fs::canonicalize(sdk).with_context(|| format!("capability SDK {}", sdk.display()))?;
        let mut paths = vec![sdk];
        if let Some(existing) = std::env::var_os("PYTHONPATH") {
            paths.extend(std::env::split_paths(&existing));
        }
        env.push(("PYTHONPATH".into(), std::env::join_paths(paths)?));
    }
    Ok(ProcessSpec {
        program: config.python.clone(),
        args,
        cwd: Some(controller_dir),
        env,
    })
}

fn worker_running(backend: &Mutex<ProcessBackend>, id: &WorkloadId) -> bool {
    backend
        .lock()
        .expect("backend lock")
        .inspect(id)
        .is_ok_and(|o| o.phase == ObservedPhase::Running)
}

async fn stop_worker(backend: &Arc<Mutex<ProcessBackend>>, desired: &WorkloadDesired) {
    let backend = backend.clone();
    let desired = desired.clone();
    let r = tokio::task::spawn_blocking(move || backend.lock().expect("backend lock").apply(&desired)).await;
    match r {
        Ok(Ok(())) => {}
        Ok(Err(e)) => warn!(%e, "stopping the legacy worker failed"),
        Err(e) => warn!(%e, "stopping the legacy worker panicked"),
    }
}

struct ServeParts {
    listener: tokio::net::TcpListener,
    edge: ControllerEdge,
    host: Host,
    backend: Arc<Mutex<ProcessBackend>>,
    workload: WorkloadId,
    stop_desired: WorkloadDesired,
    stop: watch::Receiver<bool>,
    socket: PathBuf,
    socket_task: JoinHandle<()>,
}

/// How long open connections (WebSockets included) get after shutdown starts.
const HTTP_GRACE: Duration = Duration::from_secs(5);

async fn serve(parts: ServeParts) -> anyhow::Result<()> {
    let ServeParts {
        listener,
        edge,
        host,
        backend,
        workload,
        stop_desired,
        mut stop,
        socket,
        socket_task,
    } = parts;
    let (http_stop_tx, mut http_stop_rx) = watch::channel(false);
    let app = edge.router().into_make_service_with_connect_info::<ConnInfo>();
    let mut http = tokio::spawn(async move {
        // Responses go out as head and body writes; without TCP_NODELAY a
        // client's delayed ACK holds the body back about 40 ms.
        axum::serve(listener, app)
            .tcp_nodelay(true)
            .with_graceful_shutdown(async move {
                let _ = http_stop_rx.wait_for(|s| *s).await;
            })
            .await
    });

    // Run until asked to stop or the worker exits.
    let worker_failed = loop {
        tokio::select! {
            _ = stop.wait_for(|s| *s) => break false,
            r = &mut http => {
                error!(?r, "HTTP server stopped");
                break true;
            }
            () = tokio::time::sleep(Duration::from_millis(500)) => {
                if !worker_running(&backend, &workload) {
                    error!("legacy worker exited; the controller stops (B3 has no restart policy, B4 adds one)");
                    break true;
                }
            }
        }
    };

    info!("shutting down: closing the API, draining and unregistering the legacy capability");
    let _ = http_stop_tx.send(true);
    if !http.is_finished() && tokio::time::timeout(HTTP_GRACE, &mut http).await.is_err() {
        http.abort();
    }
    let unload_budget = Duration::from_millis(legacy::DRAIN_TIMEOUT_MS) + Duration::from_secs(10);
    match tokio::time::timeout(unload_budget, host.unload(legacy::LEGACY_ID)).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => warn!(%e, "unloading the legacy capability failed"),
        Err(_) => warn!("unloading the legacy capability timed out"),
    }
    stop_worker(&backend, &stop_desired).await;
    socket_task.abort();
    let _ = std::fs::remove_file(&socket);
    if worker_failed {
        bail!("legacy worker exited");
    }
    Ok(())
}
