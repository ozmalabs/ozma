// SPDX-License-Identifier: AGPL-3.0-only
//! Command line and environment configuration.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use clap::Parser;

/// Production listen address: the controller API port.
pub const DEFAULT_LISTEN: &str = "0.0.0.0:7380";
/// Default state directory of the Rust core (not the Python controller's).
pub const DEFAULT_STATE_DIR: &str = "/var/lib/ozma/controller-core";

/// Ozma controller core (B3): serves the controller API and forwards every
/// route to the unchanged Python controller, run as the `legacy` capability.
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

    /// Transitional credential pass-through for the `legacy` capability
    /// (removed at C1). The Python controller still authenticates, so the
    /// core forwards `authorization`, `cookie` and `proxy-authorization` to
    /// it and requires no principal. `false` is refused until the core
    /// authenticates (C1).
    #[arg(long, env = "OZMA_CONTROLLER_LEGACY_PASSTHROUGH", default_value_t = true, action = clap::ArgAction::Set)]
    pub legacy_passthrough: bool,

    /// How long the legacy worker may take to import and start every
    /// controller service before it connects to the core.
    #[arg(long, env = "OZMA_CONTROLLER_CONNECT_TIMEOUT_SECS", default_value_t = 180)]
    pub connect_timeout_secs: u64,

    /// How long the legacy worker gets to run its shutdown sequence after
    /// SIGTERM before it is killed.
    #[arg(long, env = "OZMA_CONTROLLER_STOP_TIMEOUT_SECS", default_value_t = 30)]
    pub stop_timeout_secs: u64,

    /// Core-local configuration file (JSON): which implementation serves
    /// the capabilities split out of the legacy controller
    /// (`{"grid": {"implementation": "legacy" | "python" | "rust"}}`), their
    /// leases, and the legacy authentication shim. Re-read on SIGHUP, which
    /// switches `grid.implementation` while the controller runs.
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

/// The core-local configuration file (`--core-config`).
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoreConfig {
    #[serde(default)]
    pub grid: crate::grid::GridSettings,
    #[serde(default)]
    pub auth: AuthSettings,
    /// Answer 401 and 403 for split-out routes with the legacy controller's
    /// bodies (`{"error": "Authentication required", ...}`,
    /// `{"detail": {"code": "insufficient_scope", ...}}`) and its scope
    /// rule, instead of the A4 fault bodies. Default on until C1.
    #[serde(default = "default_true")]
    pub legacy_error_bodies: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthSettings {
    #[serde(default)]
    pub legacy_jwt: Option<crate::auth::LegacyJwtConfig>,
}

impl CoreConfig {
    pub fn load(path: Option<&std::path::Path>) -> anyhow::Result<Self> {
        let Some(path) = path else {
            return Ok(Self {
                legacy_error_bodies: true,
                ..Default::default()
            });
        };
        let text = std::fs::read(path).map_err(|e| anyhow::anyhow!("core config {}: {e}", path.display()))?;
        serde_json::from_slice(&text).map_err(|e| anyhow::anyhow!("core config {}: {e}", path.display()))
    }
}

impl Config {
    pub fn connect_timeout(&self) -> Duration {
        Duration::from_secs(self.connect_timeout_secs)
    }

    pub fn stop_timeout(&self) -> Duration {
        Duration::from_secs(self.stop_timeout_secs)
    }

    /// Refuse settings B3 cannot honour.
    pub fn validate(&self) -> anyhow::Result<()> {
        if !self.legacy_passthrough {
            anyhow::bail!(
                "legacy_passthrough=false needs core authentication, which arrives at C1; \
                 in B3 the Python controller authenticates every request"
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
