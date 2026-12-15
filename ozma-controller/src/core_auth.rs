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
//! * the key store (C4, `ozma-controller-keystore`): the JWT key
//!   `<controller>/state/controller-jwt.key` or `OZMA_JWT_KEY_FILE`, wrapped
//!   under the master key (`OZMA_CONTROLLER_MASTER_KEY_FILE`,
//!   `OZMA_CONTROLLER_KEY_PASSPHRASE_FILE` or
//!   `<controller>/state/controller-master.key`), so tokens the Python
//!   controller issued stay valid, with its rotation ring and deny-list;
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
//! hash to the worker as `OZMA_AUTH_PASSWORD_HASH`, so main.py neither
//! generates a second password nor migrates users the core already did.

use std::path::Path;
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

    let paths = KeyPaths::from_env(controller_dir);
    let jwt_path = paths.jwt_key.clone();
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
