// SPDX-License-Identifier: AGPL-3.0-only
//! Startup, serving and ordered shutdown.

use std::net::SocketAddr;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context};
use ozma_capability::edge::{Anonymous, Edge};
use ozma_capability::host::{Host, HostConfig, NoCoreService};
use ozma_capability::manifest::ManifestDocument;
use ozma_capability::signing::ManifestVerifier;
use ozma_capability_workload::supervisor::{InstanceState, Supervisor, SupervisorConfig};
use ozma_capability_workload::{LaunchRegistry, LaunchSpec, NativeConfig, NativeProcessBackend};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::{error, info, warn};

use crate::config::Config;
use crate::core_auth;
use crate::devkey::{ensure_private_dir, DevKey};
use crate::edge::{ConnInfo, ControllerEdge, CoreAuthEdge};
use crate::legacy;

/// Longest Unix socket path (`sun_path` is 108 bytes with the NUL).
const MAX_SOCKET_PATH: usize = 107;
/// How long open connections (WebSockets included) get after shutdown starts.
const HTTP_GRACE: Duration = Duration::from_secs(5);

/// A running controller core.
pub struct Controller {
    pub local_addr: SocketAddr,
    pub host: Host,
    pub supervisor: Supervisor,
    /// The legacy worker's stdout and stderr (appended by the supervisor).
    pub worker_log: PathBuf,
    stop: watch::Sender<bool>,
    task: JoinHandle<anyhow::Result<()>>,
}

impl Controller {
    /// Ask for an ordered shutdown and wait for it.
    pub async fn shutdown(self) -> anyhow::Result<()> {
        let _ = self.stop.send(true);
        self.task.await.context("controller task")?
    }

    /// Wait until the controller stops by itself (the supervisor gave up
    /// on the legacy worker) or `signal` resolves, then shut down in order.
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
    workloads: PathBuf,
}

impl Layout {
    fn new(state: &Path) -> anyhow::Result<Self> {
        ensure_private_dir(state)?;
        for d in ["keys", "legacy", "run", "workloads"] {
            ensure_private_dir(&state.join(d))?;
        }
        let socket = state.join("run").join("capability.sock");
        if socket.as_os_str().len() > MAX_SOCKET_PATH {
            bail!(
                "capability socket path {} is longer than {MAX_SOCKET_PATH} bytes; use a shorter --state-dir",
                socket.display()
            );
        }
        Ok(Self {
            keys: state.join("keys"),
            launcher: state.join("legacy").join(legacy::LAUNCHER_FILE),
            manifest: state.join("legacy").join("manifest.json"),
            socket,
            workloads: state.join("workloads"),
        })
    }

    fn worker_log(&self) -> PathBuf {
        ozma_capability_workload::logs::log_path(&self.workloads.join("logs"), legacy::LEGACY_ID)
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

/// Start the core: sign the legacy manifest, hand it to the supervisor
/// (admission, worker start, register → health → serve), then accept HTTP.
pub async fn start(config: Config) -> anyhow::Result<Controller> {
    config.validate()?;
    let layout = Layout::new(&config.state_dir)?;

    let key = DevKey::load_or_create(&layout.keys)?;
    warn!(
        key_id = %key.key_id, path = %key.path.display(), created = key.created,
        "DEVELOPMENT ONLY: the legacy manifest is signed with a local development key generated on first run \
         and trusted only by this core; production manifests are signed in the release step"
    );

    // The worker artifact: the embedded launcher, hashed into the manifest
    // and checked by the backend before every start.
    write_private(&layout.launcher, legacy::LAUNCHER_SOURCE.as_bytes())?;
    let digest = legacy::launcher_digest();

    // --core-auth: the core's auth state, before the worker reads users.json.
    let controller_dir = std::fs::canonicalize(&config.controller_dir)
        .with_context(|| format!("controller dir {}", config.controller_dir.display()))?;
    let core = if config.core_auth {
        Some(core_auth::setup(&controller_dir).context("core auth")?)
    } else {
        None
    };

    let mut doc = legacy::document(&digest, config.core_auth)?;
    let trusted = key.sign(&mut doc)?;
    let doc = ManifestDocument::from_value(doc.to_value()).map_err(|e| anyhow::anyhow!("signed manifest: {e}"))?;
    write_private(&layout.manifest, serde_json::to_vec_pretty(&doc.to_value())?.as_slice())?;
    if doc.manifest.id != legacy::LEGACY_ID {
        bail!("legacy_passthrough applies only to the capability {}", legacy::LEGACY_ID);
    }

    let verifier = ManifestVerifier::default_policy(&[trusted]).map_err(|e| anyhow::anyhow!("verifier: {e}"))?;
    let mut host_config = HostConfig::new(legacy::core_descriptor(config.core_auth));
    host_config.route_policy = legacy::route_policy(config.core_auth);
    host_config.connect_timeout = config.connect_timeout();
    let services = core.as_ref().map(|setup| Arc::new(core_auth::core_service(setup)));
    let core_service: Arc<dyn ozma_capability::host::CoreService> = match &services {
        Some(s) => s.clone(),
        None => Arc::new(NoCoreService),
    };
    let host = Host::new(host_config, verifier, core_service);
    if let Some(s) = &services {
        s.attach(&host);
    }

    // Bind first, so a busy port fails before the controller starts. The
    // listener accepts nothing until the legacy capability serves; clients
    // wait in the backlog as they did while main.py started.
    let listener = tokio::net::TcpListener::bind(config.listen)
        .await
        .with_context(|| format!("bind {}", config.listen))?;
    let local_addr = listener.local_addr()?;
    let socket_task = host.serve_unix(&layout.socket).context("capability socket")?;

    if config.legacy_passthrough() {
        warn!(
            capability = legacy::LEGACY_ID,
            "TRANSITIONAL credential pass-through (no --core-auth): legacy routes are auth:none at the edge, \
             authorization/cookie/proxy-authorization headers and the client address are forwarded, and the \
             Python controller authenticates every request"
        );
    } else {
        warn!(
            capability = legacy::LEGACY_ID,
            auth_enabled = core.as_ref().is_some_and(|c| c.auth.enabled()),
            "EXPERIMENTAL --core-auth: the core authenticates every request and forwards principal and scopes; \
             the legacy launcher maps them onto the Python controller's auth context"
        );
    }

    // B4's supervisor owns the worker: single-owner journal, start barrier,
    // fencing before any restart, restart budget.
    let mut registry = LaunchRegistry::new();
    registry
        .register(worker_spec(&config, &layout, local_addr, &digest, core.as_ref().map_or(&[][..], |c| &c.worker_env))?)
        .map_err(|e| anyhow::anyhow!("launch spec: {e}"))?;
    let mut native = NativeConfig::new(&layout.workloads);
    native.stop_grace = config.stop_timeout();
    let backend =
        NativeProcessBackend::open(native, registry).map_err(|e| anyhow::anyhow!("workload backend: {e}"))?;
    let supervisor = Supervisor::new(host.clone(), backend, SupervisorConfig::default());
    let legacy_routes = doc.manifest.routes.clone();
    let started = supervisor.start(doc).await;
    let status = match started {
        Ok(s) if s.state == InstanceState::Running => s,
        other => {
            let reason = match &other {
                Ok(s) => format!("{:?}: {}", s.state, s.reason.clone().unwrap_or_default()),
                Err(e) => e.to_string(),
            };
            let _ = supervisor.stop(legacy::LEGACY_ID).await;
            socket_task.abort();
            let _ = std::fs::remove_file(&layout.socket);
            bail!(
                "legacy capability did not start: {reason} (worker log: {})",
                layout.worker_log().display()
            );
        }
    };
    if let Err(e) = supervisor.fence_unclaimed().await {
        warn!(%e, "fencing unclaimed workloads failed");
    }
    info!(
        listen = %local_addr, generation = ?status.generation, pid = ?status.pid, adopted = status.adopted,
        log = %layout.worker_log().display(), "controller API serving through the legacy capability"
    );

    let edge = match &core {
        None => ControllerEdge {
            edge: Edge::new(host.clone(), Arc::new(Anonymous)),
            legacy_passthrough: true,
            core_auth: None,
        },
        Some(setup) => {
            let (core_router, local_login) = core_auth::routers(setup, &host);
            let authenticator = ozma_controller_auth::CoreAuthenticator(setup.auth.clone());
            let prepare = ozma_controller_auth::edge::CoreEdge::new(
                setup.auth.clone(),
                ozma_controller_auth::legacy_policy::routes(legacy::ROUTE_TIMEOUT_MS),
                legacy_routes,
            );
            ControllerEdge {
                edge: Edge::new(host.clone(), Arc::new(authenticator)).with_core(core_router),
                legacy_passthrough: false,
                core_auth: Some(CoreAuthEdge { prepare, local_login }),
            }
        }
    };
    let (stop_tx, stop_rx) = watch::channel(false);
    let task = tokio::spawn(serve(ServeParts {
        listener,
        edge,
        supervisor: supervisor.clone(),
        stop: stop_rx,
        socket: layout.socket.clone(),
        socket_task,
    }));
    Ok(Controller {
        local_addr,
        host,
        supervisor,
        worker_log: layout.worker_log(),
        stop: stop_tx,
        task,
    })
}

fn worker_spec(
    config: &Config,
    layout: &Layout,
    listen: SocketAddr,
    digest: &str,
    extra_env: &[(String, String)],
) -> anyhow::Result<LaunchSpec> {
    let controller_dir = std::fs::canonicalize(&config.controller_dir)
        .with_context(|| format!("controller dir {}", config.controller_dir.display()))?;
    if config.legacy_asgi_app.is_none() && !controller_dir.join("main.py").is_file() {
        bail!("{} has no main.py", controller_dir.display());
    }
    let python = resolve_program(&config.python)?;
    let utf8 = |p: &Path| {
        p.to_str()
            .map(str::to_string)
            .ok_or_else(|| anyhow::anyhow!("{} is not UTF-8", p.display()))
    };
    let mut spec = LaunchSpec::new(digest, &python, &layout.launcher)
        .arg("-u")
        .arg(utf8(&layout.launcher)?)
        .arg("--manifest")
        .arg(utf8(&layout.manifest)?)
        .arg("--controller-dir")
        .arg(utf8(&controller_dir)?);
    if let Some(app) = &config.legacy_asgi_app {
        spec = spec.arg("--asgi-app").arg(app.as_str());
    }
    if config.core_auth {
        spec = spec.arg("--core-auth");
    }
    spec = spec.arg("--");
    for a in &config.controller_args {
        spec = spec.arg(a.as_str());
    }
    spec.working_dir = Some(controller_dir);
    // main.py takes its configuration from the environment (OZMA_*, HOME,
    // XDG_*, PYTHON*), so the legacy worker gets the core's whole
    // environment, as it had when started directly. The backend never
    // copies OZMA_CAPABILITY_* and adds the launch secret itself.
    spec.env_allow = Some(std::env::vars().map(|(k, _)| k).filter(|k| valid_env_name(k)).collect());
    spec = spec
        .env("OZMA_API_HOST", listen.ip().to_string())
        .env("OZMA_API_PORT", listen.port().to_string());
    for (k, v) in extra_env {
        spec = spec.env(k.as_str(), v.as_str());
    }
    if let Some(sdk) = &config.capability_sdk {
        let sdk = std::fs::canonicalize(sdk).with_context(|| format!("capability SDK {}", sdk.display()))?;
        let mut paths = vec![sdk];
        if let Some(existing) = std::env::var_os("PYTHONPATH") {
            paths.extend(std::env::split_paths(&existing));
        }
        let joined = std::env::join_paths(paths)?;
        let joined = joined.to_str().ok_or_else(|| anyhow::anyhow!("PYTHONPATH is not UTF-8"))?;
        spec = spec.env("PYTHONPATH", joined);
    }
    Ok(spec)
}

fn valid_env_name(k: &str) -> bool {
    !k.is_empty()
        && k.len() <= 256
        && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !k.as_bytes()[0].is_ascii_digit()
        && !k.starts_with("OZMA_CAPABILITY_")
}

/// An absolute program path: as given, relative to the working directory,
/// or found on `PATH`.
fn resolve_program(program: &Path) -> anyhow::Result<PathBuf> {
    if program.is_absolute() {
        return Ok(program.to_path_buf());
    }
    if program.components().count() > 1 {
        return std::fs::canonicalize(program).with_context(|| format!("python {}", program.display()));
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|d| d.join(program))
        .find(|p| p.is_file())
        .ok_or_else(|| anyhow::anyhow!("{} not found on PATH", program.display()))
}

struct ServeParts {
    listener: tokio::net::TcpListener,
    edge: ControllerEdge,
    supervisor: Supervisor,
    stop: watch::Receiver<bool>,
    socket: PathBuf,
    socket_task: JoinHandle<()>,
}

async fn serve(parts: ServeParts) -> anyhow::Result<()> {
    let ServeParts {
        listener,
        edge,
        supervisor,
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

    // Run until asked to stop, or until the supervisor gives up on the
    // worker (restart budget spent, or a worker it cannot prove gone).
    // Restarts within the budget are the supervisor's; routes answer 503
    // meanwhile.
    let mut status = supervisor
        .watch(legacy::LEGACY_ID)
        .context("legacy capability is not supervised")?;
    let worker_failed = loop {
        tokio::select! {
            _ = stop.wait_for(|s| *s) => break false,
            r = &mut http => {
                error!(?r, "HTTP server stopped");
                break true;
            }
            changed = status.changed() => {
                let s = status.borrow_and_update().clone();
                if changed.is_err() || matches!(s.state, InstanceState::Failed | InstanceState::Lost | InstanceState::Stopped) {
                    error!(state = ?s.state, reason = ?s.reason, "the legacy worker cannot be served; the controller stops");
                    break true;
                }
                info!(state = ?s.state, generation = ?s.generation, restarts = s.restarts, "legacy worker");
            }
        }
    };

    info!("shutting down: closing the API, draining and unregistering the legacy capability");
    let _ = http_stop_tx.send(true);
    if !http.is_finished() && tokio::time::timeout(HTTP_GRACE, &mut http).await.is_err() {
        http.abort();
    }
    // Drain, unregister, SIGTERM (main.py runs its shutdown), SIGKILL after
    // the stop timeout, confirmed exit.
    let budget = Duration::from_millis(legacy::DRAIN_TIMEOUT_MS) + Duration::from_secs(60);
    match tokio::time::timeout(budget, supervisor.stop(legacy::LEGACY_ID)).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => warn!(%e, "stopping the legacy capability failed"),
        Err(_) => warn!("stopping the legacy capability timed out"),
    }
    socket_task.abort();
    let _ = std::fs::remove_file(&socket);
    if worker_failed {
        bail!("legacy worker could not be served");
    }
    Ok(())
}
