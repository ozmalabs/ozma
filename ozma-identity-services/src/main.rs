// SPDX-License-Identifier: AGPL-3.0-only
//! `ozma-identity-services-capability --manifest <signed manifest>
//! [--state-dir <dir>] [--idp-config-dir <dir>] [--vault-data-dir <dir>]
//! [--docker [--docker-binary <path>]]`
//!
//! IdentityServices as a process capability. Started by the controller's
//! workload backend with `OZMA_CAPABILITY_SOCKET` and
//! `OZMA_CAPABILITY_LAUNCH_HANDLE`, both removed from the environment before
//! anything else runs. The directories are the storage leases (until the
//! host delivers storage leases): `--state-dir` read-write state,
//! `--idp-config-dir` the `idp-config` lease (`idp_config.json`),
//! `--vault-data-dir` the `vault-data` lease.
//!
//! `--docker` admits the Docker CLI for Vaultwarden. Docker socket access is
//! root-equivalent on the host (VAULT-DOCKER): pass it only when local
//! policy admits the `docker` device lease. The setting
//! `identity-services.vaultwarden.runtime = "docker"` is needed as well.
//! Serves until the core closes the connection (unregister) or SIGTERM.

use std::sync::Arc;

use ozma_capability::manifest::ManifestDocument;
use ozma_capability::CapabilityRuntime;
use ozma_identity_services::{vault, Config, IdentityServices};

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")))
        .init();
    let (socket, handle) = ozma_capability::wire::take_launch_environment().map_err(|e| anyhow::anyhow!("launch environment: {e}"))?;
    let args: Vec<String> = std::env::args().collect();
    let manifest_path = arg(&args, "--manifest").ok_or_else(|| anyhow::anyhow!("--manifest is required"))?;
    let doc = ManifestDocument::from_value(serde_json::from_slice(&std::fs::read(&manifest_path)?)?).map_err(|e| anyhow::anyhow!("manifest {manifest_path}: {e}"))?;
    if doc.manifest.id != ozma_identity_services::CAPABILITY_ID {
        anyhow::bail!("manifest is for {}, not identity-services", doc.manifest.id);
    }
    let mut config = Config {
        state_dir: arg(&args, "--state-dir").map(Into::into),
        idp_config_dir: arg(&args, "--idp-config-dir").map(Into::into),
        vault_data_dir: arg(&args, "--vault-data-dir").map(Into::into),
        ..Config::default()
    };
    if args.iter().any(|a| a == "--docker") {
        tracing::warn!("Docker CLI admitted for Vaultwarden (root-equivalent on this host, VAULT-DOCKER)");
        config.runtime = Arc::new(vault::DockerCli { binary: arg(&args, "--docker-binary").unwrap_or_else(|| "docker".into()) });
    }
    let runtime = CapabilityRuntime::new(Arc::new(doc.manifest), Arc::new(IdentityServices::new(config)));
    let mut connection = runtime.connect_unix(&socket, &handle).await.map_err(|e| anyhow::anyhow!("connect to the core: {e}"))?;
    tracing::info!("identity-services capability connected to the core");
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        () = connection.closed() => tracing::info!("core closed the connection"),
        _ = term.recv() => tracing::info!("SIGTERM"),
    }
    Ok(())
}
