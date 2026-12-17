// SPDX-License-Identifier: AGPL-3.0-only
//! `ozma-grid-capability --manifest <signed manifest> [--holder rust]`
//!
//! The grid as a process capability. Started by the controller's workload
//! backend with `OZMA_CAPABILITY_SOCKET`, `OZMA_CAPABILITY_LAUNCH_HANDLE`
//! and, for a 1.0 worker, the lease grant in `OZMA_LEASES`; all three are
//! removed from the environment before anything else runs. On ABI 1.1 the
//! grant arrives in `register`. Serves until the core closes the
//! connection (unregister) or SIGTERM.

use std::sync::Arc;

use ozma_capability::manifest::ManifestDocument;
use ozma_capability::CapabilityRuntime;
use ozma_grid::{GridCapability, GridConfig, LeaseGrant};

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    // Secrets and grants leave the environment first.
    let (socket, handle) = ozma_capability::wire::take_launch_environment()
        .map_err(|e| anyhow::anyhow!("launch environment: {e}"))?;
    let leases = LeaseGrant::take_optional_from_environment()?;
    let args: Vec<String> = std::env::args().collect();
    let manifest_path = arg(&args, "--manifest").ok_or_else(|| anyhow::anyhow!("--manifest is required"))?;
    let holder = arg(&args, "--holder").unwrap_or_else(|| "rust".into());
    let doc = ManifestDocument::from_value(serde_json::from_slice(&std::fs::read(&manifest_path)?)?)
        .map_err(|e| anyhow::anyhow!("manifest {manifest_path}: {e}"))?;
    if doc.manifest.id != ozma_grid::CAPABILITY_ID {
        anyhow::bail!("manifest is for {}, not grid", doc.manifest.id);
    }
    let capability = Arc::new(GridCapability::new(GridConfig { leases, holder }));
    let runtime = CapabilityRuntime::new(Arc::new(doc.manifest), capability);
    let mut connection = runtime
        .connect_unix(&socket, &handle)
        .await
        .map_err(|e| anyhow::anyhow!("connect to the core: {e}"))?;
    tracing::info!("grid capability connected to the core");
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        () = connection.closed() => tracing::info!("core closed the connection"),
        _ = term.recv() => tracing::info!("SIGTERM"),
    }
    Ok(())
}
