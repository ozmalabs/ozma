// SPDX-License-Identifier: AGPL-3.0-only
//! Identity-services capability in Rust (plan node R-identity-services.impl):
//! the contract `org.ozma.controller.identity-services` 1.0
//! (`capabilities/identity-services/` in the ozma repository) with the
//! behaviour of `controller/idp.py`, `controller/vaultwarden.py` and the 11
//! routes A3 assigns to identity-services.
//!
//! * [`IdentityServices`]: the [`ozma_capability::Capability`]; run it as a
//!   process (`ozma-identity-services-capability`) or attach it in process.
//! * [`handlers`]: one arm per route; [`rpc`]: `idp.validate_session`, the
//!   `auth.browser_session` contribution.
//! * [`sessions`], [`cookies`], [`page`], [`form`]: the password login.
//! * [`oidc`]: discovery, JWKS and the opt-in authorization-code flow;
//!   [`federation`] (+ [`jose`]): social login, with the opt-in code
//!   exchange.
//! * [`vault`]: the Vaultwarden manager behind its leases (Docker opt in).
//! * [`core`]: the only way to users, keys, secrets and settings. No
//!   private key is ever in this process; the core signs ID tokens.
//! * [`pyjson`], [`pyhttp`], [`out`], [`request`], [`pyextra`],
//!   [`pydantic`], [`net`]: copied from the other ports (provenance in each).

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use ozma_capability::fault::Fault;
use ozma_capability::{Capability, CoreClient, Cx, HandlerError, HttpRequest, HttpResponse, Phase, RpcRequest};
use serde_json::Value;
use tokio::task::JoinHandle;

pub mod config;
pub mod cookies;
pub mod core;
pub mod federation;
pub mod form;
pub mod handlers;
pub mod jose;
pub mod net;
pub mod oidc;
pub mod out;
pub mod page;
pub mod pydantic;
pub mod pyextra;
pub mod pyhttp;
pub mod pyjson;
pub mod request;
pub mod rpc;
pub mod sessions;
pub mod util;
pub mod vault;

/// Capability ID of the identity-services manifest.
pub const CAPABILITY_ID: &str = "identity-services";
pub use crate::core::CONTRACT;

/// Settings keys under the `identity-services` setting lease.
pub const SETTING_IDP: &str = "identity-services.idp";
pub const SETTING_VAULT: &str = "identity-services.vaultwarden";
/// The extension point this capability contributes to.
pub const BROWSER_SESSION_POINT: &str = "auth.browser_session";
/// The legacy IdP configuration file in the `idp-config` storage lease.
pub const IDP_CONFIG_FILE: &str = "idp_config.json";

/// Instance configuration.
#[derive(Clone)]
pub struct Config {
    /// Read-write state (the sealed Vaultwarden secrets); `None` keeps
    /// nothing on disk, and Vaultwarden cannot start.
    pub state_dir: Option<PathBuf>,
    /// The `idp-config` storage lease (`idp_config.json`).
    pub idp_config_dir: Option<PathBuf>,
    /// The `vault-data` storage lease (the default Vaultwarden data
    /// directory).
    pub vault_data_dir: Option<PathBuf>,
    /// The container runtime (default: none admitted, VAULT-DOCKER).
    pub runtime: Arc<dyn vault::ContainerRuntime>,
    /// Start Vaultwarden and its health loop in the background (production);
    /// `false` starts it inside `serve` and runs no loop (tests).
    pub background: bool,
    /// This controller's mesh ID for user references (A4-QREF pending).
    pub mesh: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            state_dir: None,
            idp_config_dir: None,
            vault_data_dir: None,
            runtime: Arc::new(vault::NoRuntime),
            background: true,
            mesh: "local".into(),
        }
    }
}

/// Lock a mutex, recovering from a poisoned one (no invariant spans a panic).
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Everything the routes and methods share.
pub struct Shared {
    pub config: Config,
    core: Mutex<Option<CoreClient>>,
    idp: Mutex<config::IdpConfig>,
    pub sessions: sessions::SessionStore,
    pub federation: federation::Federation,
    pub oidc: oidc::Provider,
    pub vault: Arc<vault::VaultManager>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

/// The capability.
#[derive(Clone)]
pub struct IdentityServices {
    pub shared: Arc<Shared>,
}

impl IdentityServices {
    pub fn new(config: Config) -> Self {
        let data = config
            .vault_data_dir
            .clone()
            .or_else(|| config.state_dir.as_ref().map(|d| d.join("vaultwarden-data")))
            .unwrap_or_else(|| PathBuf::from("vaultwarden-data"));
        let vault = Arc::new(vault::VaultManager::new(config::VaultConfig::default(), config.runtime.clone(), config.state_dir.clone(), data));
        IdentityServices {
            shared: Arc::new(Shared {
                core: Mutex::new(None),
                idp: Mutex::new(config::IdpConfig::default()),
                sessions: sessions::SessionStore::default(),
                federation: federation::Federation::default(),
                oidc: oidc::Provider::default(),
                vault,
                tasks: Mutex::new(Vec::new()),
                config,
            }),
        }
    }

    /// The IdP configuration in force.
    pub fn idp(&self) -> config::IdpConfig {
        lock(&self.shared.idp).clone()
    }

    /// Replace the IdP configuration (tests; production reads it at serve).
    pub fn set_idp(&self, cfg: config::IdpConfig) {
        *lock(&self.shared.idp) = cfg;
    }

    pub fn core(&self) -> Option<CoreClient> {
        lock(&self.shared.core).clone()
    }

    fn read_idp_file(&self) -> Option<Value> {
        let dir = self.shared.config.idp_config_dir.as_ref()?;
        let raw = std::fs::read(dir.join(IDP_CONFIG_FILE)).ok()?;
        match serde_json::from_slice(&raw) {
            Ok(v) => Some(v),
            Err(e) => {
                tracing::warn!("Failed to load IdP config: {e}");
                // Python kept the defaults (an empty object loads as them).
                Some(Value::Object(Default::default()))
            }
        }
    }

    /// Serve: read the configuration, register `idp.validate_session` at
    /// `auth.browser_session`, start Vaultwarden.
    async fn serve(&self, core: &CoreClient) -> Result<(), HandlerError> {
        *lock(&self.shared.core) = Some(core.clone());
        let setting = core::setting(core, SETTING_IDP).await.map_err(HandlerError::from)?;
        let cfg = config::IdpConfig::load(self.read_idp_file().as_ref(), setting.as_ref());
        if cfg.enabled {
            tracing::info!("Identity Provider enabled (social providers: {})", cfg.social_providers.len());
        }
        self.set_idp(cfg);
        let vcfg = config::VaultConfig::from_setting(core::setting(core, SETTING_VAULT).await.map_err(HandlerError::from)?.as_ref());
        self.shared.vault.set_config(vcfg);
        self.shared.vault.load_persisted();
        if let Err(e) = core::register_extension(core, BROWSER_SESSION_POINT, rpc::VALIDATE_SESSION).await {
            tracing::warn!("extensions.register {BROWSER_SESSION_POINT}: {}", ozma_capability::fault::fault_name(e.fault));
        }
        let vault = self.shared.vault.clone();
        if self.shared.config.background {
            let c = core.clone();
            let h = tokio::spawn(async move {
                if vault.start(&c).await {
                    vault.health_loop().await;
                }
            });
            lock(&self.shared.tasks).push(h);
        } else {
            vault.start(core).await;
        }
        Ok(())
    }

    fn stop(&self) {
        for t in lock(&self.shared.tasks).drain(..) {
            t.abort();
        }
    }

    /// The core's extension call (`auth.browser_session` ->
    /// `idp.validate_session`) for a core that runs in process; over IPC
    /// the core sends `rpc` with caller `core`.
    pub fn core_callback(&self, method: &str, args: serde_json::Map<String, Value>) -> Result<Value, HandlerError> {
        rpc::call(self, "core", method, &args)
    }

    /// Dispatch a request with an explicit caller (tests, and the proposed
    /// `auth.authorize.public` route the shipped manifest does not have).
    pub async fn dispatch(&self, core: &CoreClient, request: HttpRequest, who: handlers::Who) -> HttpResponse {
        let req = request::Req::new(request);
        handlers::dispatch(self, core, req, who).await.into()
    }
}

#[async_trait]
impl Capability for IdentityServices {
    async fn lifecycle(&self, phase: Phase, cx: &Cx) -> Result<Option<String>, HandlerError> {
        match phase {
            Phase::Serve => self.serve(&cx.core).await?,
            Phase::Drain | Phase::Unregister => self.stop(),
            _ => {}
        }
        Ok(None)
    }

    async fn http(&self, request: HttpRequest, cx: Cx) -> Result<HttpResponse, HandlerError> {
        let who = handlers::Who::from_context(&request.context);
        Ok(self.dispatch(&cx.core, request, who).await)
    }

    async fn rpc(&self, request: RpcRequest, cx: Cx) -> Result<Value, HandlerError> {
        if request.contract != CONTRACT {
            return Err(HandlerError::fault(Fault::Unsupported, "unknown contract"));
        }
        rpc::dispatch(self, &cx, request).await
    }
}
