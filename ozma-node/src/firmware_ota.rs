//! Target-bound firmware OTA lifecycle orchestration.
//!
//! This is a backend contract, not a partition writer. Platform adapters must
//! implement staging, activation, health confirmation, and rollback/recovery.
//! No target is considered rollback-capable unless its adapter says so.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard};

use ozma_component::update_contract::{
    check_identity_assurance, IdentityAssurance, SignedUpdate, UpdateError,
};
use ozma_component::SigningTrustStore;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OtaState {
    Identifying,
    Verified,
    Staging { transferred: usize, total: usize },
    Staged,
    Activating,
    HealthCheck,
    Committed,
    RolledBack,
    RecoveryRequired,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum OtaError {
    #[error("signed update rejected: {0}")]
    Update(#[from] UpdateError),
    #[error("another update holds the target lease")]
    Busy,
    #[error("firmware OTA was cancelled")]
    Cancelled,
    #[error("OTA backend failed: {0}")]
    Backend(String),
    #[error("signed release flash method does not match selected OTA backend")]
    WrongMethod,
    #[error("health check failed and rollback is unavailable or failed")]
    RecoveryRequired,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OtaTarget {
    pub target_id: String,
    pub hardware: String,
    /// How the backend established `target_id` and `hardware`.
    pub assurance: IdentityAssurance,
}

/// Exclusive lease must be shared by every updater that can affect a target.
#[derive(Clone, Default)]
pub struct OtaLease(Arc<Mutex<()>>);

impl OtaLease {
    fn acquire(&self) -> Result<MutexGuard<'_, ()>, OtaError> {
        self.0.try_lock().map_err(|_| OtaError::Busy)
    }
}

pub trait FirmwareOtaBackend: Send + Sync {
    fn flash_method_id(&self) -> &'static str;
    fn identify(&self) -> Result<OtaTarget, String>;
    fn stage(
        &self,
        bytes: &[u8],
        cancelled: &std::sync::atomic::AtomicBool,
        progress: &mut dyn FnMut(usize, usize),
    ) -> Result<(), String>;
    fn activate(&self) -> Result<(), String>;
    fn health_check(&self) -> Result<bool, String>;
    /// Return true only when a tested bootloader/adapter rollback succeeded.
    fn rollback(&self) -> Result<bool, String>;
}

pub struct FirmwareOta<B> {
    backend: B,
    lease: OtaLease,
}

impl<B: FirmwareOtaBackend> FirmwareOta<B> {
    pub fn new(backend: B, lease: OtaLease) -> Self {
        Self { backend, lease }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn run(
        &self,
        release: &SignedUpdate,
        keys: &SigningTrustStore,
        now: u64,
        grants: &BTreeSet<String>,
        revoked: &BTreeSet<String>,
        image: &[u8],
        cancelled: &std::sync::atomic::AtomicBool,
        mut progress: impl FnMut(OtaState),
    ) -> Result<(), OtaError> {
        let _lease = self.lease.acquire()?;
        progress(OtaState::Identifying);
        let target = self.backend.identify().map_err(OtaError::Backend)?;
        release.verify(
            keys,
            now,
            &target.target_id,
            &target.hardware,
            None,
            grants,
            revoked,
            image,
        )?;
        check_identity_assurance(&release.payload.operation, target.assurance)?;
        if release.payload.flash_method_id.as_deref() != Some(self.backend.flash_method_id()) {
            return Err(OtaError::WrongMethod);
        }
        progress(OtaState::Verified);
        if cancelled.load(std::sync::atomic::Ordering::Acquire) {
            return Err(OtaError::Cancelled);
        }
        let mut stage_error = None;
        let staged = self
            .backend
            .stage(image, cancelled, &mut |transferred, total| {
                progress(OtaState::Staging { transferred, total });
                if cancelled.load(std::sync::atomic::Ordering::Acquire) {
                    stage_error = Some(OtaError::Cancelled);
                }
            });
        if let Some(error) = stage_error {
            return Err(error);
        }
        staged.map_err(OtaError::Backend)?;
        progress(OtaState::Staged);
        if cancelled.load(std::sync::atomic::Ordering::Acquire) {
            return Err(OtaError::Cancelled);
        }
        progress(OtaState::Activating);
        self.backend.activate().map_err(OtaError::Backend)?;
        progress(OtaState::HealthCheck);
        match self.backend.health_check() {
            Ok(true) => {
                progress(OtaState::Committed);
                Ok(())
            }
            Ok(false) | Err(_) => match self.backend.rollback() {
                Ok(true) => {
                    progress(OtaState::RolledBack);
                    Err(OtaError::Backend(
                        "post-activation health check failed; rolled back".into(),
                    ))
                }
                Ok(false) | Err(_) => {
                    progress(OtaState::RecoveryRequired);
                    Err(OtaError::RecoveryRequired)
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ozma_component::update_contract::{ArtifactType, UpdatePayload};
    use ozma_crypto::IdentityKeyPair;
    use sha2::{Digest, Sha256};
    use std::sync::atomic::{AtomicBool, Ordering};

    struct Fake {
        target: OtaTarget,
        healthy: bool,
        rollback: bool,
        writes: Arc<Mutex<usize>>,
    }
    impl FirmwareOtaBackend for Fake {
        fn flash_method_id(&self) -> &'static str {
            "serial_bootloader"
        }
        fn identify(&self) -> Result<OtaTarget, String> {
            Ok(self.target.clone())
        }
        fn stage(
            &self,
            bytes: &[u8],
            cancelled: &AtomicBool,
            cb: &mut dyn FnMut(usize, usize),
        ) -> Result<(), String> {
            *self.writes.lock().unwrap() += 1;
            cb(bytes.len(), bytes.len());
            if cancelled.load(Ordering::Acquire) {
                Err("cancelled".into())
            } else {
                Ok(())
            }
        }
        fn activate(&self) -> Result<(), String> {
            Ok(())
        }
        fn health_check(&self) -> Result<bool, String> {
            Ok(self.healthy)
        }
        fn rollback(&self) -> Result<bool, String> {
            Ok(self.rollback)
        }
    }

    fn signed() -> (SignedUpdate, SigningTrustStore, BTreeSet<String>, Vec<u8>) {
        let key = IdentityKeyPair::from_seed(&[27; 32]);
        let bytes = b"firmware image".to_vec();
        let payload = UpdatePayload {
            contract_version: 1,
            release_id: "pilot-1".into(),
            operation: "firmware_ota".into(),
            flash_method_id: Some("serial_bootloader".into()),
            artifact_type: ArtifactType::FirmwareImage,
            target_id: "node-1".into(),
            compatible_hardware: vec!["esp32-test".into()],
            artifact_size: bytes.len() as u64,
            sha256: format!("{:x}", Sha256::digest(&bytes)),
            expires_at: 100,
            required_permission: "firmware.ota".into(),
            runtime_abi: None,
            capabilities: BTreeSet::new(),
            resource_bindings: BTreeSet::new(),
            signature_algorithm: None,
        };
        let mut trust = SigningTrustStore::new();
        trust.insert_ed25519("publisher", key.public_key()).unwrap();
        (
            SignedUpdate::sign(payload, "publisher".into(), &key),
            trust,
            BTreeSet::from(["firmware.ota".into()]),
            bytes,
        )
    }

    fn runner(
        healthy: bool,
        rollback: bool,
        target_id: &str,
    ) -> (FirmwareOta<Fake>, Arc<Mutex<usize>>) {
        let writes = Arc::new(Mutex::new(0));
        (
            FirmwareOta::new(
                Fake {
                    target: OtaTarget {
                        target_id: target_id.into(),
                        hardware: "esp32-test".into(),
                        assurance: IdentityAssurance::HardwareMeasured,
                    },
                    healthy,
                    rollback,
                    writes: writes.clone(),
                },
                OtaLease::default(),
            ),
            writes,
        )
    }

    #[test]
    fn signed_update_target_is_checked_before_staging() {
        let (release, keys, grants, image) = signed();
        let (ota, writes) = runner(true, true, "wrong-target");
        assert!(matches!(
            ota.run(
                &release,
                &keys,
                1,
                &grants,
                &BTreeSet::new(),
                &image,
                &AtomicBool::new(false),
                |_| {}
            ),
            Err(OtaError::Update(UpdateError::WrongTarget))
        ));
        assert_eq!(*writes.lock().unwrap(), 0);
    }

    #[test]
    fn software_reported_identity_is_refused_before_staging() {
        let (release, keys, grants, image) = signed();
        let (mut ota, writes) = runner(true, true, "node-1");
        ota.backend.target.assurance = IdentityAssurance::SoftwareReported;
        assert_eq!(
            ota.run(
                &release,
                &keys,
                1,
                &grants,
                &BTreeSet::new(),
                &image,
                &AtomicBool::new(false),
                |_| {}
            ),
            Err(OtaError::Update(UpdateError::WeakIdentity))
        );
        assert_eq!(*writes.lock().unwrap(), 0);
    }

    #[test]
    fn signed_method_must_match_ota_backend_before_staging() {
        let (release, keys, grants, image) = signed();
        let (ota, writes) = runner(true, true, "node-1");
        let key = IdentityKeyPair::from_seed(&[27; 32]);
        let mut payload = release.payload;
        payload.flash_method_id = Some("vendor_ota".into());
        let release = SignedUpdate::sign(payload, "publisher".into(), &key);
        assert_eq!(
            ota.run(
                &release,
                &keys,
                1,
                &grants,
                &BTreeSet::new(),
                &image,
                &AtomicBool::new(false),
                |_| {}
            ),
            Err(OtaError::WrongMethod)
        );
        assert_eq!(*writes.lock().unwrap(), 0);
    }

    #[test]
    fn health_confirmation_commits_and_failed_health_requires_verified_rollback() {
        let (release, keys, grants, image) = signed();
        let (ota, _) = runner(true, false, "node-1");
        assert_eq!(
            ota.run(
                &release,
                &keys,
                1,
                &grants,
                &BTreeSet::new(),
                &image,
                &AtomicBool::new(false),
                |_| {}
            ),
            Ok(())
        );
        let (ota, _) = runner(false, true, "node-1");
        assert!(matches!(
            ota.run(
                &release,
                &keys,
                1,
                &grants,
                &BTreeSet::new(),
                &image,
                &AtomicBool::new(false),
                |_| {}
            ),
            Err(OtaError::Backend(_))
        ));
        let (ota, _) = runner(false, false, "node-1");
        assert_eq!(
            ota.run(
                &release,
                &keys,
                1,
                &grants,
                &BTreeSet::new(),
                &image,
                &AtomicBool::new(false),
                |_| {}
            ),
            Err(OtaError::RecoveryRequired)
        );
    }
}
