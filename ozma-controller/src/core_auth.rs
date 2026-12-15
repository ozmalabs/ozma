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
//! * the JWT key `<controller>/state/controller-jwt.key` or
//!   `OZMA_JWT_KEY_FILE`, wrapped under the master key
//!   (`OZMA_CONTROLLER_MASTER_KEY_FILE`, `OZMA_CONTROLLER_KEY_PASSPHRASE_FILE`
//!   or `<controller>/state/controller-master.key`), so tokens the Python
//!   controller issued stay valid;
//! * WireGuard bypass `10.200.0.0/16` plus the mesh ULA `/48` from
//!   `<controller>/mesh_network.json`;
//! * node tokens from `OZMA_NODE_TOKEN_STORE` or
//!   `<controller>/node_tokens.json` (read-only until C2 owns the registry)
//!   and `OZMA_NODE_API_TOKEN`;
//! * `OZMA_IDP` with `<controller>/idp_config.json` for local login.
//!
//! It runs before the legacy worker starts, and passes the legacy password
//! hash to the worker as `OZMA_AUTH_PASSWORD_HASH`, so main.py neither
//! generates a second password nor migrates users the core already did.

use std::path::Path;
use std::sync::Arc;

use anyhow::Context;
use ozma_capability::host::Host;
use ozma_controller_auth::api::{self, ApiState, CoreEvents, LocalLogin};
use ozma_controller_auth::authn::{AuthConfig, CoreAuth, NodeTokenFile, Subnet};
use ozma_controller_auth::keyfile::{self, JwtKeyOrigin, KeyPaths};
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
}

/// Build the auth state for the Python controller in `controller_dir`.
pub fn setup(controller_dir: &Path) -> anyhow::Result<Setup> {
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
    let (key, origin) = keyfile::load_jwt_keypair(&paths).with_context(|| format!("JWT signing key {}", paths.jwt_key.display()))?;
    if origin == JwtKeyOrigin::Raw {
        info!(path = %paths.jwt_key.display(), "JWT signing key is an operator-provisioned raw key");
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

    let config = AuthConfig {
        enabled,
        legacy_password_hash,
        jwt_expiry_seconds: 86_400,
        wireguard_bypass,
        node_api_token: env_text("OZMA_NODE_API_TOKEN").trim().to_string(),
    };
    let auth = CoreAuth::new(
        config,
        users,
        Arc::new(key),
        Arc::new(SessionStore::new(session_ttl)),
        Arc::new(NodeTokenFile::new(token_store)),
    );
    Ok(Setup {
        auth,
        worker_env,
        local_login,
    })
}

/// Mesh ID of this controller's qualified references (A4-QREF is pending;
/// one local mesh until mesh identity moves into the core).
pub const LOCAL_MESH: &str = "local";

/// The core contract methods the core serves with `--core-auth`.
pub fn core_service(setup: &Setup, controller_dir: &Path) -> ozma_controller_auth::rpc::AuthCoreService {
    let paths = KeyPaths::from_env(controller_dir);
    let identity = match keyfile::load_controller_identity(&controller_dir.join("mesh_registry.json"), &paths) {
        Ok(k) => k.map(|k| k.public_key()),
        Err(e) => {
            warn!(%e, "controller identity key not loaded; identity.public_keys lists the JWT key only");
            None
        }
    };
    ozma_controller_auth::rpc::AuthCoreService::new(setup.auth.clone(), LOCAL_MESH, identity)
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

/// The core's routers: the reserved auth and user routes, and local login.
pub fn routers(setup: &Setup, host: &Host) -> (axum::Router, Option<axum::Router>) {
    let state = ApiState {
        auth: setup.auth.clone(),
        events: Arc::new(HostEvents(host.clone())),
    };
    let login = setup.local_login.clone().map(|l| api::local_login_router(state.clone(), l));
    (api::router(state), login)
}
