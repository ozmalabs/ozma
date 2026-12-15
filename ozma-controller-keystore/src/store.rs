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
use crate::mesh_x509::{self, ca, policy, CaState, MeshCaX509Options, X509Key};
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
    /// The X.509 mesh CA (C4.1); disabled by default, as in `config.py`.
    pub mesh_ca_x509: MeshCaX509Options,
}

impl Default for KeyStoreOptions {
    fn default() -> Self {
        Self {
            controller_id: String::new(),
            allow_legacy_zk_blob: false,
            jwt_overlap_secs: DEFAULT_OVERLAP_SECS,
            mesh_ca_x509: MeshCaX509Options::default(),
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

#[derive(Default)]
struct X509Cache {
    stamps: Vec<Option<Stamp>>,
    state: Option<Arc<CaState>>,
    loaded: bool,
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
    mesh_x509_options: MeshCaX509Options,
    /// The X.509 mesh CA, loaded on first use; the lock also serialises
    /// signing against rotation.
    mesh_x509: Mutex<X509Cache>,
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
            mesh_x509_options: opts.mesh_ca_x509.clone(),
            mesh_x509: Mutex::new(X509Cache::default()),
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
            CoreKey::MeshCaX509 | CoreKey::Jwt => None,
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

    // ------------------------------------------------------------- X.509 mesh CA

    fn x509_dir(&self) -> std::path::PathBuf {
        ca::dir(&self.paths.state_dir)
    }

    fn x509_stamps(&self) -> Vec<Option<Stamp>> {
        let d = self.x509_dir();
        [ca::CURRENT, ca::PREVIOUS, ca::NEXT].iter().map(|n| stamp(&d.join(n))).collect()
    }

    pub fn mesh_ca_x509_enabled(&self) -> bool {
        self.mesh_x509_options.enabled
    }

    fn x509_disabled() -> KeyError {
        KeyError::Missing("the X.509 mesh CA is not enabled (OZMA_MESH_CA_ENABLED / OZMA_MESH_CA_DIR)".into())
    }

    /// The CA, (re)loaded when its files change or the overlap ends. On
    /// first use with no CA in the store: import the legacy directory when
    /// it holds a pair, else create one when configured to.
    fn x509_locked(&self, cache: &mut X509Cache) -> Result<Option<Arc<CaState>>, KeyError> {
        if !self.mesh_x509_options.enabled {
            return Ok(None);
        }
        let now = crate::util::now();
        let stale_key = cache.state.as_ref().and_then(|s| s.previous.as_ref()).is_some_and(|p| p.ca.has_key() && !p.overlap_active(now));
        if cache.loaded && !stale_key && cache.stamps == self.x509_stamps() {
            return Ok(cache.state.clone());
        }
        let d = self.x509_dir();
        if !ca::exists(&d) && ca::slot_files(&d).is_empty() {
            let legacy = self.mesh_x509_options.legacy_dir.as_ref().filter(|l| l.join(ca::legacy::CERT).exists() || l.join(ca::legacy::NEXT_CERT).exists());
            if let Some(l) = legacy {
                ca::import_legacy(&d, &self.paths.load_master_key(true)?, l, false, now)?;
            } else if self.mesh_x509_options.create_if_missing {
                ca::create(&d, &self.paths.load_master_key(true)?, now.floor() as i64)?;
            } else {
                cache.stamps = self.x509_stamps();
                cache.state = None;
                cache.loaded = true;
                return Ok(None);
            }
        }
        let state = ca::load(&d, &self.paths.load_master_key(false)?, now)?.map(Arc::new);
        cache.stamps = self.x509_stamps();
        cache.state = state.clone();
        cache.loaded = true;
        Ok(state)
    }

    /// The X.509 mesh CA (current and previous), `None` when not configured.
    pub fn mesh_ca_x509(&self) -> Result<Option<Arc<CaState>>, KeyError> {
        let mut c = self.mesh_x509.lock().unwrap();
        self.x509_locked(&mut c)
    }

    /// `identity.public_keys` entries of purpose `mesh-ca-x509`: the
    /// current CA, then the previous one while it exists.
    pub fn mesh_ca_x509_keys(&self) -> Result<Vec<X509Key>, KeyError> {
        let Some(s) = self.mesh_ca_x509()? else { return Ok(Vec::new()) };
        let now = crate::util::now();
        let key = |c: &ca::Ca, current: bool| X509Key {
            key_id: c.key_id(),
            spki_der: c.cert.spki.der.clone(),
            certificate_der: c.cert.der.clone(),
            current,
            not_after: c.cert.not_after,
            overlap_until: None,
            can_sign: current,
        };
        let mut out = vec![key(&s.current, true)];
        if let Some(p) = &s.previous {
            out.push(X509Key { overlap_until: p.overlap_until.clone(), can_sign: p.can_sign(now), ..key(&p.ca, false) });
        }
        Ok(out)
    }

    fn x509_require(&self, cache: &mut X509Cache) -> Result<Arc<CaState>, KeyError> {
        self.x509_locked(cache)?.ok_or_else(|| {
            if self.mesh_x509_options.enabled {
                KeyError::Missing("there is no X.509 mesh CA".into())
            } else {
                Self::x509_disabled()
            }
        })
    }

    /// `mesh-x509-tbs-v1`: sign a node leaf TBS with the current CA after
    /// [`policy::check_leaf_tbs`]. Returns the DER ECDSA signature.
    pub fn mesh_ca_x509_sign_tbs(&self, key_id: &str, tbs: &[u8]) -> Result<Vec<u8>, KeyError> {
        let mut c = self.mesh_x509.lock().unwrap();
        let s = self.x509_require(&mut c)?;
        let (ca, previous) = s.find(key_id).ok_or_else(|| KeyError::UnknownKey(format!("no mesh CA with key ID {key_id}")))?;
        if previous {
            return Err(KeyError::Policy("only the current CA issues leaves".into()));
        }
        policy::check_leaf_tbs(tbs, &ca.cert, crate::util::now().floor() as i64).map_err(KeyError::Policy)?;
        ca.sign(tbs)
    }

    /// `mesh-revocation-feed-v1`: sign a canonical revocation body naming
    /// `key_id` ([`mesh_x509::feed::check_payload`]); the previous CA signs
    /// only while its overlap is active and its key is kept.
    pub fn mesh_ca_x509_sign_feed(&self, key_id: &str, payload: &[u8]) -> Result<Vec<u8>, KeyError> {
        let mut c = self.mesh_x509.lock().unwrap();
        let s = self.x509_require(&mut c)?;
        let now = crate::util::now();
        let (ca, previous) = s.find(key_id).ok_or_else(|| KeyError::UnknownKey(format!("no mesh CA with key ID {key_id}")))?;
        if previous && !s.previous.as_ref().is_some_and(|p| p.can_sign(now)) {
            return Err(KeyError::Policy("the previous CA signs only during the overlap".into()));
        }
        mesh_x509::feed::check_payload(payload, key_id, now.floor() as i64).map_err(KeyError::Policy)?;
        ca.sign(payload)
    }

    /// A full feed (`MeshCaIssuer.sign_revocation_feed`), dual-signed during
    /// the overlap; every signature goes through [`Self::mesh_ca_x509_sign_feed`].
    pub fn mesh_ca_x509_revocation_feed(&self, entries: &[mesh_x509::feed::RevocationEntry], ttl_seconds: i64) -> Result<serde_json::Value, KeyError> {
        let keys = self.mesh_ca_x509_keys()?;
        mesh_x509::build_feed(&keys, entries, ttl_seconds, crate::util::now().floor() as i64, |kid, p| self.mesh_ca_x509_sign_feed(kid, p))
    }

    /// `identity.rotate_mesh_ca`.
    pub fn mesh_ca_x509_rotate(&self, overlap_seconds: i64, pause_after: Option<u32>) -> Result<mesh_x509::RotationResult, KeyError> {
        let mut c = self.mesh_x509.lock().unwrap();
        self.x509_require(&mut c)?;
        let r = ca::rotate(&self.x509_dir(), &self.paths.load_master_key(false)?, overlap_seconds, crate::util::now(), pause_after);
        c.loaded = false;
        r
    }

    /// `identity.set_mesh_ca_overlap`.
    pub fn mesh_ca_x509_set_overlap(&self, overlap_seconds: i64) -> Result<mesh_x509::RotationResult, KeyError> {
        let mut c = self.mesh_x509.lock().unwrap();
        self.x509_require(&mut c)?;
        let r = ca::set_overlap(&self.x509_dir(), &self.paths.load_master_key(false)?, overlap_seconds, crate::util::now());
        c.loaded = false;
        r
    }

    /// Create the CA when the store has none.
    pub fn mesh_ca_x509_create(&self) -> Result<String, KeyError> {
        let mut c = self.mesh_x509.lock().unwrap();
        c.loaded = false;
        ca::create(&self.x509_dir(), &self.paths.load_master_key(true)?, crate::util::now().floor() as i64)
    }

    /// Import a legacy `OZMA_MESH_CA_DIR` (left unchanged).
    pub fn mesh_ca_x509_import(&self, legacy_dir: &std::path::Path, replace: bool) -> Result<mesh_x509::Imported, KeyError> {
        let mut c = self.mesh_x509.lock().unwrap();
        c.loaded = false;
        ca::import_legacy(&self.x509_dir(), &self.paths.load_master_key(true)?, legacy_dir, replace, crate::util::now())
    }

    /// Reverse export to a legacy directory (rollback to `mesh_ca.py`).
    pub fn mesh_ca_x509_export(&self, out: &std::path::Path, overwrite: bool) -> Result<Vec<std::path::PathBuf>, KeyError> {
        let _c = self.mesh_x509.lock().unwrap();
        ca::export_legacy(&self.x509_dir(), &self.paths.load_master_key(false)?, out, overwrite, crate::util::now())
    }

    /// Finish or undo an interrupted rotation.
    pub fn mesh_ca_x509_recover(&self) -> Result<mesh_x509::Recovery, KeyError> {
        let mut c = self.mesh_x509.lock().unwrap();
        c.loaded = false;
        if ca::slot_files(&self.x509_dir()).is_empty() {
            return Ok(mesh_x509::Recovery::Clean);
        }
        ca::recover(&self.x509_dir(), &self.paths.load_master_key(false)?)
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
