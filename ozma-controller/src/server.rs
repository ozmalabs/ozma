// SPDX-License-Identifier: AGPL-3.0-only
//! Startup, serving and ordered shutdown.

use std::net::SocketAddr;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use std::collections::BTreeMap;

use anyhow::{bail, Context};
use ozma_capability::edge::{Blocking, Edge};
use ozma_capability::host::{Host, HostConfig};
use ozma_capability::leases::LeaseTable;
use ozma_capability::manifest::{LeaseKind, ManifestDocument};
use ozma_capability::signing::ManifestVerifier;
use ozma_capability_workload::supervisor::{InstanceState, Supervisor, SupervisorConfig};
use ozma_capability_workload::{LaunchRegistry, LaunchSpec, NativeConfig, NativeProcessBackend};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::{error, info, warn};

use crate::catalog::{Descriptor, CATALOG};
use crate::config::{Config, CoreConfig};
use crate::core_auth;
use crate::delivery::PlannedLease;
use crate::devkey::{ensure_private_dir, DevKey};
use crate::edge::{ConnInfo, ControllerEdge, CoreAuthEdge, SplitEdge};
use crate::legacy;
use crate::selection::{CapabilityManager, CapabilitySettings, Gate, Implementation, ManagerParts, RouteTable, SwitchReport};

/// Longest Unix socket path (`sun_path` is 108 bytes with the NUL).
const MAX_SOCKET_PATH: usize = 107;
/// How long open connections (WebSockets included) get after shutdown starts.
const HTTP_GRACE: Duration = Duration::from_secs(5);

/// A running controller core.
pub struct Controller {
    #[cfg(test)]
    focus: Arc<ozma_controller_core::focus::FocusOwner>,
    pub local_addr: SocketAddr,
    pub host: Host,
    pub supervisor: Supervisor,
    /// The legacy worker's stdout and stderr (appended by the supervisor).
    pub worker_log: PathBuf,
    /// Selection per catalog capability (B6).
    pub managers: BTreeMap<String, Arc<CapabilityManager>>,
    /// The host lease table.
    pub leases: LeaseTable,
    core_config: Option<PathBuf>,
    stop: watch::Sender<bool>,
    task: JoinHandle<anyhow::Result<()>>,
}

/// What a reload changed: per capability whose implementation changed.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct ReloadReport {
    pub switches: BTreeMap<String, SwitchReport>,
}

/// Re-reads the core-local configuration and applies
/// `capabilities.<id>.implementation`.
#[derive(Clone)]
pub struct ReloadHandle {
    managers: BTreeMap<String, Arc<CapabilityManager>>,
    path: Option<PathBuf>,
}

impl ReloadHandle {
    /// Switch every capability whose implementation changed, one after
    /// another (each with its own gate; the others keep serving).
    pub async fn reload(&self) -> anyhow::Result<ReloadReport> {
        let config = CoreConfig::load(self.path.as_deref())?;
        let mut report = ReloadReport::default();
        let mut first_error = None;
        for (id, manager) in &self.managers {
            let to = config.capability(id).implementation;
            if manager.current().await == Some(to) {
                continue;
            }
            info!(capability = %id, implementation = %to, "core config reloaded");
            match manager.switch(to).await {
                Ok(r) => {
                    report.switches.insert(id.clone(), r);
                }
                Err(e) => {
                    error!(capability = %id, "switch failed: {e:#}");
                    first_error.get_or_insert(e);
                }
            }
        }
        match first_error {
            Some(e) => Err(e),
            None => Ok(report),
        }
    }
}

impl Controller {
    /// A handle that applies a changed core config (SIGHUP).
    pub fn reload_handle(&self) -> ReloadHandle {
        ReloadHandle {
            managers: self.managers.clone(),
            path: self.core_config.clone(),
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
    state: PathBuf,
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
        // One directory per catalog capability: signed manifests, worker
        // scripts, the owner journal.
        for d in &CATALOG {
            ensure_private_dir(&state.join(d.id))?;
        }
        let socket = state.join("run").join("capability.sock");
        if socket.as_os_str().len() > MAX_SOCKET_PATH {
            bail!(
                "capability socket path {} is longer than {MAX_SOCKET_PATH} bytes; use a shorter --state-dir",
                socket.display()
            );
        }
        Ok(Self {
            state: state.to_path_buf(),
            keys: state.join("keys"),
            launcher: state.join("legacy").join(legacy::LAUNCHER_FILE),
            manifest: state.join("legacy").join("manifest.json"),
            socket,
            workloads: state.join("workloads"),
        })
    }

    fn capability(&self, id: &str) -> PathBuf {
        self.state.join(id)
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

    // The core's state before the worker reads users.json or node tokens:
    // auth (C1), the key store (C4, C4.1), the node registry and focus (C2,
    // C3). The host is built later; core events wait for it.
    let controller_dir = std::fs::canonicalize(&config.controller_dir)
        .with_context(|| format!("controller dir {}", config.controller_dir.display()))?;
    let host_cell = Arc::new(std::sync::OnceLock::new());
    let core = core_auth::setup(core_auth::SetupPaths {
        controller_dir: &controller_dir,
        state_dir: &layout.state,
        legacy_plain_tokens: config.legacy_node_tokens,
        host: host_cell.clone(),
    })
    .context("core state")?;

    // The node gateway (C7, egress profile `core-node-gateway`) listens
    // before the lease plans resolve that profile to its address.
    let node_access = crate::node_gateway::NodeAccess::new(core.nodes.registry.clone(), host_cell.clone())?;
    node_access.serve_gateway(0).await.context("node gateway")?;

    let mut doc = legacy::document(&digest)?;
    let trusted = key.sign(&mut doc)?;
    let doc = ManifestDocument::from_value(doc.to_value()).map_err(|e| anyhow::anyhow!("signed manifest: {e}"))?;
    write_private(&layout.manifest, serde_json::to_vec_pretty(&doc.to_value())?.as_slice())?;
    if doc.manifest.id != legacy::LEGACY_ID {
        bail!("the legacy manifest must have the ID {}", legacy::LEGACY_ID);
    }

    // Catalog capabilities (B6): the manifests of the startable
    // implementations, signed with the same development key, and the
    // leases the core grants.
    let mut plans = Vec::new();
    for d in &CATALOG {
        plans.push(CapabilityPlan::prepare(&config, &core_config, &layout, &key, d)?);
    }
    // Split-out routes are authenticated by the core (C1), like every other
    // route. B6's legacy JWT shim (`auth.legacy_jwt`) is still parsed, so a
    // broken entry fails as before, but no longer used.
    if core_config.auth.legacy_jwt.as_ref().map(crate::auth::LegacyJwt::from_config).transpose()?.is_some() {
        warn!("auth.legacy_jwt in the core config is ignored: the core authenticates split-out routes (C1)");
    }

    let verifier = ManifestVerifier::default_policy(&[trusted]).map_err(|e| anyhow::anyhow!("verifier: {e}"))?;
    let mut host_config = HostConfig::new(legacy::core_descriptor());
    host_config.route_policy = legacy::route_policy();
    host_config.connect_timeout = config.connect_timeout();
    // Lease grants: the managers grant in the shared table; the host
    // delivers the records in `register` on 1.1 connections.
    let table = LeaseTable::new();
    let lease_provider = crate::delivery::ControllerLeases::new(table.clone());
    for p in &plans {
        lease_provider.set_plan(p.id, p.leases.clone(), p.settings.lease_delivery);
    }
    host_config.leases = Arc::new(lease_provider);
    // After a restart, workers that kept running reconnect with readmit;
    // hold their hellos until the supervisor has readmitted them.
    host_config.readmission_window = config.connect_timeout();
    // The legacy capability still sets the Python IdP's session cookies
    // (social login stays in Python, C1), so its `set-cookie` headers are
    // forwarded. Core-local; the edge credential pass-through is gone and
    // the core removes the WebSocket `token` parameter itself.
    host_config.legacy_passthrough.insert(legacy::LEGACY_ID.to_string());
    // Edge forwards (`ozma-node-forward` answers, ABI 1.2) fetch the node
    // through the core's node-credential handles (C7).
    host_config.node_forwarder = Some(node_access.clone());
    // The controller serves plain http (a LAN appliance): routes local
    // policy lists under set_cookie_insecure may set cookies without
    // Secure (revision 5). `browser_session: optional` routes (ABI 1.4)
    // read C1's session store.
    host_config.plain_http = true;
    host_config.session_store = Some(Arc::new(crate::browser_session::CoreSessions(core.auth.clone())));
    // The core's methods (C7): settings (persistent, with the legacy
    // sources and the core-local plan values read through), extensions,
    // resources, audit, registry and info, then auth, key store, nodes and
    // focus.
    let mut plan_leases = BTreeMap::new();
    let mut plan_settings = BTreeMap::new();
    for p in &plans {
        plan_leases.insert(p.id.to_string(), p.setting_names.iter().map(|n| (n.clone(), false)).collect::<Vec<_>>());
        plan_settings.extend(p.settings.settings.clone());
    }
    let core_service = crate::core_service::ControllerCore::build(crate::core_service::CoreParts {
        setup: &core,
        host: host_cell.clone(),
        state_dir: &layout.state,
        controller_dir: &controller_dir,
        plan_settings,
        plan_leases,
        nodes: node_access.clone(),
        api_port: Some(config.listen.port()),
        host_routes: core_config.host_routes.clone(),
    })
    .context("core services")?;
    let extensions = core_service.extensions.clone();
    let host = Host::new(host_config, verifier, core_service.clone());
    let _ = host_cell.set(host.clone());
    core_service.attach(&host);
    // C8: the host's mDNS in the core; the legacy worker then runs none.
    let mdns = if config.core_mdns {
        let settings = crate::core_mdns::MdnsSettings::from_env(config.listen.port())?;
        let m = crate::core_mdns::CoreMdns::start(settings, core.nodes.registry.clone(), core.keys.clone(), host_cell.clone()).await?;
        let _ = core_service.mdns.set(m.clone());
        Some(m)
    } else {
        None
    };

    // Bind first, so a busy port fails before the controller starts. The
    // listener accepts nothing until the legacy capability serves; clients
    // wait in the backlog as they did while main.py started.
    let listener = tokio::net::TcpListener::bind(config.listen)
        .await
        .with_context(|| format!("bind {}", config.listen))?;
    let local_addr = listener.local_addr()?;
    let socket_task = host.serve_unix(&layout.socket).context("capability socket")?;

    info!(
        capability = legacy::LEGACY_ID,
        auth_enabled = core.auth.enabled(),
        "the core authenticates every request and forwards principal, scopes and auth_method; the core serves \
         auth, users, nodes, tokens and focus, and the legacy launcher maps main.py's node registry onto the core"
    );

    // B4's supervisor owns the workers: single-owner journal, start
    // barrier, fencing before any restart, restart budget.
    let mut registry = LaunchRegistry::new();
    registry
        .register(worker_spec(&config, &layout, local_addr, &digest, &core.worker_env, mdns.is_some())?)
        .map_err(|e| anyhow::anyhow!("launch spec: {e}"))?;
    for p in &plans {
        for spec in p.specs.iter().cloned() {
            registry.register(spec).map_err(|e| anyhow::anyhow!("{} launch spec: {e}", p.id))?;
        }
    }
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

    let mut managers = BTreeMap::new();
    let mut gates = BTreeMap::new();
    let mut references = Vec::new();
    for p in plans {
        let gate = Arc::new(Gate::default());
        gates.insert(p.id.to_string(), gate.clone());
        references.push(Arc::new(p.reference.manifest.clone()));
        let m = CapabilityManager::new(ManagerParts {
            id: p.id.to_string(),
            host: host.clone(),
            supervisor: supervisor.clone(),
            gate,
            settings: p.settings.clone(),
            state_dir: layout.capability(p.id),
            docs: p.docs,
            leases: p.leases,
            table: table.clone(),
            inproc: p.descriptor.rust_inproc.map(|(f, _)| f),
        })?;
        spawn_bus_watch(&host, p.descriptor, core_service.clone());
        managers.insert(p.id.to_string(), m);
    }
    for (id, m) in &managers {
        let imp = core_config.capability(id).implementation;
        if let Err(e) = m.start(imp).await {
            let _ = supervisor.stop(legacy::LEGACY_ID).await;
            socket_task.abort();
            let _ = std::fs::remove_file(&layout.socket);
            bail!("{id} ({imp}) did not start: {e:#}");
        }
    }
    if let Err(e) = supervisor.fence_unclaimed().await {
        warn!(%e, "fencing unclaimed workloads failed");
    }
    // Every recorded worker was readmitted or fenced.
    host.end_readmission();
    info!(
        listen = %local_addr, generation = ?status.generation, pid = ?status.pid, adopted = status.adopted,
        log = %layout.worker_log().display(), "controller API serving through the legacy capability"
    );

    let (core_router, local_login) = core_auth::routers(
        &core,
        &host,
        vec![Arc::new(crate::core_ext::ExtensionContributor(extensions.clone()))],
    )?;
    spawn_core_upkeep(core_service.clone(), core.nodes.registry.clone());
    let authenticator = Arc::new(ozma_controller_auth::CoreAuthenticator(core.auth.clone()));
    let legacy_doc = legacy::document(&legacy::launcher_digest())?;
    let split = SplitEdge {
        routes: Arc::new(RouteTable::new(references, Arc::new(legacy_doc.manifest))),
        gates: Arc::new(gates),
        auth: Arc::new(Blocking(authenticator.clone())),
        profile: core_config.error_profile,
        cors: Arc::new(core_config.cors.clone()),
    };
    let prepare = ozma_controller_auth::edge::CoreEdge::new(
        core.auth.clone(),
        ozma_controller_auth::legacy_policy::routes(legacy::ROUTE_TIMEOUT_MS),
        legacy_routes,
    );
    let edge = ControllerEdge {
        edge: Edge::new(host.clone(), authenticator).with_core(core_router),
        core_auth: CoreAuthEdge { prepare, local_login },
        split: Some(split),
    };
    let (stop_tx, stop_rx) = watch::channel(false);
    let task = tokio::spawn(serve(ServeParts {
        listener,
        edge,
        supervisor: supervisor.clone(),
        managers: managers.clone(),
        stop: stop_rx,
        socket: layout.socket.clone(),
        socket_task,
        registry: core.nodes.registry.clone(),
        mdns,
    }));
    Ok(Controller {
        #[cfg(test)]
        focus: core.nodes.focus.clone(),
        local_addr,
        host,
        supervisor,
        worker_log: layout.worker_log(),
        managers,
        leases: table,
        core_config: config.core_config.clone(),
        stop: stop_tx,
        task,
    })
}

#[cfg(test)]
mod focus_replay;

/// A core-local subscriber on the capability's topics: logs each event
/// (`<id> core-bus event`, for the gates) and forwards the topics the
/// Periodic core upkeep (C7): drop what stopped generations left behind
/// (extension registrations, ownership entries, node credentials), and
/// NODE-LIVENESS eviction of stale nodes (`OZMA_CORE_NODE_EVICTION=0`
/// turns it off; the requery interval is `OZMA_MDNS_REQUERY_INTERVAL`,
/// 15 s by default, as `Config.mdns_requery_interval`).
fn spawn_core_upkeep(core: Arc<crate::core_service::ControllerCore>, registry: Arc<ozma_controller_core::nodes::NodeRegistry>) {
    let evict = !matches!(std::env::var("OZMA_CORE_NODE_EVICTION").as_deref(), Ok("0") | Ok("false") | Ok("no"));
    let requery = std::env::var("OZMA_MDNS_REQUERY_INTERVAL")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| *v > 0.0)
        .unwrap_or(15.0);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
        let mut n: u64 = 0;
        loop {
            tick.tick().await;
            core.sweep();
            n += 1;
            if evict && n.is_multiple_of(5) {
                let r = registry.clone();
                match tokio::task::spawn_blocking(move || r.evict_stale(requery)).await {
                    Ok(Ok(gone)) if !gone.is_empty() => info!(target: "ozma_controller::audit", ?gone, "stale nodes evicted (NODE-LIVENESS)"),
                    Ok(Err(e)) => warn!(status = e.status, "node eviction not recorded"),
                    _ => {}
                }
            }
        }
    });
}

/// legacy event bus carried before ([`Descriptor::legacy_events`]) to the
/// legacy controller's `state.events`, so its event WebSocket keeps them.
fn legacy_event(kind: &str, data: &serde_json::Map<String, serde_json::Value>) -> serde_json::Map<String, serde_json::Value> {
    let mut event = data.clone();
    // `type` selects the legacy consumer and must come from the topic mapping,
    // not capability-controlled event data.
    event.insert("type".into(), serde_json::json!(kind));
    event
}

#[cfg(test)]
mod bus_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mapped_legacy_event_type_cannot_be_overridden_by_payload() {
        let data = serde_json::from_value(json!({
            "type": "attacker.selected.consumer",
            "node_id": "node-7",
            "status": "online"
        }))
        .unwrap();
        let event = legacy_event("device_discovered", &data);
        assert_eq!(event["type"], "device_discovered");
        assert_eq!(event["node_id"], "node-7");
        assert_eq!(event["status"], "online");
    }
}

fn spawn_bus_watch(host: &Host, d: &'static Descriptor, core: Arc<crate::core_service::ControllerCore>) {
    let mut events = host.subscribe_local(
        ozma_capability::manifest::TopicRef {
            topic: format!("org.ozma.controller.{}.*", d.id),
            major: 1,
        },
        64,
    );
    tokio::spawn(async move {
        while let Some(e) = events.recv().await {
            info!(target: "ozma_controller::audit", capability = d.id, topic = %e.topic, major = e.major, "{} core-bus event", d.id);
            if let Some((_, kind)) = d.legacy_events.iter().find(|(t, _)| *t == e.topic) {
                let event = legacy_event(kind, &e.data);
                if let Err(err) = core.bridge("legacy.events.put", serde_json::json!({"event": event}), d.id).await {
                    warn!(topic = %e.topic, %err, "forwarding to the legacy event bus failed");
                }
            }
        }
    });
}

fn worker_spec(
    config: &Config,
    layout: &Layout,
    listen: SocketAddr,
    digest: &str,
    extra_env: &[(String, String)],
    core_mdns: bool,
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
    // The legacy exclusion table: which main.py services the launcher
    // replaces with stand-ins the core grants and takes back.
    let table: serde_json::Value = serde_json::from_str(crate::catalog::SPLIT_SERVICES)?;
    spec = spec.arg("--split-services").arg(table["capabilities"].to_string());
    spec = spec.arg("--core-auth");
    if core_mdns {
        // C8: main.py's DiscoveryService opens no zeroconf socket.
        spec = spec.arg("--core-mdns");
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

/// Everything a catalog capability needs that is prepared before the host starts.
struct CapabilityPlan {
    id: &'static str,
    descriptor: &'static Descriptor,
    settings: CapabilitySettings,
    reference: ManifestDocument,
    docs: BTreeMap<Implementation, ManifestDocument>,
    specs: Vec<LaunchSpec>,
    leases: Vec<PlannedLease>,
    setting_names: Vec<String>,
}

/// Environment the capability workers get besides their fixed variables.
const WORKER_ENV_ALLOW: [&str; 9] = ["PATH", "LANG", "LC_ALL", "TZ", "HOME", "PYTHONUSERBASE", "PYTHONHASHSEED", "RUST_LOG", "NO_COLOR"];

impl CapabilityPlan {
    fn prepare(config: &Config, core: &CoreConfig, layout: &Layout, key: &DevKey, d: &'static Descriptor) -> anyhow::Result<Self> {
        let settings = core.capability(d.id);
        let dir = layout.capability(d.id);
        let controller_dir = std::fs::canonicalize(&config.controller_dir)
            .with_context(|| format!("controller dir {}", config.controller_dir.display()))?;
        // Storage defaults to where main.py keeps it, so every
        // implementation shares the existing state. Without main.py
        // (`--legacy-asgi-app`), under the core's state directory.
        let mut storage = BTreeMap::new();
        for (res, rel) in d.legacy_storage {
            let path = match settings.storage.get(*res) {
                Some(p) => p.clone(),
                None if config.legacy_asgi_app.is_none() => controller_dir.join(rel),
                None => dir.join("storage").join(res),
            };
            storage.insert(res.to_string(), path);
        }
        let reference = d.reference()?;
        let leases = crate::delivery::plan(&reference.manifest, &settings, &storage);
        // P1's environment delivery, only for workers configured for it
        // (ABI 1.0); 1.1 workers get their grants in `register`.
        // Egress rules a record cannot express (below ABI 1.2: a CIDR wider
        // than one address or a wildcard port; at 1.2 a DNS name with a
        // wildcard port) keep the environment delivery as well, so the
        // worker enforces the whole profile; the `register` records still
        // carry what they can.
        let ranges = reference.manifest.contract.minor >= 2;
        let (_, unexpressible) = crate::delivery::register_leases(&leases, &BTreeMap::new(), ranges);
        if !unexpressible.is_empty() {
            warn!(capability = d.id, ?unexpressible, "egress rules without an A4.4 record form: the grant also goes in OZMA_LEASES");
        }
        let env_delivery = settings.lease_delivery == crate::delivery::LeaseDelivery::Environment || !unexpressible.is_empty();
        let leases_json = env_delivery
            .then(|| serde_json::to_string(&crate::delivery::env_grant(d.id, &leases)))
            .transpose()?;
        let sign = |m: serde_json::Value, name: &str| -> anyhow::Result<(ManifestDocument, PathBuf)> {
            let mut doc = crate::catalog::document(m)?;
            key.sign(&mut doc)?;
            let doc = ManifestDocument::from_value(doc.to_value()).map_err(|e| anyhow::anyhow!("signed {} manifest: {e}", d.id))?;
            let path = dir.join(name);
            write_private(&path, serde_json::to_vec_pretty(&doc.to_value())?.as_slice())?;
            Ok((doc, path))
        };
        let utf8 = |p: &Path| p.to_str().map(str::to_string).ok_or_else(|| anyhow::anyhow!("{} is not UTF-8", p.display()));
        let allow = || -> Option<std::collections::BTreeSet<String>> { Some(WORKER_ENV_ALLOW.iter().map(|s| s.to_string()).collect()) };
        let mut specs = Vec::new();
        let mut docs = BTreeMap::new();

        // Python worker (S-x): the legacy modules through the B2 SDK.
        if let Some(py) = &d.python {
            let module_dir = std::fs::canonicalize(settings.controller_dir.as_deref().unwrap_or(&config.controller_dir))?;
            if py.needs.iter().all(|f| module_dir.join(f).is_file()) {
                let script = dir.join(py.file);
                write_private(&script, py.source.as_bytes())?;
                let digest = crate::devkey::hex(&Sha256::digest(py.source.as_bytes()));
                let (doc, path) = sign(d.manifest_for(Implementation::Python, Some(&digest))?, "manifest-python.json")?;
                let python = resolve_program(settings.python.as_deref().unwrap_or(&config.python))?;
                let mut spec = LaunchSpec::new(&digest, &python, &script)
                    .arg("-u")
                    .arg(utf8(&script)?)
                    .arg("--manifest")
                    .arg(utf8(&path)?)
                    .arg("--controller-dir")
                    .arg(utf8(&module_dir)?)
                    // Never write bytecode next to the controller's modules.
                    .env("PYTHONDONTWRITEBYTECODE", "1")
                    // The API port the controller announces (discovery skips its own record).
                    .env("OZMA_API_PORT", config.listen.port().to_string());
                if let Some(sdk) = &config.capability_sdk {
                    let sdk = std::fs::canonicalize(sdk)?;
                    spec = spec.env("PYTHONPATH", utf8(&sdk)?);
                }
                if let Some(json) = &leases_json {
                    spec = spec.env(crate::delivery::LEASES_ENV, json.as_str());
                }
                spec.env_allow = allow();
                specs.push(spec);
                docs.insert(Implementation::Python, doc);
            } else {
                warn!(capability = d.id, dir = %module_dir.display(), needs = ?py.needs, "the python implementation is unavailable");
            }
        }

        // Rust worker process (R-x.impl).
        if let Some(file) = d.rust_process {
            let binary = match &settings.rust_worker {
                Some(p) => p.clone(),
                None => std::env::current_exe()?.parent().map(|p| p.join(file)).unwrap_or_default(),
            };
            if binary.is_file() {
                let binary = std::fs::canonicalize(&binary)?;
                let digest = crate::devkey::hex(&Sha256::digest(std::fs::read(&binary)?));
                let (doc, path) = sign(d.manifest_for(Implementation::RustProcess, Some(&digest))?, "manifest-rust.json")?;
                let mut spec = LaunchSpec::new(&digest, &binary, &binary)
                    .arg("--manifest")
                    .arg(utf8(&path)?)
                    .arg("--holder")
                    .arg(Implementation::RustProcess.holder());
                if let Some(json) = &leases_json {
                    spec = spec.env(crate::delivery::LEASES_ENV, json.as_str());
                }
                spec.env_allow = allow();
                specs.push(spec);
                docs.insert(Implementation::RustProcess, doc);
            } else {
                warn!(capability = d.id, binary = %binary.display(), "no Rust worker: the rust-process implementation is unavailable");
            }
        }

        // In process.
        if d.rust_inproc.is_some() {
            let (doc, _) = sign(d.manifest_for(Implementation::RustInproc, None)?, "manifest-rust-inproc.json")?;
            docs.insert(Implementation::RustInproc, doc);
        }

        let setting_names = reference
            .manifest
            .resources
            .iter()
            .filter(|r| r.kind == LeaseKind::Setting)
            .map(|r| r.name.clone())
            .collect();
        Ok(Self {
            id: d.id,
            descriptor: d,
            settings,
            reference,
            docs,
            specs,
            leases,
            setting_names,
        })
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
    managers: BTreeMap<String, Arc<CapabilityManager>>,
    stop: watch::Receiver<bool>,
    socket: PathBuf,
    socket_task: JoinHandle<()>,
    /// The core's node registry: pending focus writes are flushed last.
    registry: Arc<ozma_controller_core::nodes::NodeRegistry>,
    /// The core's mDNS (C8): its announcement is withdrawn at shutdown.
    mdns: Option<Arc<crate::core_mdns::CoreMdns>>,
}

async fn serve(parts: ServeParts) -> anyhow::Result<()> {
    let ServeParts {
        listener,
        edge,
        supervisor,
        managers,
        mut stop,
        socket,
        socket_task,
        registry,
        mdns,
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
                    for m in managers.values() {
                        let m = m.clone();
                        tokio::spawn(async move { m.legacy_restarted().await });
                    }
                }
            }
        }
    };

    info!("shutting down: closing the API, draining and unregistering the legacy capability");
    let _ = http_stop_tx.send(true);
    if !http.is_finished() && tokio::time::timeout(HTTP_GRACE, &mut http).await.is_err() {
        http.abort();
    }
    for m in managers.values() {
        m.shutdown().await;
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
    if let Some(m) = mdns {
        // Goodbyes for the controller announcement.
        m.stop().await;
    }
    // C3.1: focus-only changes are written asynchronously; write the last one.
    if let Err(e) = tokio::task::spawn_blocking(move || registry.flush()).await.unwrap_or_else(|e| Err(std::io::Error::other(e))) {
        warn!(%e, "flushing the node registry failed");
    }
    if worker_failed {
        bail!("legacy worker could not be served");
    }
    Ok(())
}
