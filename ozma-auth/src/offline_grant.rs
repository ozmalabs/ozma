// SPDX-License-Identifier: AGPL-3.0-only
//! Target-owned offline admission grants. Callers must supply a peer identity
//! authenticated by the local mesh and serialize admission with revocation.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, BufReader, Write};
use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use hmac::{Hmac, Mac};
use ozma_protocol::{
    codes, ApiError, ClientId, NodeId, Permission, PermissionSet, SessionSpec, TrackKind,
};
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FederationBinding {
    pub target: NodeId,
    pub incarnation: String,
    pub generation: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OfflineGrant {
    scope: OfflineGrantScope,
    verifier: [u8; 32],
    revoked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    federation: Option<FederationBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    required_partner: Option<String>,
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
        self.issue_inner(id, scope, None, now)
    }

    /// A live binding must be explicitly withdrawn before reissue. Generation
    /// history survives revocation, expiry and changes of incarnation.
    pub fn issue_federated(
        &mut self,
        id: &str,
        scope: OfflineGrantScope,
        binding: FederationBinding,
        now: u64,
    ) -> io::Result<String> {
        self.validate_federation(&scope, &binding, now)?;
        self.issue_inner(id, scope, Some(binding), now)
    }

    /// Provision two mutually required credentials in one store update.
    /// Returned secrets follow the supplied member order.
    pub fn issue_pair(
        &mut self,
        members: [(&str, OfflineGrantScope, FederationBinding); 2],
        now: u64,
    ) -> io::Result<[String; 2]> {
        self.issue_pair_inner(members, now, false)
    }

    /// One interactive slot per target. Check persistent history even after a
    /// restart, when the previous process's pinned providers are gone.
    pub fn issue_picker_pair(
        &mut self,
        members: [(&str, OfflineGrantScope, FederationBinding); 2],
        now: u64,
    ) -> io::Result<[String; 2]> {
        self.issue_pair_inner(members, now, true)
    }

    fn issue_pair_inner(
        &mut self,
        members: [(&str, OfflineGrantScope, FederationBinding); 2],
        now: u64,
        exclusive: bool,
    ) -> io::Result<[String; 2]> {
        let [(a, left, first), (b, right, second)] = members;
        if a == b
            || first.target != second.target
            || left.peer != right.peer
            || left.clients != right.clients
            || left.sources == right.sources
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid federation pair",
            ));
        }
        self.validate_federation(&left, &first, now)?;
        self.validate_federation(&right, &second, now)?;
        let mut grants = self.grants.clone();
        if exclusive {
            for grant in grants.values_mut().filter(|g| {
                !g.revoked
                    && g.required_partner.is_some()
                    && g.federation
                        .as_ref()
                        .is_some_and(|b| b.target == first.target)
            }) {
                if now < grant.scope.expires_at {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "Active target pair",
                    ));
                }
                // Prevent rollback from reviving a different recipient's expired pair.
                grant.revoked = true;
            }
        }
        let left_secret = Self::stage(&mut grants, a, left, Some(first), Some(b), now)?;
        let right_secret = Self::stage(&mut grants, b, right, Some(second), Some(a), now)?;
        self.save(grants)?;
        Ok([left_secret, right_secret])
    }

    fn validate_federation(
        &self,
        scope: &OfflineGrantScope,
        binding: &FederationBinding,
        now: u64,
    ) -> io::Result<()> {
        if scope.sources.len() != 1
            || scope.clients.len() != 1
            || scope.permissions != PermissionSet::from_iter([Permission::View])
            || binding.target.as_str().trim().is_empty()
            || binding.incarnation.trim().is_empty()
            || binding.generation == 0
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid federation binding or scope",
            ));
        }
        for grant in self.grants.values() {
            let Some(previous) = &grant.federation else {
                continue;
            };
            if previous.target == binding.target
                && grant.scope.peer == scope.peer
                && grant.scope.sources == scope.sources
                && grant.scope.clients == scope.clients
                && (binding.generation <= previous.generation
                    || (!grant.revoked && now < grant.scope.expires_at))
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "stale federation generation or active grant",
                ));
            }
        }
        Ok(())
    }

    /// Local picker generations must advance across restarts and source changes.
    pub fn next_federation_generation(&self) -> Option<u64> {
        self.grants
            .values()
            .filter_map(|g| g.federation.as_ref().map(|b| b.generation))
            .max()
            .unwrap_or(0)
            .checked_add(1)
    }

    /// Read metadata only after authorization succeeds for this ID. This lookup
    /// does not authenticate the caller or check grant activity.
    pub fn federation_binding(&self, id: &str) -> Option<&FederationBinding> {
        self.grants.get(id)?.federation.as_ref()
    }

    /// Partnership metadata alone does not establish grant activity.
    pub fn required_partner(&self, id: &str) -> Option<&str> {
        self.grants.get(id)?.required_partner.as_deref()
    }

    fn issue_inner(
        &mut self,
        id: &str,
        scope: OfflineGrantScope,
        federation: Option<FederationBinding>,
        now: u64,
    ) -> io::Result<String> {
        let mut grants = self.grants.clone();
        let secret = Self::stage(&mut grants, id, scope, federation, None, now)?;
        self.save(grants)?;
        Ok(secret)
    }

    fn stage(
        grants: &mut BTreeMap<String, OfflineGrant>,
        id: &str,
        scope: OfflineGrantScope,
        federation: Option<FederationBinding>,
        required_partner: Option<&str>,
        now: u64,
    ) -> io::Result<String> {
        let allowed = PermissionSet::from_iter([Permission::View, Permission::Control]);
        if id.is_empty()
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            || grants.contains_key(id)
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
        // Persist retirement in the same write as the successor. An expired
        // generation must stay retired even if the wall clock moves back.
        if let Some(binding) = &federation {
            let mut partners = Vec::new();
            for previous in grants.values_mut() {
                if !previous.revoked
                    && previous
                        .federation
                        .as_ref()
                        .is_some_and(|old| old.target == binding.target)
                    && previous.scope.peer == scope.peer
                    && previous.scope.sources == scope.sources
                    && previous.scope.clients == scope.clients
                {
                    previous.revoked = true;
                    partners.extend(previous.required_partner.clone());
                }
            }
            for partner in partners {
                if let Some(other) = grants.get_mut(&partner) {
                    other.revoked = true;
                }
            }
        }
        grants.insert(
            id.to_owned(),
            OfflineGrant {
                scope,
                verifier: credential_mac(&secret).finalize().into_bytes().into(),
                revoked: false,
                federation,
                required_partner: required_partner.map(str::to_owned),
            },
        );
        Ok(secret)
    }

    pub fn revoke(&mut self, id: &str) -> io::Result<bool> {
        let mut grants = self.grants.clone();
        let Some(grant) = grants.get_mut(id) else {
            return Ok(false);
        };
        let mut changed = !grant.revoked;
        grant.revoked = true;
        if let Some(partner) = self
            .required_partner(id)
            .and_then(|other| grants.get_mut(other))
        {
            changed |= !partner.revoked;
            partner.revoked = true;
        }
        if changed {
            self.save(grants)?;
        }
        Ok(true)
    }

    /// Retirement alone accepts inactive credentials, so a lost receipt can
    /// be retried. An authenticated request may still fail at the storage
    /// boundary; the caller must stop matching sessions even in that case.
    pub fn revoke_pair(
        &mut self,
        credentials: [(&str, &str); 2],
        peer: &NodeId,
        target: &NodeId,
    ) -> Result<io::Result<()>, ApiError> {
        let [(a, first), (b, second)] = credentials;
        self.verify_credential(a, first, peer)?;
        self.verify_credential(b, second, peer)?;
        if a == b
            || self.required_partner(a) != Some(b)
            || self.required_partner(b) != Some(a)
            || ![a, b].iter().all(|id| {
                self.federation_binding(id)
                    .is_some_and(|binding| &binding.target == target)
            })
        {
            return Err(ApiError::new(
                codes::FORBIDDEN,
                "Invalid required grant pair",
            ));
        }
        let mut grants = self.grants.clone();
        for id in [a, b] {
            grants.get_mut(id).expect("verified grant").revoked = true;
        }
        // Always rewrite: an earlier rename may have failed directory sync.
        Ok(self.save(grants))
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
        if self.required_partner(id).is_some()
            || !scope.clients.contains(&spec.client_id)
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

    /// Each credential must cover the capture track at the same index.
    pub fn authorize_pair(
        &self,
        credentials: [(&str, &str); 2],
        peer: &NodeId,
        spec: &SessionSpec,
        now: u64,
    ) -> Result<[&OfflineGrantScope; 2], ApiError> {
        let [(a, first), (b, second)] = credentials;
        let scopes = [
            self.authenticate(a, first, peer, now)?,
            self.authenticate(b, second, peer, now)?,
        ];
        let view = PermissionSet::from_iter([Permission::View]);
        if a == b
            || self.required_partner(a) != Some(b)
            || self.required_partner(b) != Some(a)
            || !matches!((self.federation_binding(a), self.federation_binding(b)),
                (Some(left), Some(right)) if left.target == right.target)
            || scopes[0].sources == scopes[1].sources
            || spec.required_permissions() != view
            || spec.tracks.len() != 2
            || !spec.tracks.iter().zip(scopes).all(|(track, scope)| {
                track.kind == TrackKind::Capture
                    && scope.permissions == view
                    && scope.clients.len() == 1
                    && scope.clients.contains(&spec.client_id)
                    && scope.sources.len() == 1
                    && track
                        .source_id
                        .as_ref()
                        .is_some_and(|source| scope.sources.contains(source))
            })
        {
            return Err(ApiError::new(
                codes::FORBIDDEN,
                "Session exceeds offline grant pair scope",
            ));
        }
        Ok(scopes)
    }

    pub fn authenticate(
        &self,
        id: &str,
        secret: &str,
        peer: &NodeId,
        now: u64,
    ) -> Result<&OfflineGrantScope, ApiError> {
        let grant = self.verify_credential(id, secret, peer)?;
        self.check_active(id, now)?;
        Ok(&grant.scope)
    }

    fn verify_credential(
        &self,
        id: &str,
        secret: &str,
        peer: &NodeId,
    ) -> Result<&OfflineGrant, ApiError> {
        self.grants
            .get(id)
            .filter(|grant| {
                grant.scope.peer == *peer
                    && credential_mac(secret).verify_slice(&grant.verifier).is_ok()
            })
            .ok_or_else(|| ApiError::new(codes::UNAUTHORIZED, "Unknown offline peer credential"))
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

    fn binding(generation: u64) -> FederationBinding {
        FederationBinding {
            target: NodeId::new("target"),
            incarnation: "instance".into(),
            generation,
        }
    }

    fn pair() -> [(&'static str, OfflineGrantScope, FederationBinding); 2] {
        let mut second = scope();
        second.sources = BTreeSet::from(["other".into()]);
        [("a", scope(), binding(1)), ("b", second, binding(2))]
    }

    fn pair_spec() -> SessionSpec {
        let mut request = spec();
        let mut second = request.tracks[0].clone();
        second.track_id = ozma_protocol::TrackId::new("second");
        second.source_id = Some("other".into());
        request.tracks.push(second);
        request
    }

    #[test]
    fn picker_slot_survives_peer_change_restart_and_clock_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("grants.json");
        let mut store = OfflineGrantStore::open(&path).unwrap();
        store.issue_picker_pair(pair(), 10).unwrap();
        drop(store);
        let mut store = OfflineGrantStore::open(&path).unwrap();
        let mut replacement = pair();
        for ((id, scope, binding), name) in replacement.iter_mut().zip(["c", "d"]) {
            *id = name;
            scope.peer = NodeId::new("carol");
            scope.clients = [ClientId::new("carol-client")].into();
            scope.expires_at = 40;
            binding.generation = 3;
        }
        assert!(store.issue_picker_pair(replacement.clone(), 19).is_err());
        store.check_active("a", 19).unwrap();
        assert!(store.federation_binding("c").is_none());
        store.issue_picker_pair(replacement, 20).unwrap();
        drop(store);
        let store = OfflineGrantStore::open(&path).unwrap();
        for old in ["a", "b"] {
            assert!(store.check_active(old, 19).is_err());
        }
        store.check_active("d", 21).unwrap();
    }

    #[test]
    fn pair_persists_and_revoking_either_retires_both() {
        for id in ["a", "b"] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("grants.json");
            let mut store = OfflineGrantStore::open(&path).unwrap();
            let [a, b] = store.issue_pair(pair(), 10).unwrap();
            drop(store);
            let data = std::fs::read_to_string(&path).unwrap();
            assert!(!data.contains(&a) && !data.contains(&b));
            let mut store = OfflineGrantStore::open(&path).unwrap();
            assert_eq!(store.required_partner("a"), Some("b"));
            assert_eq!(store.required_partner("b"), Some("a"));
            let credentials = [("a", a.as_str()), ("b", b.as_str())];
            let peer = scope().peer;
            let scopes = store
                .authorize_pair(credentials, &peer, &pair_spec(), 11)
                .unwrap();
            assert!(scopes[0].sources.contains("capture"));
            assert!(scopes[1].sources.contains("other"));
            assert_eq!(
                store
                    .authorize("a", &a, &peer, &spec(), 11)
                    .unwrap_err()
                    .code,
                codes::FORBIDDEN
            );
            assert!(store.revoke(id).unwrap());
            drop(store);
            let store = OfflineGrantStore::open(path).unwrap();
            for member in ["a", "b"] {
                assert_eq!(
                    store.check_active(member, 11).unwrap_err().code,
                    codes::FORBIDDEN
                );
            }
            assert!(store
                .authorize_pair(credentials, &peer, &pair_spec(), 11)
                .is_err());
        }
    }

    #[test]
    fn retirement_requires_exact_peer_target_and_mutual_credentials_even_after_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("grants.json");
        let mut store = OfflineGrantStore::open(&path).unwrap();
        let [a, b] = store.issue_pair(pair(), 10).unwrap();
        let single = store.issue("single", scope(), 10).unwrap();
        let credentials = [("a", a.as_str()), ("b", b.as_str())];
        let peer = scope().peer;
        let target = binding(1).target;
        let wrong = NodeId::new("wrong");
        for retry in [false, true] {
            for invalid in [
                [("a", "bad"), credentials[1]],
                [credentials[0], ("b", "bad")],
                [credentials[0]; 2],
                [credentials[0], ("single", single.as_str())],
            ] {
                assert!(store.revoke_pair(invalid, &peer, &target).is_err());
            }
            assert!(store.revoke_pair(credentials, &wrong, &target).is_err());
            assert!(store.revoke_pair(credentials, &peer, &wrong).is_err());
            for id in ["a", "b"] {
                assert_eq!(store.check_active(id, 11).is_err(), retry);
            }
            store
                .revoke_pair(credentials, &peer, &target)
                .unwrap()
                .unwrap();
            drop(store);
            store = OfflineGrantStore::open(&path).unwrap();
            for id in ["a", "b"] {
                assert_eq!(
                    store.check_active(id, 11).unwrap_err().code,
                    codes::FORBIDDEN
                );
            }
            store.check_active("single", 11).unwrap();
        }
        store.grants.get_mut("b").unwrap().required_partner = None;
        assert!(store.revoke_pair(credentials, &peer, &target).is_err());
    }

    #[test]
    fn pair_requires_both_credentials_and_exact_ordered_capture_scope() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = OfflineGrantStore::open(dir.path().join("grants.json")).unwrap();
        let mut members = pair();
        members[1].1.expires_at = 15;
        let [a, b] = store.issue_pair(members, 10).unwrap();
        let single = store.issue("single", pair()[1].1.clone(), 10).unwrap();
        let credentials = [("a", a.as_str()), ("b", b.as_str())];
        let peer = scope().peer;
        let request = pair_spec();
        for invalid in [
            [credentials[1], credentials[0]],
            [credentials[0]; 2],
            [credentials[0], ("single", single.as_str())],
            [credentials[0], ("b", "bad")],
        ] {
            assert!(store.authorize_pair(invalid, &peer, &request, 11).is_err());
        }
        assert!(store
            .authorize_pair(credentials, &NodeId::new("wrong"), &request, 11)
            .is_err());
        assert_eq!(
            store
                .authorize_pair(credentials, &peer, &request, 15)
                .unwrap_err()
                .code,
            codes::TOKEN_EXPIRED
        );
        let mut invalid = request.clone();
        invalid.input.keyboard = true;
        let mut client = request.clone();
        client.client_id = ClientId::new("wrong");
        let mut kind = request.clone();
        kind.tracks[1].kind = TrackKind::VirtualDisplay;
        let mut missing = request.clone();
        missing.tracks[1].source_id = None;
        let mut extra = request.clone();
        extra.tracks.push(request.tracks[0].clone());
        for bad in [spec(), invalid, client, kind, missing, extra] {
            assert_eq!(
                store
                    .authorize_pair(credentials, &peer, &bad, 11)
                    .unwrap_err()
                    .code,
                codes::FORBIDDEN
            );
        }
        store.grants.get_mut("b").unwrap().required_partner = None;
        assert!(store
            .authorize_pair(credentials, &peer, &request, 11)
            .is_err());
    }

    #[test]
    fn pair_validation_and_save_failures_publish_neither_member() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("grants.json");
        let mut store = OfflineGrantStore::open(&path).unwrap();
        let [first, second] = pair();
        let mut peer = second.clone();
        peer.1.peer = NodeId::new("wrong");
        let mut target = second.clone();
        target.2.target = NodeId::new("wrong");
        let mut client = second.clone();
        client.1.clients = BTreeSet::from([ClientId::new("wrong")]);
        let mut control = second.clone();
        control.1.permissions.insert(Permission::Control);
        let mut duplicate = second.clone();
        duplicate.0 = "a";
        for bad in [
            peer,
            target,
            client,
            control,
            duplicate,
            ("b", scope(), binding(2)),
            ("!", second.1.clone(), binding(2)),
        ] {
            assert!(store.issue_pair([first.clone(), bad], 10).is_err());
            assert!(store.grants.is_empty());
            assert!(!path.exists());
        }
        std::fs::create_dir(&path).unwrap();
        assert!(store.issue_pair(pair(), 10).is_err());
        assert!(store.grants.is_empty());
        std::fs::remove_dir(&path).unwrap();
        store
            .issue_federated("old", second.1, binding(1), 10)
            .unwrap();
        assert!(store.issue_pair(pair(), 11).is_err());
        store.revoke("old").unwrap();
        let before = std::fs::read(&path).unwrap();
        let mut stale = pair();
        stale[1].2.generation = 1;
        assert!(store.issue_pair(stale, 11).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        store.issue_pair(pair(), 11).unwrap();
    }

    #[test]
    fn federation_requires_withdrawal_and_retains_generation_across_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("grants.json");
        let mut store = OfflineGrantStore::open(&path).unwrap();
        let secret = store
            .issue_federated("first", scope(), binding(2), 10)
            .unwrap();
        drop(store);

        let mut store = OfflineGrantStore::open(&path).unwrap();
        assert!(store
            .issue_federated("next", scope(), binding(3), 11)
            .is_err());
        store
            .authorize("first", &secret, &scope().peer, &spec(), 11)
            .unwrap();
        assert_eq!(store.federation_binding("first"), Some(&binding(2)));
        assert!(store.revoke("first").unwrap());
        drop(store);

        let mut store = OfflineGrantStore::open(path).unwrap();
        assert!(store
            .authorize("first", &secret, &scope().peer, &spec(), 12)
            .is_err());
        let mut next = binding(1);
        next.incarnation = "replacement".into();
        for generation in [1, 2] {
            next.generation = generation;
            assert!(store
                .issue_federated("next", scope(), next.clone(), 12)
                .is_err());
        }
        next.generation = 3;
        store.issue_federated("next", scope(), next, 12).unwrap();
    }

    #[test]
    fn federation_requires_single_view_only_scope_and_valid_binding() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = OfflineGrantStore::open(dir.path().join("grants.json")).unwrap();
        let mut control = scope();
        control.permissions = PermissionSet::from_iter([Permission::View, Permission::Control]);
        let mut clients = scope();
        clients.clients.insert(ClientId::new("other"));
        let mut sources = scope();
        sources.sources.insert("other".into());
        for invalid in [control.clone(), clients, sources] {
            assert!(store
                .issue_federated("grant", invalid, binding(1), 10)
                .is_err());
        }
        let mut blank_target = binding(1);
        blank_target.target = NodeId::new(" ");
        let mut blank_instance = binding(1);
        blank_instance.incarnation = " ".into();
        for invalid in [binding(0), blank_target, blank_instance] {
            assert!(store
                .issue_federated("grant", scope(), invalid, 10)
                .is_err());
        }
        store.issue("grant", control, 10).unwrap();
    }

    #[test]
    fn federation_expiry_allows_only_a_newer_generation() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = OfflineGrantStore::open(dir.path().join("grants.json")).unwrap();
        let secret = store
            .issue_federated("first", scope(), binding(1), 10)
            .unwrap();
        assert_eq!(
            store
                .authorize("first", &secret, &scope().peer, &spec(), 20)
                .unwrap_err()
                .code,
            codes::TOKEN_EXPIRED
        );
        assert!(store
            .issue_federated("next", scope(), binding(2), 20)
            .is_err());
        let mut renewed = scope();
        renewed.expires_at = 30;
        assert!(store
            .issue_federated("next", renewed.clone(), binding(1), 20)
            .is_err());
        store
            .issue_federated("next", renewed, binding(2), 20)
            .unwrap();
        drop(store);
        let store = OfflineGrantStore::open(dir.path().join("grants.json")).unwrap();
        assert_eq!(
            store.check_active("first", 19).unwrap_err().code,
            codes::FORBIDDEN
        );
    }

    #[test]
    fn persists_only_verifier_and_retains_revocations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("grants.json");
        let mut store = OfflineGrantStore::open(&path).unwrap();
        let secret = store.issue("grant", scope(), 10).unwrap();
        let legacy = std::fs::read_to_string(&path).unwrap();
        assert!(!legacy.contains(&secret));
        assert!(!legacy.contains("\"federation\""));
        assert!(!legacy.contains("\"required_partner\""));
        drop(store);

        let mut store = OfflineGrantStore::open(&path).unwrap();
        assert!(store
            .authorize("grant", &secret, &scope().peer, &spec(), 19)
            .is_ok());
        assert_eq!(store.federation_binding("grant"), None);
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
