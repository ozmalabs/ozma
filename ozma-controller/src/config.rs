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

    /// EXPERIMENTAL (plan node C1): the core authenticates every request
    /// (users, JWTs, scopes, node credentials), serves `POST
    /// /api/v1/auth/token` and the user routes itself, strips credentials
    /// and forwards principal and scopes to the `legacy` capability, whose
    /// launcher maps them onto the Python controller's auth context.
    /// Without it the B3 transitional credential pass-through applies (the
    /// `legacy_passthrough` setting is gone: pass-through is on exactly when
    /// core auth is off).
    #[arg(long, env = "OZMA_CONTROLLER_CORE_AUTH", default_value_t = false, action = clap::ArgAction::Set, num_args = 0..=1, default_missing_value = "true")]
    pub core_auth: bool,

    /// How long the legacy worker may take to import and start every
    /// controller service before it connects to the core.
    #[arg(long, env = "OZMA_CONTROLLER_CONNECT_TIMEOUT_SECS", default_value_t = 180)]
    pub connect_timeout_secs: u64,

    /// How long the legacy worker gets to run its shutdown sequence after
    /// SIGTERM before it is killed.
    #[arg(long, env = "OZMA_CONTROLLER_STOP_TIMEOUT_SECS", default_value_t = 30)]
    pub stop_timeout_secs: u64,

    /// Serve this ASGI application (`module:attribute`) instead of
    /// `controller/main.py`. For tests of the edge only.
    #[arg(long, hide = true)]
    pub legacy_asgi_app: Option<String>,

    /// Arguments passed to `controller/main.py`.
    #[arg(last = true)]
    pub controller_args: Vec<String>,
}

impl Config {
    pub fn connect_timeout(&self) -> Duration {
        Duration::from_secs(self.connect_timeout_secs)
    }

    pub fn stop_timeout(&self) -> Duration {
        Duration::from_secs(self.stop_timeout_secs)
    }

    /// The B3 transitional credential pass-through: on exactly when the core
    /// does not authenticate.
    pub fn legacy_passthrough(&self) -> bool {
        !self.core_auth
    }

    /// Refuse settings the core cannot honour.
    pub fn validate(&self) -> anyhow::Result<()> {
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
