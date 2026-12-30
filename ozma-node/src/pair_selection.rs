// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Explicit local provisioning for one Linux window and one dedicated camera.
//! No selector, paths or credentials are accepted over the peer listener.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{ensure, Context, Result};
use ozma_api::NodeBackend;
use ozma_auth::offline_grant::OfflineGrantScope;
use ozma_capture::{v4l2::IsolatedCameraProvider, CaptureRegistry, IsolatedWindowProvider};
use ozma_protocol::{ClientId, NodeId, Permission, PermissionSet};
use serde::Deserialize;

use crate::{backend::SessionBackend, offline_admission::Config};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    peer: NodeId,
    client: ClientId,
    display: String,
    xid: u32,
    camera: PathBuf,
    generation: u64,
    expires_at: u64,
    output: PathBuf,
}

impl Selection {
    pub(crate) fn load(config: Option<&Config>) -> Result<Option<Self>> {
        let Some(path) = std::env::var_os("OZMA_REQUIRED_PAIR_CONFIG") else {
            return Ok(None);
        };
        let mesh = config.context("Required pair needs offline mesh admission")?;
        ensure!(
            matches!(mesh.listen.ip(), std::net::IpAddr::V4(ip) if ip.octets()[0] == 10)
                && mesh.listen.port() == 17385,
            "Pair receiver requires a 10/8 mesh listener on port 17385"
        );
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file()
                && metadata.mode() & 0o077 == 0
                && metadata.uid() == unsafe { libc::geteuid() },
            "Selection must be an owner-private regular file"
        );
        let selected: Self = serde_json::from_reader(file)?;
        ensure!(
            mesh.peers.values().any(|p| p == &selected.peer),
            "Unknown selected mesh peer"
        );
        let now = UNIX_EPOCH.elapsed()?.as_secs();
        ensure!(
            selected.generation > 0
                && !selected.client.is_empty()
                && selected.expires_at > now
                && selected.expires_at - now <= 1800,
            "Use a positive generation, named client and at most 30 minutes"
        );
        private_parent(&selected.output)?;
        ensure!(
            !selected.output.try_exists()?,
            "Offer destination already exists"
        );
        Ok(Some(selected))
    }

    pub(crate) fn install(
        self,
        backend: SessionBackend,
        origin: std::net::SocketAddr,
    ) -> Result<SessionBackend> {
        let registry = CaptureRegistry::new()
            .with(
                IsolatedWindowProvider::select("selected-window", &self.display, self.xid)
                    .map_err(|_| anyhow::anyhow!("Could not pin selected window"))?,
            )
            .with(
                IsolatedCameraProvider::pin(&self.camera)
                    .map_err(|_| anyhow::anyhow!("Could not pin selected camera"))?,
            );
        let backend = backend.with_selected_pair(registry);
        self.issue(&backend, origin, None, None)?;
        Ok(backend)
    }

    fn issue(
        &self,
        backend: &SessionBackend,
        origin: std::net::SocketAddr,
        registry: Option<CaptureRegistry>,
        recipient_sha256: Option<&str>,
    ) -> Result<()> {
        let camera = format!("isolated:{}", self.camera.display());
        let scope = |source: &str| OfflineGrantScope {
            peer: self.peer.clone(),
            clients: [self.client.clone()].into(),
            sources: [source.to_owned()].into(),
            permissions: PermissionSet::from_iter([Permission::View]),
            expires_at: self.expires_at,
        };
        let tag = rand::random::<u128>();
        let left = format!("window-{tag:x}");
        let right = format!("camera-{tag:x}");
        let [a, b] = backend
            .issue_selected_pair(
                [
                    (&left, scope("selected-window"), self.generation),
                    (&right, scope(&camera), self.generation),
                ],
                registry,
            )
            .map_err(|e| anyhow::anyhow!("Pair provisioning failed: {}", e.message))?;
        let mut offer = serde_json::json!({
            "target": backend.capabilities().node_id, "origin":format!("http://{origin}"),
            "client": self.client,"window":"selected-window", "camera":camera,"recipient":self.peer,
            "expires_at": self.expires_at,"credentials":[format!("{left}.{a}"),format!("{right}.{b}")]
        });
        if let Some(pin) = recipient_sha256 {
            offer["recipient_sha256"] = pin.into();
        }
        if let Err(error) = publish(&self.output, &offer) {
            backend
                .revoke_offline_grant(&left)
                .map_err(|_| anyhow::anyhow!("Offer publication and rollback failed"))?;
            return Err(error);
        }
        Ok(())
    }
}

fn private_parent(path: &Path) -> Result<&Path> {
    let dir = path.parent().context("Missing offer directory")?;
    let meta = fs::symlink_metadata(dir)?;
    ensure!(
        path.is_absolute()
            && meta.is_dir()
            && meta.mode() & 0o077 == 0
            && meta.uid() == unsafe { libc::geteuid() },
        "Use an absolute path inside a private directory owned by the node user"
    );
    Ok(dir)
}

fn publish(path: &Path, offer: &serde_json::Value) -> Result<()> {
    let dir = private_parent(path)?;
    let scratch = dir.join(format!(".offer-{:x}", rand::random::<u128>()));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&scratch)?;
    let result = (|| -> Result<()> {
        file.write_all(&serde_json::to_vec(offer)?)?;
        file.sync_all()?;
        fs::hard_link(&scratch, path)?;
        Ok(())
    })();
    fs::remove_file(scratch)?;
    result?;
    fs::File::open(dir)?.sync_all()?;
    Ok(())
}

mod picker;
pub(crate) use picker::Picker;

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn private_offer_is_complete_and_never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pair.json");
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(publish(&path, &serde_json::json!({})).is_err());
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let first = serde_json::json!({"target":"fixture"});
        publish(&path, &first).unwrap();
        assert!(publish(&path, &serde_json::json!({"target":"other"})).is_err());
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(&path).unwrap()).unwrap(),
            first
        );
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
