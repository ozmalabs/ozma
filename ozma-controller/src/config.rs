// SPDX-License-Identifier: AGPL-3.0-only
//! Command line and environment configuration, and the core-local
//! configuration file.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use clap::Parser;
use serde_json::Value;

use crate::cors::CorsPolicy;
use crate::selection::{CapabilitySettings, Implementation};

/// Production listen address: the controller API port.
pub const DEFAULT_LISTEN: &str = "0.0.0.0:7380";
/// Default state directory of the Rust core (not the Python controller's).
pub const DEFAULT_STATE_DIR: &str = "/var/lib/ozma/controller-core";

/// Ozma controller core: authenticates and serves the controller API; the
/// core serves auth, users, nodes, tokens and focus, and forwards every
/// other route to the unchanged Python controller, run as the `legacy`
/// capability (or to a split-out capability, B6).
///
/// Arguments after `--` go to `controller/main.py` unchanged (for example
/// `-- --virtual-only --debug`). `--host` and `--port` are not accepted
/// there: the core owns the listen address and passes it to the Python
/// controller as `OZMA_API_HOST`/`OZMA_API_PORT`, so mDNS and WireGuard
/// peering announce the edge's port.
#[derive(Debug, Clone, Parser)]
#[command(name = "ozma-controller", version)]
pub struct Config {
    /// Address the controller API listens on.
    #[arg(long, env = "OZMA_CONTROLLER_LISTEN", default_value = DEFAULT_LISTEN)]
    pub listen: SocketAddr,

    /// State directory of the core: development signing key, signed legacy
    /// manifest, capability socket. Created with mode 0700.
    #[arg(long, env = "OZMA_CONTROLLER_STATE_DIR", default_value = DEFAULT_STATE_DIR)]
    pub state_dir: PathBuf,

    /// Python interpreter that runs the legacy controller (needs the
    /// controller's requirements and the `ozma_capability` package).
    #[arg(long, env = "OZMA_CONTROLLER_PYTHON", default_value = "python3")]
    pub python: PathBuf,

    /// The Python controller directory (the one holding `main.py`).
    #[arg(long, env = "OZMA_CONTROLLER_DIR", default_value = "controller")]
    pub controller_dir: PathBuf,

    /// Source directory of the `ozma_capability` Python package, prepended
    /// to `PYTHONPATH`. Not needed when the interpreter has it installed.
    #[arg(long, env = "OZMA_CAPABILITY_PYTHON_SRC")]
    pub capability_sdk: Option<PathBuf>,

    /// The core authenticates every request (plan node C1; the default
    /// since INT-1): users, JWTs, scopes, node credentials. It serves `POST
    /// /api/v1/auth/token`, the user routes and the node, token and focus
    /// routes itself, strips credentials and forwards principal, scopes and
    /// `auth_method` to the `legacy` capability, whose launcher maps them
    /// onto the Python controller's auth context. Kept as a flag so existing
    /// command lines (`--core-auth`) still parse; `false` is refused: the B3
    /// credential pass-through (`legacy_passthrough`) was removed at INT-1.
    #[arg(long, env = "OZMA_CONTROLLER_CORE_AUTH", default_value_t = true, action = clap::ArgAction::Set, num_args = 0..=1, default_missing_value = "true")]
    pub core_auth: bool,

    /// Also write node tokens in the plain Python layout
    /// (`OZMA_NODE_TOKEN_STORE` or `<controller>/node_tokens.json`, mode
    /// 0600) after every registry change, besides the core's sealed store.
    /// Transitional (C4 README, "C2 integration"): main.py still reads
    /// that file for its node-token handlers and outbound node calls until
    /// C6. Turn it off once nothing in Python reads node tokens.
    #[arg(long, env = "OZMA_CONTROLLER_LEGACY_NODE_TOKENS", default_value_t = true, action = clap::ArgAction::Set, num_args = 0..=1, default_missing_value = "true")]
    pub legacy_node_tokens: bool,

    /// Run the host's mDNS in the core (plan node C8, DISC-MDNS-CORE): one
    /// UDP 5353 endpoint, the `_ozma._udp` node feed into the registry, the
    /// `_ozma-ctrl._tcp` announcement signed with the controller identity,
    /// and `mdns.browse` / `mdns.service_changed` for capabilities. The
    /// legacy capability is then started with `--core-mdns`, so main.py's
    /// `DiscoveryService` opens no zeroconf socket and its peer browser and
    /// `peers/discover` use the core's browse. Off by default until the
    /// discovery cut; see `src/core_mdns.rs` for the environment it reads.
    #[arg(long, env = "OZMA_CONTROLLER_CORE_MDNS", default_value_t = false, action = clap::ArgAction::Set, num_args = 0..=1,
          default_missing_value = "true", value_parser = clap::builder::BoolishValueParser::new())]
    pub core_mdns: bool,

    /// How long the legacy worker may take to import and start every
    /// controller service before it connects to the core.
    #[arg(long, env = "OZMA_CONTROLLER_CONNECT_TIMEOUT_SECS", default_value_t = 180)]
    pub connect_timeout_secs: u64,

    /// How long the legacy worker gets to run its shutdown sequence after
    /// SIGTERM before it is killed.
    #[arg(long, env = "OZMA_CONTROLLER_STOP_TIMEOUT_SECS", default_value_t = 30)]
    pub stop_timeout_secs: u64,

    /// Core-local configuration file (JSON): which implementation serves
    /// each capability (`{"capabilities": {"<id>": {"implementation":
    /// "legacy" | "python" | "rust-process" | "rust-inproc"}}}`), their
    /// leases, the legacy authentication shim, CORS and the error profile.
    /// Re-read on SIGHUP, which switches every capability whose
    /// implementation changed while the controller runs.
    #[arg(long, env = "OZMA_CONTROLLER_CORE_CONFIG")]
    pub core_config: Option<PathBuf>,

    /// Serve this ASGI application (`module:attribute`) instead of
    /// `controller/main.py`. For tests of the edge only.
    #[arg(long, hide = true)]
    pub legacy_asgi_app: Option<String>,

    /// Arguments passed to `controller/main.py`.
    #[arg(last = true)]
    pub controller_args: Vec<String>,
}

/// The edge's own error answers (A4.4 `error_profile`, core-local, applied
/// only at the edge; capabilities always see A4 semantics).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ErrorProfile {
    /// What legacy clients see: 401 `{"error": "Authentication required",
    /// "auth_enabled": true}`, 403 `{"detail": {"code":
    /// "insufficient_scope", ...}}`, 404 `{"detail": "Not Found"}`, 405
    /// `{"detail": "Method Not Allowed"}`, and the legacy scope rule (admin
    /// implies every scope, otherwise exact). Default.
    #[default]
    Legacy,
    /// The A4 fault bodies and the scope hierarchy.
    A4,
}

/// The core-local configuration file (`--core-config`), as written.
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CoreConfigFile {
    #[serde(default)]
    capabilities: BTreeMap<String, CapabilitySettings>,
    /// P1's `grid` section (`implementation: legacy | python | rust` with
    /// `rust_mode`), kept so P1 configurations and its gate run unchanged.
    #[serde(default)]
    grid: Option<P1GridSettings>,
    #[serde(default)]
    auth: AuthSettings,
    #[serde(default)]
    error_profile: Option<ErrorProfile>,
    /// P1's switch: `true` is `error_profile: legacy`, `false` is `a4`.
    #[serde(default)]
    legacy_error_bodies: Option<bool>,
    #[serde(default)]
    cors: Option<CorsPolicy>,
    /// Deployment allow-list for capability-owned Host routes.
    #[serde(default)]
    host_routes: BTreeMap<String, Vec<String>>,
}

/// P1's `grid` section.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct P1GridSettings {
    #[serde(default = "p1_legacy")]
    implementation: String,
    #[serde(default)]
    rust_mode: Option<String>,
    #[serde(default)]
    rust_worker: Option<PathBuf>,
    #[serde(default)]
    python: Option<PathBuf>,
    #[serde(default)]
    controller_dir: Option<PathBuf>,
    #[serde(default)]
    storage: Option<PathBuf>,
    #[serde(default)]
    settings: BTreeMap<String, Value>,
    #[serde(default)]
    egress: BTreeMap<String, Vec<String>>,
    #[serde(default = "default_true")]
    mdns: bool,
    #[serde(default = "crate::selection::default_drain")]
    drain_timeout_ms: u64,
}

fn p1_legacy() -> String {
    "legacy".into()
}

fn default_true() -> bool {
    true
}

impl P1GridSettings {
    fn into_settings(self) -> anyhow::Result<CapabilitySettings> {
        let implementation = match (self.implementation.as_str(), self.rust_mode.as_deref()) {
            ("legacy", _) => Implementation::Legacy,
            ("python", _) => Implementation::Python,
            ("rust", None | Some("process")) => Implementation::RustProcess,
            ("rust", Some("in-process")) => Implementation::RustInproc,
            (i, m) => anyhow::bail!("grid.implementation {i:?} with rust_mode {m:?} is not valid"),
        };
        let mut s = CapabilitySettings {
            implementation,
            python: self.python,
            rust_worker: self.rust_worker,
            controller_dir: self.controller_dir,
            settings: self.settings,
            egress: self.egress,
            drain_timeout_ms: self.drain_timeout_ms,
            ..Default::default()
        };
        if let Some(dir) = self.storage {
            s.storage.insert("state".into(), dir);
        }
        s.ports.insert("mdns".into(), self.mdns);
        Ok(s)
    }
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthSettings {
    #[serde(default)]
    pub legacy_jwt: Option<crate::auth::LegacyJwtConfig>,
}

/// The core-local configuration, resolved.
#[derive(Debug, Clone, Default)]
pub struct CoreConfig {
    /// Per capability ID; capabilities not listed are `legacy`.
    pub capabilities: BTreeMap<String, CapabilitySettings>,
    pub auth: AuthSettings,
    pub error_profile: ErrorProfile,
    pub cors: CorsPolicy,
    /// Deployment allow-list for capability-owned Host routes.
    pub host_routes: BTreeMap<String, Vec<String>>,
}

impl CoreConfig {
    pub fn load(path: Option<&std::path::Path>) -> anyhow::Result<Self> {
        let Some(path) = path else {
            return Ok(Self::default());
        };
        let text = std::fs::read(path).map_err(|e| anyhow::anyhow!("core config {}: {e}", path.display()))?;
        Self::parse(&text).map_err(|e| anyhow::anyhow!("core config {}: {e:#}", path.display()))
    }

    pub fn parse(text: &[u8]) -> anyhow::Result<Self> {
        let file: CoreConfigFile = serde_json::from_slice(text)?;
        let mut capabilities = file.capabilities;
        if let Some(grid) = file.grid {
            if capabilities.contains_key(crate::grid::GRID_ID) {
                anyhow::bail!("give either grid (P1) or capabilities.grid, not both");
            }
            capabilities.insert(crate::grid::GRID_ID.into(), grid.into_settings()?);
        }
        for (id, s) in &capabilities {
            crate::catalog::check_selectable(id, s.implementation)?;
        }
        let error_profile = match (file.error_profile, file.legacy_error_bodies) {
            (Some(p), None) => p,
            (None, Some(true)) | (None, None) => ErrorProfile::Legacy,
            (None, Some(false)) => ErrorProfile::A4,
            (Some(p), Some(b)) if (p == ErrorProfile::Legacy) == b => p,
            (Some(_), Some(_)) => anyhow::bail!("error_profile and legacy_error_bodies disagree"),
        };
        Ok(Self {
            capabilities,
            auth: file.auth,
            error_profile,
            cors: file.cors.unwrap_or_default(),
            host_routes: file.host_routes,
        })
    }

    /// The settings of `id` (defaults: `legacy`).
    pub fn capability(&self, id: &str) -> CapabilitySettings {
        self.capabilities.get(id).cloned().unwrap_or_default()
    }

    /// Whether any capability is served by something other than `legacy`.
    pub fn any_split(&self) -> bool {
        self.capabilities.values().any(|s| s.implementation != Implementation::Legacy)
    }
}

impl Config {
    pub fn connect_timeout(&self) -> Duration {
        Duration::from_secs(self.connect_timeout_secs)
    }

    pub fn stop_timeout(&self) -> Duration {
        Duration::from_secs(self.stop_timeout_secs)
    }

    /// Refuse settings the core cannot honour.
    pub fn validate(&self) -> anyhow::Result<()> {
        if !self.core_auth {
            anyhow::bail!(
                "--core-auth=false is no longer supported: the core authenticates every request since INT-1 \
                 and the B3 credential pass-through (legacy_passthrough) was removed"
            );
        }
        for arg in &self.controller_args {
            let name = arg.split('=').next().unwrap_or(arg);
            if name == "--host" || name == "--port" {
                anyhow::bail!(
                    "{name} is not passed to main.py: the core owns the listen address (use --listen)"
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p1_grid_section_is_an_alias() {
        let c = CoreConfig::parse(br#"{"grid": {"implementation": "rust", "rust_mode": "process", "storage": "/s", "mdns": false}, "legacy_error_bodies": true}"#).unwrap();
        let g = c.capability("grid");
        assert_eq!(g.implementation, Implementation::RustProcess);
        assert_eq!(g.storage["state"], PathBuf::from("/s"));
        assert!(!g.ports["mdns"]);
        assert_eq!(c.error_profile, ErrorProfile::Legacy);
        let c = CoreConfig::parse(br#"{"grid": {"implementation": "rust", "rust_mode": "in-process"}, "legacy_error_bodies": false}"#).unwrap();
        assert_eq!((c.capability("grid").implementation, c.error_profile), (Implementation::RustInproc, ErrorProfile::A4));
        assert!(CoreConfig::parse(br#"{"grid": {}, "capabilities": {"grid": {}}}"#).is_err());
    }

    #[test]
    fn generic_selection() {
        let c = CoreConfig::parse(
            br#"{"capabilities": {"grid": {"implementation": "rust-inproc"}, "discovery": {"implementation": "python"},
                 "audio": {"implementation": "legacy"}}, "error_profile": "a4"}"#,
        )
        .unwrap();
        assert_eq!(c.capability("discovery").implementation, Implementation::Python);
        assert_eq!(c.capability("media").implementation, Implementation::Legacy);
        assert!(c.any_split());
        // Known capability without that implementation; unknown capability.
        assert!(CoreConfig::parse(br#"{"capabilities": {"audio": {"implementation": "python"}}}"#).is_err());
        assert!(CoreConfig::parse(br#"{"capabilities": {"discovery": {"implementation": "rust-process"}}}"#).is_err());
        assert!(CoreConfig::parse(br#"{"capabilities": {"nope": {}}}"#).is_err());
        assert!(CoreConfig::parse(br#"{"error_profile": "a4", "legacy_error_bodies": true}"#).is_err());
    }

    #[test]
    fn host_routes_policy_is_loaded_and_defaults_empty() {
        let config = CoreConfig::parse(
            br#"{"host_routes":{"network-services":["panel.example.test","*.apps.example.test"]}}"#,
        )
        .unwrap();
        assert_eq!(
            config.host_routes["network-services"],
            ["panel.example.test", "*.apps.example.test"]
        );
        assert!(CoreConfig::parse(br#"{}"#).unwrap().host_routes.is_empty());
        assert!(CoreConfig::parse(br#"{"host_routes":{"network-services":"panel.example.test"}}"#).is_err());
    }
}
