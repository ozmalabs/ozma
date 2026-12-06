// SPDX-License-Identifier: AGPL-3.0-only
//! Target-owned offline admission grants. Callers must supply a peer identity
//! authenticated by the local mesh and serialize admission with revocation.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, BufReader, Write};
use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use hmac::{Hmac, Mac};
use ozma_protocol::{codes, ApiError, ClientId, NodeId, Permission, PermissionSet, SessionSpec};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

/// Local policy for one grant. Timestamps use Unix seconds.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OfflineGrantScope {
    pub peer: NodeId,
    pub clients: BTreeSet<ClientId>,
    pub sources: BTreeSet<String>,
    pub permissions: PermissionSet,
    pub expires_at: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OfflineGrant {
    scope: OfflineGrantScope,
    verifier: [u8; 32],
    revoked: bool,
}

/// One store per target. Keep a single live instance per path; the owning
/// backend is responsible for coordinating access and stopping sessions.
pub struct OfflineGrantStore {
    path: PathBuf,
    grants: BTreeMap<String, OfflineGrant>,
}

impl OfflineGrantStore {
    pub fn open(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        let grants = match File::open(&path) {
            Ok(file) => serde_json::from_reader(BufReader::new(file))?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => return Err(error),
        };
        Ok(Self { path, grants })
    }

    /// Create a new grant and return its bearer secret once. IDs are never
    /// reused, including IDs reserved by revoked grants.
    pub fn issue(&mut self, id: &str, scope: OfflineGrantScope, now: u64) -> io::Result<String> {
        let allowed = PermissionSet::from_iter([Permission::View, Permission::Control]);
        if id.is_empty()
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            || self.grants.contains_key(id)
            || scope.peer.is_empty()
            || scope.clients.is_empty()
            || scope.clients.iter().any(ClientId::is_empty)
            || scope.sources.is_empty()
            || scope.sources.iter().any(|source| source.trim().is_empty())
            || scope.expires_at <= now
            || !scope.permissions.contains(Permission::View)
            || !scope.permissions.is_subset_of(&allowed)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid offline grant scope or duplicate ID",
            ));
        }

        let mut random = [0; 32];
        OsRng
            .try_fill_bytes(&mut random)
            .map_err(io::Error::other)?;
        let secret = URL_SAFE_NO_PAD.encode(random);
        let mut grants = self.grants.clone();
        grants.insert(
            id.to_owned(),
            OfflineGrant {
                scope,
                verifier: credential_mac(&secret).finalize().into_bytes().into(),
                revoked: false,
            },
        );
        self.save(grants)?;
        Ok(secret)
    }

    pub fn revoke(&mut self, id: &str) -> io::Result<bool> {
        let mut grants = self.grants.clone();
        let Some(grant) = grants.get_mut(id) else {
            return Ok(false);
        };
        if !grant.revoked {
            grant.revoked = true;
            self.save(grants)?;
        }
        Ok(true)
    }

    /// Authenticate and scope a request. Every track must name a concrete
    /// allowed source. The caller must resolve any implicit source first.
    pub fn authorize(
        &self,
        id: &str,
        secret: &str,
        peer: &NodeId,
        spec: &SessionSpec,
        now: u64,
    ) -> Result<&OfflineGrantScope, ApiError> {
        let scope = self.authenticate(id, secret, peer, now)?;
        if !scope.clients.contains(&spec.client_id)
            || !spec.required_permissions().is_subset_of(&scope.permissions)
            || spec.tracks.is_empty()
            || !spec.tracks.iter().all(|track| {
                track
                    .source_id
                    .as_ref()
                    .is_some_and(|source| scope.sources.contains(source))
            })
        {
            return Err(ApiError::new(
                codes::FORBIDDEN,
                "Session exceeds offline peer grant scope",
            ));
        }
        Ok(scope)
    }

    pub fn authenticate(
        &self,
        id: &str,
        secret: &str,
        peer: &NodeId,
        now: u64,
    ) -> Result<&OfflineGrantScope, ApiError> {
        let grant = self
            .grants
            .get(id)
            .filter(|grant| {
                grant.scope.peer == *peer
                    && credential_mac(secret).verify_slice(&grant.verifier).is_ok()
            })
            .ok_or_else(|| ApiError::new(codes::UNAUTHORIZED, "Unknown offline peer credential"))?;
        self.check_active(id, now)?;
        Ok(&grant.scope)
    }

    /// Recheck the grant ID stored in trusted session ownership state.
    pub fn check_active(&self, id: &str, now: u64) -> Result<(), ApiError> {
        let grant = self
            .grants
            .get(id)
            .ok_or_else(|| ApiError::new(codes::UNAUTHORIZED, "Unknown offline peer grant"))?;
        if grant.revoked {
            return Err(ApiError::new(
                codes::FORBIDDEN,
                "Offline peer grant was revoked",
            ));
        }
        if now >= grant.scope.expires_at {
            return Err(ApiError::new(
                codes::TOKEN_EXPIRED,
                "Offline peer grant expired",
            ));
        }
        Ok(())
    }

    fn save(&mut self, grants: BTreeMap<String, OfflineGrant>) -> io::Result<()> {
        let directory = self
            .path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer(&mut file, &grants)?;
        file.flush()?;
        file.as_file().sync_all()?;
        file.persist(&self.path)?;
        self.grants = grants;
        // The rename already took effect; keep memory consistent even if
        // synchronizing the directory subsequently fails.
        #[cfg(unix)]
        File::open(directory)?.sync_all()?;
        Ok(())
    }
}

fn credential_mac(secret: &str) -> Hmac<Sha256> {
    // The domain is public. Security comes from the generated 256-bit bearer;
    // HMAC's verification API provides constant-time digest comparison.
    let mut mac = Hmac::<Sha256>::new_from_slice(b"ozma-offline-peer-credential-v1")
        .expect("HMAC accepts keys of any size");
    mac.update(secret.as_bytes());
    mac
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> OfflineGrantScope {
        OfflineGrantScope {
            peer: NodeId::new("peer"),
            clients: BTreeSet::from([ClientId::new("client")]),
            sources: BTreeSet::from(["capture".into()]),
            permissions: PermissionSet::from_iter([Permission::View]),
            expires_at: 20,
        }
    }

    fn spec() -> SessionSpec {
        serde_json::from_value(serde_json::json!({
            "client_id": "client",
            "principal": "caller-provided",
            "tracks": [{"track_id": "video", "kind": "capture", "source_id": "capture"}],
            "audio": {"enabled": false, "mic": false, "format": ozma_protocol::AudioFormat::opus()},
            "input": {"keyboard": false, "pointer": "none", "gamepad": false, "touch": false, "pen": false, "clipboard": false},
        }))
        .unwrap()
    }

    #[test]
    fn persists_only_verifier_and_retains_revocations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("grants.json");
        let mut store = OfflineGrantStore::open(&path).unwrap();
        let secret = store.issue("grant", scope(), 10).unwrap();
        assert!(!std::fs::read_to_string(&path).unwrap().contains(&secret));
        drop(store);

        let mut store = OfflineGrantStore::open(&path).unwrap();
        assert!(store
            .authorize("grant", &secret, &scope().peer, &spec(), 19)
            .is_ok());
        assert_eq!(
            store.check_active("grant", 20).unwrap_err().code,
            codes::TOKEN_EXPIRED
        );
        assert!(store.revoke("grant").unwrap());
        drop(store);

        let mut store = OfflineGrantStore::open(path).unwrap();
        assert_eq!(
            store
                .authorize("grant", &secret, &scope().peer, &spec(), 19)
                .unwrap_err()
                .code,
            codes::FORBIDDEN
        );
        assert!(store.issue("grant", scope(), 10).is_err());
    }

    #[test]
    fn rejects_wrong_identity_and_out_of_scope_requests() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = OfflineGrantStore::open(dir.path().join("grants.json")).unwrap();
        let secret = store.issue("grant", scope(), 10).unwrap();
        let peer = scope().peer;
        let mut request = spec();
        for (credential, peer) in [
            ("bad", peer.clone()),
            (secret.as_str(), NodeId::new("other")),
        ] {
            assert_eq!(
                store
                    .authorize("grant", credential, &peer, &request, 11)
                    .unwrap_err()
                    .code,
                codes::UNAUTHORIZED
            );
        }
        request.client_id = ClientId::new("other");
        assert_eq!(
            store
                .authorize("grant", &secret, &peer, &request, 11)
                .unwrap_err()
                .code,
            codes::FORBIDDEN
        );
        request.client_id = ClientId::new("client");
        request.input.keyboard = true;
        assert_eq!(
            store
                .authorize("grant", &secret, &peer, &request, 11)
                .unwrap_err()
                .code,
            codes::FORBIDDEN
        );
        request.input.keyboard = false;
        request.tracks[0].source_id = None;
        assert_eq!(
            store
                .authorize("grant", &secret, &peer, &request, 11)
                .unwrap_err()
                .code,
            codes::FORBIDDEN
        );
    }
}
