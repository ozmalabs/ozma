//! WireGuard relay tunnel management.
//!
//! After registration the Connect API returns relay peer parameters.
//! This module writes a `wg-quick` config file and brings up the interface.

use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::PathBuf;
use tokio::fs;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tracing::{info, warn};

/// Relay parameters returned by the Connect `/agents/register` endpoint.
#[derive(Debug, Clone, Deserialize)]
pub struct RelayParams {
    /// WireGuard IP assigned to this agent on the mesh overlay.
    pub assigned_ip: String,
    /// Relay server endpoint, e.g. `relay.ozma.dev:51820`.
    pub relay_endpoint: String,
    /// Relay server WireGuard public key (base64).
    pub relay_public_key: String,
    /// Allowed IP ranges to route through the tunnel, e.g. `10.100.0.0/16`.
    pub allowed_ips: String,
}

fn config_path() -> PathBuf {
    PathBuf::from("/etc/wireguard/ozma-relay.conf")
}

const MAX_COMMAND_OUTPUT: usize = 64 * 1024;

async fn run_wg_quick(args: &[&str]) -> Result<std::process::Output> {
    let mut child = Command::new("wg-quick")
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .context("spawn wg-quick")?;
    let mut stdout = child.stdout.take().context("capture wg-quick stdout")?;
    let mut stderr = child.stderr.take().context("capture wg-quick stderr")?;
    let (stdout, stderr) = tokio::join!(read_bounded(&mut stdout), read_bounded(&mut stderr));
    let status = child.wait().await.context("wait for wg-quick")?;
    Ok(std::process::Output {
        status,
        stdout: stdout?,
        stderr: stderr?,
    })
}

async fn read_bounded<R: tokio::io::AsyncRead + Unpin>(reader: &mut R) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(MAX_COMMAND_OUTPUT.min(4096));
    reader
        .take((MAX_COMMAND_OUTPUT + 1) as u64)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() > MAX_COMMAND_OUTPUT {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "wg-quick output exceeds the configured size limit",
        ));
    }
    Ok(bytes)
}

/// Bring up (or reconfigure) the WireGuard relay tunnel via wg-quick.
///
/// Writes a `wg-quick` config file and calls `wg-quick up ozma-relay`.
/// Returns the assigned overlay IP on success.
pub async fn setup(params: &RelayParams, private_key_b64: &str) -> Result<String> {
    info!(
        assigned_ip = %params.assigned_ip,
        endpoint    = %params.relay_endpoint,
        "Setting up WireGuard relay tunnel"
    );

    let config = format!(
        "[Interface]\nPrivateKey = {}\nAddress = {}\n\n[Peer]\nPublicKey = {}\nEndpoint = {}\nAllowedIPs = {}\nPersistentKeepalive = 25\n",
        private_key_b64,
        params.assigned_ip,
        params.relay_public_key,
        params.relay_endpoint,
        params.allowed_ips,
    );

    fs::write(config_path(), config)
        .await
        .context("Write WireGuard relay config")?;

    // Tear down first in case it was already up, ignore errors.
    let _ = run_wg_quick(&["down", "ozma-relay"]).await;

    let out = run_wg_quick(&["up", "ozma-relay"])
        .await
        .context("wg-quick up ozma-relay")?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("wg-quick up failed: {stderr}");
    }

    info!(assigned_ip = %params.assigned_ip, "Relay tunnel up");
    Ok(params.assigned_ip.clone())
}

/// Tear down the relay tunnel interface.
pub async fn teardown() {
    let out = run_wg_quick(&["down", "ozma-relay"]).await;

    match out {
        Ok(o) if !o.status.success() => {
            warn!(
                "wg-quick down ozma-relay: {}",
                String::from_utf8_lossy(&o.stderr)
            );
        }
        Err(e) => warn!("Failed to run wg-quick: {e}"),
        _ => {}
    }

    let _ = fs::remove_file(config_path()).await;
}

#[cfg(test)]
mod tests {
    use super::{read_bounded, MAX_COMMAND_OUTPUT};

    #[tokio::test]
    async fn command_output_rejects_oversized_stream() {
        let mut input = &vec![b'x'; MAX_COMMAND_OUTPUT + 1][..];
        let error = read_bounded(&mut input)
            .await
            .expect_err("oversized output must be rejected");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }
}
