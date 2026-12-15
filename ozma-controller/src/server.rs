// SPDX-License-Identifier: AGPL-3.0-only
//! Startup, serving and ordered shutdown.

use std::net::SocketAddr;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context};
use sha2::{Digest, Sha256};
use ozma_capability::edge::{Anonymous, Edge};
use ozma_capability::host::{Host, HostConfig, NoCoreService};
use ozma_capability::manifest::ManifestDocument;
use ozma_capability::signing::ManifestVerifier;
use ozma_capability_workload::supervisor::{InstanceState, Supervisor, SupervisorConfig};
use ozma_capability_workload::{LaunchRegistry, LaunchSpec, NativeConfig, NativeProcessBackend};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::{error, info, warn};

use crate::config::{Config, CoreConfig};
use crate::devkey::{ensure_private_dir, DevKey};
use crate::edge::{ConnInfo, ControllerEdge, GridEdge};
use crate::grid::{GridManager, GridParts, GridRoutes, Implementation, RustMode};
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
    /// Grid selection (P1).
    pub grid: Arc<GridManager>,
    core_config: Option<PathBuf>,
    split_auth: bool,
    stop: watch::Sender<bool>,
    task: JoinHandle<anyhow::Result<()>>,
}

/// Re-reads the core-local configuration and applies `grid.implementation`.
#[derive(Clone)]
pub struct ReloadHandle {
    grid: Arc<GridManager>,
    path: Option<PathBuf>,
    auth: bool,
}

impl ReloadHandle {
    pub async fn reload(&self) -> anyhow::Result<crate::grid::SwitchReport> {
        let config = CoreConfig::load(self.path.as_deref())?;
        if config.grid.implementation != Implementation::Legacy && !self.auth {
            bail!("grid.implementation={} needs auth.legacy_jwt, configured at start", config.grid.implementation);
        }
        info!(implementation = %config.grid.implementation, "core config reloaded");
        self.grid.switch(config.grid.implementation).await
    }
}

impl Controller {
    /// A handle that applies a changed core config (SIGHUP).
    pub fn reload_handle(&self) -> ReloadHandle {
        ReloadHandle {
            grid: self.grid.clone(),
            path: self.core_config.clone(),
            auth: self.split_auth,
        }
    }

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
    grid: PathBuf,
    keys: PathBuf,
    launcher: PathBuf,
    manifest: PathBuf,
    socket: PathBuf,
    workloads: PathBuf,
}

impl Layout {
    fn new(state: &Path) -> anyhow::Result<Self> {
        ensure_private_dir(state)?;
        for d in ["keys", "legacy", "run", "workloads", "grid"] {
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
            grid: state.join("grid"),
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
    let core_config = CoreConfig::load(config.core_config.as_deref())?;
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
    let mut doc = legacy::document(&digest)?;
    let trusted = key.sign(&mut doc)?;
    let doc = ManifestDocument::from_value(doc.to_value()).map_err(|e| anyhow::anyhow!("signed manifest: {e}"))?;
    write_private(&layout.manifest, serde_json::to_vec_pretty(&doc.to_value())?.as_slice())?;
    if doc.manifest.id != legacy::LEGACY_ID {
        bail!("legacy_passthrough applies only to the capability {}", legacy::LEGACY_ID);
    }

    // Grid (P1): the manifests of the startable implementations, signed
    // with the same development key, and the leases the core grants.
    let grid_plan = GridPlan::prepare(&config, &core_config, &layout, &key)?;

    let verifier = ManifestVerifier::default_policy(&[trusted]).map_err(|e| anyhow::anyhow!("verifier: {e}"))?;
    let mut host_config = HostConfig::new(legacy::core_descriptor());
    host_config.route_policy = legacy::route_policy();
    host_config.connect_timeout = config.connect_timeout();
    let core_service = crate::core_service::ControllerCore {
        settings: grid_plan.core_settings(),
    };
    let host = Host::new(host_config, verifier, Arc::new(core_service));
    let _ = NoCoreService;

    // Bind first, so a busy port fails before the controller starts. The
    // listener accepts nothing until the legacy capability serves; clients
    // wait in the backlog as they did while main.py started.
    let listener = tokio::net::TcpListener::bind(config.listen)
        .await
        .with_context(|| format!("bind {}", config.listen))?;
    let local_addr = listener.local_addr()?;
    let socket_task = host.serve_unix(&layout.socket).context("capability socket")?;

    if config.legacy_passthrough {
        warn!(
            capability = legacy::LEGACY_ID,
            "TRANSITIONAL legacy_passthrough is on (removed at C1): legacy routes are auth:none at the edge, \
             authorization/cookie/proxy-authorization headers and the client address are forwarded, and the \
             Python controller authenticates every request"
        );
    }

    // B4's supervisor owns the worker: single-owner journal, start barrier,
    // fencing before any restart, restart budget.
    let mut registry = LaunchRegistry::new();
    registry
        .register(worker_spec(&config, &layout, local_addr, &digest)?)
        .map_err(|e| anyhow::anyhow!("launch spec: {e}"))?;
    for spec in grid_plan.specs.iter().cloned() {
        registry.register(spec).map_err(|e| anyhow::anyhow!("grid launch spec: {e}"))?;
    }
    let mut native = NativeConfig::new(&layout.workloads);
    native.stop_grace = config.stop_timeout();
    let backend =
        NativeProcessBackend::open(native, registry).map_err(|e| anyhow::anyhow!("workload backend: {e}"))?;
    let supervisor = Supervisor::new(host.clone(), backend, SupervisorConfig::default());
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
    let gate = Arc::new(crate::grid::GridGate::default());
    let grid = GridManager::new(GridParts {
        host: host.clone(),
        supervisor: supervisor.clone(),
        gate: gate.clone(),
        settings: core_config.grid.clone(),
        storage: grid_plan.storage.clone(),
        state_dir: layout.grid.clone(),
        python_doc: grid_plan.python_doc.clone(),
        rust_doc: grid_plan.rust_doc.clone(),
        leases: grid_plan.leases.clone(),
    })?;
    // Grid publishes no topics (manifest `events.publish` is empty; the host
    // refuses any other publish). A core-local subscriber logs anything that
    // still appears on the bus under the grid's namespace, for the P1 gate.
    let mut grid_events = host.subscribe_local(
        ozma_capability::manifest::TopicRef {
            topic: "org.ozma.controller.grid.*".into(),
            major: 1,
        },
        64,
    );
    tokio::spawn(async move {
        while let Some(e) = grid_events.recv().await {
            info!(target: "ozma_controller::audit", topic = %e.topic, major = e.major, "grid core-bus event");
        }
    });
    if let Err(e) = grid.start(core_config.grid.implementation).await {
        let _ = supervisor.stop(legacy::LEGACY_ID).await;
        socket_task.abort();
        let _ = std::fs::remove_file(&layout.socket);
        bail!("grid ({}) did not start: {e:#}", core_config.grid.implementation);
    }
    if let Err(e) = supervisor.fence_unclaimed().await {
        warn!(%e, "fencing unclaimed workloads failed");
    }
    info!(
        listen = %local_addr, generation = ?status.generation, pid = ?status.pid, adopted = status.adopted,
        log = %layout.worker_log().display(), "controller API serving through the legacy capability"
    );

    let split_auth = grid_plan.auth.is_some();
    let auth: Arc<dyn ozma_capability::edge::Authenticator> = match &grid_plan.auth {
        Some(a) => Arc::new(a.clone()),
        None => Arc::new(Anonymous),
    };
    let edge = ControllerEdge {
        edge: Edge::new(host.clone(), auth.clone()),
        legacy_passthrough: config.legacy_passthrough,
        grid: Some(GridEdge {
            routes: Arc::new(grid_plan.routes.clone()),
            gate,
            auth,
            legacy_error_bodies: core_config.legacy_error_bodies,
        }),
    };
    let (stop_tx, stop_rx) = watch::channel(false);
    let task = tokio::spawn(serve(ServeParts {
        listener,
        edge,
        supervisor: supervisor.clone(),
        grid: grid.clone(),
        stop: stop_rx,
        socket: layout.socket.clone(),
        socket_task,
    }));
    Ok(Controller {
        local_addr,
        host,
        supervisor,
        worker_log: layout.worker_log(),
        grid,
        core_config: config.core_config.clone(),
        split_auth,
        stop: stop_tx,
        task,
    })
}

fn worker_spec(config: &Config, layout: &Layout, listen: SocketAddr, digest: &str) -> anyhow::Result<LaunchSpec> {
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

/// Everything grid needs that is prepared before the host starts.
struct GridPlan {
    storage: PathBuf,
    python_doc: Option<ManifestDocument>,
    rust_doc: Option<ManifestDocument>,
    specs: Vec<LaunchSpec>,
    leases: ozma_grid::LeaseGrant,
    routes: GridRoutes,
    auth: Option<crate::auth::LegacyJwt>,
    setting_names: Vec<String>,
    setting_values: std::collections::BTreeMap<String, serde_json::Value>,
}

/// Environment the grid workers get besides their fixed variables.
const GRID_ENV_ALLOW: [&str; 9] = ["PATH", "LANG", "LC_ALL", "TZ", "HOME", "PYTHONUSERBASE", "PYTHONHASHSEED", "RUST_LOG", "NO_COLOR"];

impl GridPlan {
    fn prepare(config: &Config, core: &CoreConfig, layout: &Layout, key: &DevKey) -> anyhow::Result<Self> {
        use crate::grid::{document, lease_grant, manifest_for};
        let settings = &core.grid;
        let controller_dir = std::fs::canonicalize(&config.controller_dir)
            .with_context(|| format!("controller dir {}", config.controller_dir.display()))?;
        // Default: where main.py keeps it (controller/grid_data), so the
        // legacy, Python and Rust grids share the existing state. Without
        // main.py (`--legacy-asgi-app`), under the core's state directory.
        let storage = match &settings.storage {
            Some(p) => p.clone(),
            None if config.legacy_asgi_app.is_none() => controller_dir.join("grid_data"),
            None => layout.grid.join("storage"),
        };
        let reference = document(manifest_for(Implementation::Rust, RustMode::Process, None)?)?;
        let leases = lease_grant(&reference.manifest, settings, &storage);
        let leases_json = serde_json::to_string(&leases)?;
        let legacy_doc = legacy::document(&legacy::launcher_digest())?;
        let routes = GridRoutes::new(Arc::new(reference.manifest.clone()), Arc::new(legacy_doc.manifest));
        let sign = |m: serde_json::Value, name: &str| -> anyhow::Result<(ManifestDocument, PathBuf)> {
            let mut doc = document(m)?;
            key.sign(&mut doc)?;
            let doc = ManifestDocument::from_value(doc.to_value()).map_err(|e| anyhow::anyhow!("signed grid manifest: {e}"))?;
            let path = layout.grid.join(name);
            write_private(&path, serde_json::to_vec_pretty(&doc.to_value())?.as_slice())?;
            Ok((doc, path))
        };
        let utf8 = |p: &Path| p.to_str().map(str::to_string).ok_or_else(|| anyhow::anyhow!("{} is not UTF-8", p.display()));
        let allow = || -> Option<std::collections::BTreeSet<String>> { Some(GRID_ENV_ALLOW.iter().map(|s| s.to_string()).collect()) };
        let mut specs = Vec::new();

        // Python worker (S-grid): controller/grid.py through the B2 SDK.
        let grid_dir = std::fs::canonicalize(settings.controller_dir.as_deref().unwrap_or(&config.controller_dir))?;
        let python_doc = if grid_dir.join("grid.py").is_file() {
            let script = layout.grid.join(crate::grid::PYTHON_WORKER_FILE);
            write_private(&script, crate::grid::PYTHON_WORKER_SOURCE.as_bytes())?;
            let digest = crate::devkey::hex(&Sha256::digest(crate::grid::PYTHON_WORKER_SOURCE.as_bytes()));
            let (doc, path) = sign(manifest_for(Implementation::Python, RustMode::Process, Some(&digest))?, "manifest-python.json")?;
            let python = resolve_program(settings.python.as_deref().unwrap_or(&config.python))?;
            let mut spec = LaunchSpec::new(&digest, &python, &script)
                .arg("-u")
                .arg(utf8(&script)?)
                .arg("--manifest")
                .arg(utf8(&path)?)
                .arg("--controller-dir")
                .arg(utf8(&grid_dir)?)
                .env(ozma_grid::leases::LEASES_ENV, leases_json.as_str())
                // Never write bytecode next to the controller's grid.py.
                .env("PYTHONDONTWRITEBYTECODE", "1");
            if let Some(sdk) = &config.capability_sdk {
                let sdk = std::fs::canonicalize(sdk)?;
                spec = spec.env("PYTHONPATH", utf8(&sdk)?);
            }
            spec.env_allow = allow();
            specs.push(spec);
            Some(doc)
        } else {
            warn!(dir = %grid_dir.display(), "no grid.py: the python grid implementation is unavailable");
            None
        };

        // Rust worker (R-grid.impl).
        let rust_doc = match settings.rust_mode {
            RustMode::InProcess => Some(sign(manifest_for(Implementation::Rust, RustMode::InProcess, None)?, "manifest-rust.json")?.0),
            RustMode::Process => {
                let binary = match &settings.rust_worker {
                    Some(p) => p.clone(),
                    None => std::env::current_exe()?
                        .parent()
                        .map(|d| d.join(crate::grid::RUST_WORKER_FILE))
                        .unwrap_or_default(),
                };
                if binary.is_file() {
                    let binary = std::fs::canonicalize(&binary)?;
                    let digest = crate::devkey::hex(&Sha256::digest(std::fs::read(&binary)?));
                    let (doc, path) = sign(manifest_for(Implementation::Rust, RustMode::Process, Some(&digest))?, "manifest-rust.json")?;
                    let mut spec = LaunchSpec::new(&digest, &binary, &binary)
                        .arg("--manifest")
                        .arg(utf8(&path)?)
                        .arg("--holder")
                        .arg("rust")
                        .env(ozma_grid::leases::LEASES_ENV, leases_json.as_str());
                    spec.env_allow = allow();
                    specs.push(spec);
                    Some(doc)
                } else {
                    warn!(binary = %binary.display(), "no Rust grid worker: the rust grid implementation is unavailable");
                    None
                }
            }
        };

        let auth = core.auth.legacy_jwt.as_ref().map(crate::auth::LegacyJwt::from_config).transpose()?;
        if auth.is_none() && settings.implementation != Implementation::Legacy {
            bail!(
                "grid.implementation={} needs auth.legacy_jwt in the core config: until C1 the edge authenticates \
                 split-out routes with the legacy controller's JWT rules",
                settings.implementation
            );
        }
        let setting_names = reference
            .manifest
            .resources
            .iter()
            .filter(|r| r.kind == ozma_capability::manifest::LeaseKind::Setting)
            .map(|r| r.name.clone())
            .collect();
        Ok(Self {
            storage,
            python_doc,
            rust_doc,
            specs,
            leases,
            routes,
            auth,
            setting_names,
            setting_values: settings.settings.clone(),
        })
    }

    fn core_settings(&self) -> crate::core_service::Settings {
        let mut s = crate::core_service::Settings::default();
        s.leases.insert(crate::grid::GRID_ID.into(), self.setting_names.clone());
        s.values = self.setting_values.clone();
        s
    }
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
    grid: Arc<GridManager>,
    stop: watch::Receiver<bool>,
    socket: PathBuf,
    socket_task: JoinHandle<()>,
}

async fn serve(parts: ServeParts) -> anyhow::Result<()> {
    let ServeParts {
        listener,
        edge,
        supervisor,
        grid,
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
    let mut legacy_generation = status.borrow().generation;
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
                if s.state == InstanceState::Running && s.generation != legacy_generation {
                    legacy_generation = s.generation;
                    let grid = grid.clone();
                    tokio::spawn(async move { grid.legacy_restarted().await });
                }
            }
        }
    };

    info!("shutting down: closing the API, draining and unregistering the legacy capability");
    let _ = http_stop_tx.send(true);
    if !http.is_finished() && tokio::time::timeout(HTTP_GRACE, &mut http).await.is_err() {
        http.abort();
    }
    grid.shutdown().await;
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
