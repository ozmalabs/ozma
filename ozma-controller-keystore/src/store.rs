// SPDX-License-Identifier: AGPL-3.0-only
//! [`KeyStore`]: one owner for every controller key.

use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};

use ozma_crypto::keys::IdentityKeyPair;

use crate::at_rest::KeyPaths;
use crate::audit_key::AuditKey;
use crate::error::KeyError;
use crate::fsio::{stamp, Stamp};
use crate::jwt_ring::{kid, JwtKeyRing, DEFAULT_OVERLAP_SECS};
use crate::registry;
use crate::revocation::RevocationList;
use crate::secrets::{NodeTokenSealer, Root, SecretKey};
use crate::signing::{self, CoreKey, SignDomain, Signature};
use crate::zk_store::ZkStore;

/// Secrets served by `key_store.py`'s master store instead of the root:
/// (lease name, derive purpose) → subkey purpose.
pub const ZK_SECRETS: &[(&str, &str, &str)] = &[("cameras.footage", "footage", "footage")];

#[derive(Debug, Clone)]
pub struct KeyStoreOptions {
    /// `key_store.KeyStore(controller_id=...)` (main.py passes "").
    pub controller_id: String,
    /// `allow_legacy=True`: re-sign an unauthenticated `key.json` once.
    pub allow_legacy_zk_blob: bool,
    pub jwt_overlap_secs: i64,
}

impl Default for KeyStoreOptions {
    fn default() -> Self {
        Self {
            controller_id: String::new(),
            allow_legacy_zk_blob: false,
            jwt_overlap_secs: DEFAULT_OVERLAP_SECS,
        }
    }
}

/// A published public key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicKey {
    /// `jwt`, `controller-identity` or `mesh-ca`.
    pub purpose: &'static str,
    pub key_id: String,
    pub public_key: [u8; 32],
    pub current: bool,
    pub verify_until: Option<i64>,
}

struct Identity {
    keys: registry::RegistryKeys,
    stamp: Option<Stamp>,
    checked: Instant,
}

/// The controller key store.
pub struct KeyStore {
    paths: KeyPaths,
    jwt: Arc<JwtKeyRing>,
    revocations: Arc<RevocationList>,
    /// Loaded (or created) on first use, so opening the store writes nothing new.
    root: Mutex<Option<Arc<Root>>>,
    identity: RwLock<Identity>,
    zk: Mutex<ZkStore>,
    audit: Result<Option<AuditKey>, String>,
}

impl std::fmt::Debug for KeyStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyStore").field("state_dir", &self.paths.state_dir).finish_non_exhaustive()
    }
}

fn load_identity(paths: &KeyPaths) -> Result<Identity, KeyError> {
    let st = stamp(&paths.registry);
    let keys = match registry::read(&paths.registry)? {
        None => registry::RegistryKeys::default(),
        Some(data) => {
            let master = if registry::needs_master(&data) { Some(paths.load_master_key(false)?) } else { None };
            registry::load_keys(&data, master.as_ref())?
        }
    };
    Ok(Identity {
        keys,
        stamp: st,
        checked: Instant::now(),
    })
}

impl KeyStore {
    /// Open every key: the JWT key (generated when missing, as
    /// `load_jwt_keypair` does), the registry keys (read-only), the
    /// `key_store.py` store (locked) and the audit key. The root is opened
    /// (and created once) on first use.
    /// Fails with [`KeyError::RewrapPending`] after an interrupted re-wrap.
    pub fn open(paths: KeyPaths, opts: KeyStoreOptions) -> Result<Self, KeyError> {
        if std::fs::symlink_metadata(paths.rewrap_journal()).is_ok() {
            return Err(KeyError::RewrapPending(format!(
                "{} exists; run `ozma-keystore rewrap --recover` with the controller stopped",
                paths.rewrap_journal().display()
            )));
        }
        let jwt = JwtKeyRing::with_overlap(&paths, opts.jwt_overlap_secs)?;
        let identity = load_identity(&paths)?;
        let mut zk = ZkStore::open(&paths.zk_dir, &opts.controller_id, opts.allow_legacy_zk_blob)?;
        zk.start()?;
        let audit = AuditKey::from_env().map_err(|e| e.to_string());
        Ok(Self {
            revocations: Arc::new(RevocationList::open(paths.jwt_revocations())?),
            jwt: Arc::new(jwt),
            root: Mutex::new(None),
            identity: RwLock::new(identity),
            zk: Mutex::new(zk),
            audit,
            paths,
        })
    }

    pub fn paths(&self) -> &KeyPaths {
        &self.paths
    }

    pub fn jwt(&self) -> &Arc<JwtKeyRing> {
        &self.jwt
    }

    pub fn revocations(&self) -> &Arc<RevocationList> {
        &self.revocations
    }

    /// The root, opened on first use; created only when neither its key
    /// nor its metadata exists.
    pub(crate) fn root(&self) -> Result<Arc<Root>, KeyError> {
        let mut slot = self.root.lock().unwrap();
        if let Some(r) = &*slot {
            return Ok(r.clone());
        }
        let fresh = std::fs::symlink_metadata(self.paths.root_meta()).is_err() && std::fs::symlink_metadata(self.paths.root_key()).is_err();
        let master = self.paths.load_master_key(fresh)?;
        let r = Arc::new(Root::open(&self.paths, &master)?);
        *slot = Some(r.clone());
        Ok(r)
    }

    /// `key_store.py`'s store (status, unlock, lock).
    pub fn zk(&self) -> MutexGuard<'_, ZkStore> {
        self.zk.lock().unwrap()
    }

    /// The audit HMAC key from `OZMA_AUDIT_HMAC_KEY_FILE`, if configured.
    pub fn audit_key(&self) -> Result<Option<&AuditKey>, KeyError> {
        self.audit.as_ref().map(Option::as_ref).map_err(|e| KeyError::AuditKey(e.clone()))
    }

    /// Node tokens at rest for C2.
    pub fn node_tokens(&self) -> Result<NodeTokenSealer, KeyError> {
        NodeTokenSealer::new(&*self.root()?)
    }

    /// Key ID of the root (not secret); opens the root.
    pub fn root_key_id(&self) -> Result<String, KeyError> {
        Ok(self.root()?.key_id.clone())
    }

    fn refresh_identity(&self) {
        {
            let id = self.identity.read().unwrap();
            if id.checked.elapsed() < Duration::from_secs(1) || id.stamp == stamp(&self.paths.registry) {
                return;
            }
        }
        match load_identity(&self.paths) {
            Ok(i) => *self.identity.write().unwrap() = i,
            Err(e) => {
                tracing::error!(%e, "mesh registry changed but its keys do not load; keeping the loaded keys");
                self.identity.write().unwrap().checked = Instant::now();
            }
        }
    }

    fn with_key<T>(&self, key: CoreKey, f: impl FnOnce(&IdentityKeyPair) -> T) -> Option<T> {
        self.refresh_identity();
        let id = self.identity.read().unwrap();
        let pair = match key {
            CoreKey::ControllerIdentity => id.keys.controller.as_ref(),
            CoreKey::MeshCa => id.keys.mesh_ca.as_ref(),
        }?;
        Some(f(pair))
    }

    pub fn has_key(&self, key: CoreKey) -> bool {
        self.with_key(key, |_| ()).is_some()
    }

    /// Public key of a core signing key.
    pub fn public_key(&self, key: CoreKey) -> Option<[u8; 32]> {
        self.with_key(key, IdentityKeyPair::public_key)
    }

    /// Sign under a domain (see [`crate::signing`]).
    pub fn sign(&self, domain: &SignDomain) -> Result<Signature, KeyError> {
        self.with_key(domain.key(), |k| signing::sign(k, domain))
            .unwrap_or_else(|| Err(KeyError::Missing(format!("the {} key is not available (no mesh registry entry)", domain.key().as_str()))))
    }

    /// JWT keys (current and retired in overlap), controller identity, mesh CA.
    pub fn public_keys(&self, now: i64) -> Vec<PublicKey> {
        let mut out: Vec<PublicKey> = self
            .jwt
            .keys(now)
            .into_iter()
            .map(|k| PublicKey {
                purpose: "jwt",
                key_id: k.kid,
                public_key: k.public_key,
                current: k.current,
                verify_until: k.verify_until,
            })
            .collect();
        for key in [CoreKey::ControllerIdentity, CoreKey::MeshCa] {
            if let Some(pk) = self.public_key(key) {
                out.push(PublicKey {
                    purpose: key.as_str(),
                    key_id: kid(&pk),
                    public_key: pk,
                    current: true,
                    verify_until: None,
                });
            }
        }
        out
    }

    /// The key of a secret lease, or of a `key_store.py` subkey for the
    /// names in [`ZK_SECRETS`].
    pub(crate) fn secret_key(&self, name: &str, purpose: &str) -> Result<SecretKey, KeyError> {
        if let Some((_, _, zk_purpose)) = ZK_SECRETS.iter().find(|(n, p, _)| *n == name && *p == purpose) {
            let key = self.zk().derive_subkey(zk_purpose)?;
            return Ok(SecretKey::camera(&format!("{name}#{purpose}"), key));
        }
        self.root()?.secret(name, purpose)
    }
}
