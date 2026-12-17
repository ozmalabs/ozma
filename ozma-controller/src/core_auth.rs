// SPDX-License-Identifier: AGPL-3.0-only
//! `--core-auth` (plan node C1, experimental): the core authenticates.
//!
//! [`setup`] builds the core's auth state from the same configuration the
//! Python controller reads, so both agree on every input:
//!
//! * `OZMA_AUTH` (enabled), `OZMA_AUTH_PASSWORD_HASH` or
//!   `OZMA_AUTH_PASSWORD` (legacy admin password; generated and logged
//!   once when neither is set, as main.py does);
//! * `<controller>/users.json` (with main.py's first-run migration of the
//!   admin password to an `admin` owner user);
//! * the key store (C4, `ozma-controller-keystore`): the default JWT signing
//!   key, rotation ring and revocation list are copied to `<state>/core/state`
//!   on first start; an explicit `OZMA_JWT_KEY_FILE` remains authoritative.
//!   The default master key is copied into core state; explicit master-key and
//!   passphrase sources remain authoritative. Mesh registry and ZK-store files
//!   remain on their legacy paths;
//!   the controller identity and mesh CA keys from `mesh_registry.json`;
//! * WireGuard bypass `10.200.0.0/16` plus the mesh ULA `/48` from
//!   `<controller>/mesh_network.json`;
//! * node tokens from the core's node registry (C2, [`crate::core_nodes`]),
//!   which imports `OZMA_NODE_TOKEN_STORE` or `<controller>/node_tokens.json`
//!   on its first start, and `OZMA_NODE_API_TOKEN`;
//! * `OZMA_IDP` with `<controller>/idp_config.json` for local login.
//!
//! The key store opens with the X.509 mesh CA (C4.1) as
//! `OZMA_MESH_CA_ENABLED` / `OZMA_MESH_CA_DIR` configure it.
//!
//! It runs before the legacy worker starts, and passes the legacy password
//! hash and active JWT key path to the worker, so authentication uses the same
//! signing identity. The user database remains shared at its legacy path.

use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use anyhow::Context;
use async_trait::async_trait;
use ozma_capability::fault::FaultError;
use ozma_capability::host::{CoreCall, CoreService, Host};
use ozma_capability::manifest::Lease;
use ozma_controller_auth::api::{self, ApiState, CoreEvents, LocalLogin};
use ozma_controller_auth::authn::{AuthConfig, CoreAuth, Subnet};
use ozma_controller_keystore::{JwtKeyOrigin, KeyPaths, KeyStore, KeyStoreOptions, KeystoreService, LeaseSource};
use ozma_controller_auth::sessions::SessionStore;
use ozma_controller_auth::users::UserStore;
use serde_json::Value;
use tracing::{info, warn};

fn env_flag(name: &str, default: &str) -> bool {
    matches!(std::env::var(name).unwrap_or_else(|_| default.into()).to_lowercase().as_str(), "1" | "true" | "yes")
}

fn env_text(name: &str) -> String {
    std::env::var(name).unwrap_or_default()
}

/// The core's auth state and what the worker needs to agree with it.
pub struct Setup {
    pub auth: CoreAuth,
    /// Environment for the legacy worker.
    pub worker_env: Vec<(String, String)>,
    /// Local login settings when the IdP is enabled (`OZMA_IDP` and auth).
    pub local_login: Option<LocalLogin>,
    /// Every controller key (C4).
    pub keys: Arc<KeyStore>,
    /// The node registry and focus owner (C2, C3).
    pub nodes: crate::core_nodes::CoreNodes,
    /// The configured OIDC issuer (`idp_config.json` `issuer_url`), which
    /// `oidc-id-token-v1` tokens must name.
    pub oidc_issuer: Option<String>,
}

/// Where [`setup`] keeps and reads state.
pub struct SetupPaths<'a> {
    pub controller_dir: &'a Path,
    /// The core's state directory (`--state-dir`).
    pub state_dir: &'a Path,
    /// Also write the plain `node_tokens.json` for main.py.
    pub legacy_plain_tokens: bool,
    /// Set once the host exists (core events).
    pub host: Arc<OnceLock<Host>>,
}

/// Copy one existing legacy key-store file to its core-owned location. Existing
/// core files win; source files are retained for rollback. Never follow links
/// or copy key material whose mode exposes it to group or other users.
fn copy_private_if_absent(source: &Path, target: &Path) -> anyhow::Result<()> {
    match std::fs::symlink_metadata(target) {
        Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => return Ok(()),
        Ok(_) => anyhow::bail!("{} is not a regular core key file", target.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("stat {}", target.display())),
    }
    let mut input = match std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC).open(source) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("open {}", source.display())),
    };
    let meta = input.metadata().with_context(|| format!("stat {}", source.display()))?;
    if !meta.is_file() {
        anyhow::bail!("{} is not a regular key file", source.display());
    }
    if meta.permissions().mode() & 0o077 != 0 {
        anyhow::bail!("{} has group or other permissions; refusing to copy key material", source.display());
    }
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut input, &mut bytes).with_context(|| format!("read {}", source.display()))?;
    let mut output = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(target)
        .with_context(|| format!("create core key file {}", target.display()))?;
    output.write_all(&bytes)?;
    output.sync_all()?;
    Ok(())
}

/// Copy the default master key into core state; never relocate an explicit source.
fn core_master_key_path(state_dir: &Path, source_master: &Path, has_explicit_source: bool) -> anyhow::Result<PathBuf> {
    crate::devkey::ensure_private_dir(state_dir)?;
    let target_dir = std::fs::canonicalize(state_dir)?.join("core/state");
    crate::devkey::ensure_private_dir(&target_dir)?;
    let target = target_dir.join(ozma_controller_keystore::at_rest::MASTER_KEY_FILENAME);
    if !has_explicit_source {
        copy_private_if_absent(source_master, &target)?;
    }
    Ok(target)
}
fn configured_jwt_path(state_dir: &Path, controller_dir: &Path, explicit_path: Option<&std::ffi::OsStr>) -> anyhow::Result<PathBuf> {
    let source_paths = KeyPaths::from_env(controller_dir);
    let explicit = explicit_path.and_then(|v| v.to_str()).map(str::trim).filter(|v| !v.is_empty());
    let path = if let Some(explicit) = explicit {
        PathBuf::from(explicit)
    } else {
        core_jwt_path(state_dir, &source_paths.jwt_key)?
    };
    Ok(path)
}

/// The shared JWT signing state is the bounded C4 migration slice. When the
/// operator has not selected an explicit JWT path, copy the legacy key, ring,
/// and deny-list into core state; keep master, mesh registry, and ZK-store paths
/// unchanged until their Python readers can be migrated together.
fn core_jwt_path(state_dir: &Path, source_jwt: &Path) -> anyhow::Result<PathBuf> {
    crate::devkey::ensure_private_dir(state_dir)?;
    let target_dir = std::fs::canonicalize(state_dir)?.join("core/state");
    crate::devkey::ensure_private_dir(&target_dir)?;
    let target = target_dir.join(ozma_controller_keystore::at_rest::JWT_KEY_FILENAME);
    for suffix in ["", ".ring.json", ".revoked.json"] {
        let source = if suffix.is_empty() { source_jwt.to_path_buf() } else { ozma_controller_keystore::fsio::sibling(source_jwt, suffix) };
        let dest = if suffix.is_empty() { target.clone() } else { ozma_controller_keystore::fsio::sibling(&target, suffix) };
        copy_private_if_absent(&source, &dest)?;
    }
    Ok(target)
}

/// Build the auth state for the Python controller in `controller_dir`.
pub fn setup(p: SetupPaths<'_>) -> anyhow::Result<Setup> {
    let controller_dir = p.controller_dir;
    let enabled = env_flag("OZMA_AUTH", "0");
    let mut worker_env = Vec::new();
    let configured_hash = env_text("OZMA_AUTH_PASSWORD_HASH");
    let legacy_password_hash = if !configured_hash.is_empty() {
        configured_hash
    } else if enabled {
        let (hash, generated) = match std::env::var("OZMA_AUTH_PASSWORD").ok().filter(|p| !p.is_empty()) {
            Some(p) => (ozma_controller_auth::password::hash_password(&p), None),
            None => {
                let mut raw = [0u8; 16];
                getrandom::getrandom(&mut raw).context("random admin password")?;
                let p = ozma_controller_auth::jwt::b64url(&raw);
                (ozma_controller_auth::password::hash_password(&p), Some(p))
            }
        };
        if let Some(p) = generated {
            warn!("============================================================");
            warn!("  GENERATED ADMIN PASSWORD: {p}");
            warn!("  Set OZMA_AUTH_PASSWORD env var to use your own.");
            warn!("============================================================");
        }
        worker_env.push(("OZMA_AUTH_PASSWORD_HASH".to_string(), hash.clone()));
        hash
    } else {
        String::new()
    };

    let users = Arc::new(UserStore::open(controller_dir.join("users.json")));
    if enabled && !users.has_users() && !legacy_password_hash.is_empty() {
        users
            .create_user_with_hash("admin", "Admin", &legacy_password_hash, "owner")
            .context("migrate the admin password to a user")?;
        info!("migrated admin password to user account");
    }

    let source_paths = KeyPaths::from_env(controller_dir);
    let explicit_jwt_path = std::env::var_os(ozma_controller_keystore::at_rest::ENV_JWT_KEY_FILE);
    let jwt_path = configured_jwt_path(p.state_dir, controller_dir, explicit_jwt_path.as_deref())?;
    let explicit_master = source_paths.master_key_file.is_some() || source_paths.passphrase_file.is_some();
    let master_path = core_master_key_path(p.state_dir, &source_paths.default_master_path(), explicit_master)?;
    let mut paths = KeyPaths::for_controller(&p.state_dir.join("core"));
    paths.jwt_key = jwt_path.clone();
    paths.registry = source_paths.registry;
    paths.zk_dir = source_paths.zk_dir;
    paths.master_key_file = source_paths.master_key_file.clone();
    paths.passphrase_file = source_paths.passphrase_file.clone();
    if !explicit_master {
        paths.master_key_file = None;
    }
    worker_env.push(("OZMA_JWT_KEY_FILE".into(), jwt_path.to_string_lossy().into_owned()));
    if let Some(path) = &paths.master_key_file {
        worker_env.push(("OZMA_CONTROLLER_MASTER_KEY_FILE".into(), path.to_string_lossy().into_owned()));
    } else if let Some(path) = &paths.passphrase_file {
        worker_env.push(("OZMA_CONTROLLER_KEY_PASSPHRASE_FILE".into(), path.to_string_lossy().into_owned()));
    } else {
        worker_env.push(("OZMA_CONTROLLER_MASTER_KEY_FILE".into(), master_path.to_string_lossy().into_owned()));
    }
    let keys = Arc::new(
        KeyStore::open(
            paths,
            KeyStoreOptions {
                mesh_ca_x509: ozma_controller_keystore::mesh_x509::MeshCaX509Options::from_env(controller_dir),
                ..KeyStoreOptions::default()
            },
        )
        .with_context(|| format!("key store (JWT signing key {})", jwt_path.display()))?,
    );
    if keys.jwt().origin() == JwtKeyOrigin::Raw {
        info!(path = %jwt_path.display(), "JWT signing key is an operator-provisioned raw key");
    }

    let mut wireguard_bypass = vec![Subnet::parse("10.200.0.0/16").expect("static")];
    if let Ok(text) = std::fs::read_to_string(controller_dir.join("mesh_network.json")) {
        if let Some(ula) = serde_json::from_str::<Value>(&text).ok().and_then(|v| v.get("ula_prefix")?.as_str().map(str::to_string)) {
            match Subnet::parse(&format!("{ula}::/48")) {
                Some(s) => wireguard_bypass.push(s),
                None => warn!(%ula, "mesh_network.json ula_prefix is not an IPv6 prefix; not added to the WireGuard bypass"),
            }
        }
    }
    let token_store = std::env::var("OZMA_NODE_TOKEN_STORE")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| controller_dir.join("node_tokens.json"));

    let mut local_login = None;
    let mut session_ttl = 86_400u64;
    let oidc_issuer = std::fs::read_to_string(controller_dir.join("idp_config.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.get("issuer_url")?.as_str().map(str::to_string))
        .filter(|s| !s.is_empty());
    if env_flag("OZMA_IDP", "0") && enabled {
        let cfg: Value = std::fs::read_to_string(controller_dir.join("idp_config.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null);
        session_ttl = cfg.get("session_ttl_seconds").and_then(Value::as_u64).unwrap_or(86_400);
        let issuer = cfg.get("issuer_url").and_then(Value::as_str).unwrap_or("");
        local_login = Some(LocalLogin {
            secure_cookie: issuer.starts_with("https"),
        });
    }

    let node_api_token = env_text("OZMA_NODE_API_TOKEN").trim().to_string();
    let nodes = crate::core_nodes::open(crate::core_nodes::NodesSetup {
        state_dir: p.state_dir,
        controller_dir,
        token_store: &token_store,
        auth_enabled: enabled,
        fallback: &node_api_token,
        keys: &keys,
        legacy_plain_tokens: p.legacy_plain_tokens,
        host: p.host,
    })?;
    let registry = Arc::new(OnceLock::new());
    let _ = registry.set(nodes.registry.clone());

    let config = AuthConfig {
        enabled,
        legacy_password_hash,
        jwt_expiry_seconds: 86_400,
        wireguard_bypass,
        node_api_token,
    };
    let auth = CoreAuth::new(
        config,
        users,
        keys.jwt().clone(),
        keys.revocations().clone(),
        Arc::new(SessionStore::new(session_ttl)),
        Arc::new(crate::core_nodes::RegistryNodeTokens(registry)),
    );
    Ok(Setup {
        auth,
        worker_env,
        local_login,
        keys,
        nodes,
        oidc_issuer,
    })
}

#[cfg(test)]
mod core_jwt_migration_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn copies_jwt_ring_and_revocations_once_into_core_state() {
        let temp = tempfile::tempdir().unwrap();
        let source_dir = temp.path().join("controller/state");
        let state_dir = temp.path().join("runtime");
        std::fs::create_dir_all(&source_dir).unwrap();
        let source = source_dir.join("controller-jwt.key");
        std::fs::write(&source, b"jwt").unwrap();
        std::fs::write(format!("{}.ring.json", source.display()), b"ring").unwrap();
        std::fs::write(format!("{}.revoked.json", source.display()), b"revoked").unwrap();
        for path in [&source, &PathBuf::from(format!("{}.ring.json", source.display())), &PathBuf::from(format!("{}.revoked.json", source.display()))] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }

        let target = core_jwt_path(&state_dir, &source).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"jwt");
        assert_eq!(std::fs::read(ozma_controller_keystore::fsio::sibling(&target, ".ring.json")).unwrap(), b"ring");
        assert_eq!(std::fs::read(ozma_controller_keystore::fsio::sibling(&target, ".revoked.json")).unwrap(), b"revoked");
        assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read(&source).unwrap(), b"jwt", "legacy key remains for rollback");

        let target_ring = ozma_controller_keystore::fsio::sibling(&target, ".ring.json");
        std::fs::write(&target_ring, b"core ring").unwrap();
        std::fs::write(&target, b"core key").unwrap();
        std::fs::write(&source, b"rotated legacy key").unwrap();
        std::fs::write(ozma_controller_keystore::fsio::sibling(&source, ".ring.json"), b"rotated legacy ring").unwrap();
        assert_eq!(core_jwt_path(&state_dir, &source).unwrap(), target);
        assert_eq!(std::fs::read(&target).unwrap(), b"core key", "core state takes precedence");
        assert_eq!(std::fs::read(&target_ring).unwrap(), b"core ring", "core ring takes precedence");
        assert_eq!(std::fs::read(&source).unwrap(), b"rotated legacy key");
    }

    #[test]
    fn copies_default_master_key_once_and_preserves_core_precedence() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("controller/state/controller-master.key");
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        std::fs::write(&source, b"legacy master").unwrap();
        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o600)).unwrap();
        let state = temp.path().join("runtime");
        let target = core_master_key_path(&state, &source, false).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"legacy master");
        assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read(&source).unwrap(), b"legacy master");
        std::fs::write(&source, b"rotated legacy master").unwrap();
        std::fs::write(&target, b"core master").unwrap();
        assert_eq!(core_master_key_path(&state, &source, false).unwrap(), target);
        assert_eq!(std::fs::read(&target).unwrap(), b"core master");
        assert_eq!(std::fs::read(&source).unwrap(), b"rotated legacy master");
    }

    #[test]
    fn explicit_master_source_is_not_relocated() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("operator/master.key");
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        std::fs::write(&source, b"operator master").unwrap();
        let target = core_master_key_path(&temp.path().join("state"), &source, true).unwrap();
        assert!(!target.exists());
        assert_eq!(std::fs::read(source).unwrap(), b"operator master");
    }

    #[test]
    fn explicit_jwt_override_is_not_relocated() {
        let temp = tempfile::tempdir().unwrap();
        let override_path = temp.path().join("operator/jwt.key");
        std::fs::create_dir_all(override_path.parent().unwrap()).unwrap();
        std::fs::write(&override_path, b"operator key").unwrap();
        std::fs::set_permissions(&override_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let result = configured_jwt_path(&temp.path().join("state"), temp.path(), Some(override_path.as_os_str())).unwrap();
        assert_eq!(result, override_path);
        assert!(!temp.path().join("state/core/state/controller-jwt.key").exists());
    }

    #[test]
    fn refuses_insecure_or_symlinked_jwt_sources() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("jwt.key");
        std::fs::write(&source, b"secret").unwrap();
        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(core_jwt_path(&temp.path().join("insecure"), &source).is_err());
        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o600)).unwrap();

        let link = temp.path().join("linked.key");
        std::os::unix::fs::symlink(&source, &link).unwrap();
        assert!(core_jwt_path(&temp.path().join("symlink"), &link).is_err());
    }
}

/// Mesh ID of this controller's qualified references (A4-QREF is pending;
/// one local mesh until mesh identity moves into the core).
pub const LOCAL_MESH: &str = "local";

/// Secret leases from the host's serving manifests. The host is built
/// after the core service, so it is set once it exists.
#[derive(Default)]
pub struct HostLeases(pub OnceLock<Host>);

impl LeaseSource for HostLeases {
    fn leases(&self, capability: &str, generation: u64) -> Option<Vec<Lease>> {
        Some(self.0.get()?.serving_manifest(capability, generation)?.resources.clone())
    }
}

/// The core contract methods the core serves: the key store's `secrets.*`
/// and `identity.*` (C4, C4.1), the registry's `nodes.*` and the focus
/// owner's `focus.*` (C2, C3), and auth's `users.*` (C1).
pub struct CoreServices {
    pub auth: ozma_controller_auth::rpc::AuthCoreService,
    pub keys: KeystoreService,
    pub nodes: crate::core_nodes::NodeService,
    pub leases: Arc<HostLeases>,
}

#[async_trait]
impl CoreService for CoreServices {
    async fn call(&self, call: CoreCall) -> Result<Value, FaultError> {
        if call.method.starts_with("secrets.") || call.method.starts_with("identity.") || call.method.starts_with("keys.") {
            self.keys.call(call).await
        } else if crate::core_nodes::NodeService::serves(&call.method) {
            let r = self.nodes.call(&call).await;
            tracing::info!(target: "ozma_controller::audit", capability = %call.caller.capability,
                generation = call.caller.generation, method = %call.method,
                outcome = ?r.as_ref().err().map(|e| e.fault), "core call");
            r
        } else {
            self.auth.call(call).await
        }
    }
}

/// Build the core services; call [`CoreServices::attach`] with the host.
pub fn core_service(setup: &Setup) -> CoreServices {
    let leases = Arc::new(HostLeases::default());
    let keys = KeystoreService::new(setup.keys.clone(), leases.clone());
    keys.set_oidc_issuer(setup.oidc_issuer.clone());
    CoreServices {
        auth: ozma_controller_auth::rpc::AuthCoreService::new(setup.auth.clone(), LOCAL_MESH),
        keys,
        nodes: crate::core_nodes::NodeService {
            registry: setup.nodes.registry.clone(),
            focus: setup.nodes.focus.clone(),
        },
        leases,
    }
}

impl CoreServices {
    /// Give the lease lookup its host (once).
    pub fn attach(&self, host: &Host) {
        let _ = self.leases.0.set(host.clone());
    }
}

/// Core events on the capability host's bus.
pub struct HostEvents(pub Host);

impl CoreEvents for HostEvents {
    fn publish(&self, topic: &str, data: serde_json::Map<String, Value>) {
        if let Err(e) = self.0.publish_core(topic, 1, data) {
            warn!(%topic, %e, "core event not published");
        }
    }
}

/// The core's routers: the reserved auth, user, node, token and focus
/// routes, and local login.
pub fn routers(
    setup: &Setup,
    host: &Host,
    contributors: Vec<Arc<dyn ozma_controller_core::nodes::RegistrationContributor>>,
) -> anyhow::Result<(axum::Router, Option<axum::Router>)> {
    let state = ApiState {
        auth: setup.auth.clone(),
        events: Arc::new(HostEvents(host.clone())),
    };
    let login = setup.local_login.clone().map(|l| api::local_login_router(state.clone(), l));
    let nodes = crate::core_nodes::router(&setup.nodes, setup.auth.clone(), contributors)?;
    Ok((api::router(state).merge(nodes), login))
}
