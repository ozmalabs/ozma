//! Explicit startup-only activation of trusted first-party native components.
//!
//! No library is loaded unless an operator passes
//! `--component-execute-first-party`. Artifacts are re-verified from their
//! persisted signed release envelope at every process start. Updates staged
//! while the node is running wait for a restart; this path never hot-unloads or
//! replaces a mapped native library.

use std::collections::{BTreeMap, HashMap, HashSet};

use ozma_component::{
    ComponentManifest, ComponentOrigin, ComponentRegistry, DynamicLibraryDriver,
    SignedComponentRelease, VerifiedComponentRelease, CORE_ABI_VERSION, CORE_VERSION,
};
use semver::Version;

use crate::component_store::{ComponentStore, ComponentStoreError, StoredComponent};

pub struct FirstPartyComponentRuntime {
    // Keep the registry alive for the whole node process so mapped libraries
    // and their initialized state outlive request/task startup.
    _registry: ComponentRegistry,
}

#[derive(Debug, thiserror::Error)]
pub enum ComponentActivationError {
    #[error("component store error: {0}")]
    Store(#[from] ComponentStoreError),
}

impl FirstPartyComponentRuntime {
    /// Activate persisted staged/active releases after explicit operator opt-in.
    /// Third-party releases are always rejected by this alpha runtime.
    pub fn activate(
        store: &ComponentStore,
        target_triple: &str,
        trusted_keys: &HashMap<String, [u8; 32]>,
        allowed_capabilities: &HashSet<String>,
    ) -> Result<Self, ComponentActivationError> {
        let initial_state = store.state()?;
        let mut pending: BTreeMap<String, StoredComponent> = initial_state
            .components
            .into_iter()
            .filter(|(_, component)| {
                matches!(
                    component.state.as_str(),
                    "staged" | "active" | "revoked" | "revoked_pending_restart" | "rolled_back"
                )
            })
            .collect();
        let mut registry = ComponentRegistry::new();
        let mut attempted = HashSet::<(String, String, String)>::new();

        while !pending.is_empty() {
            let mut progressed = false;
            let ids: Vec<String> = pending.keys().cloned().collect();
            for id in ids {
                let Some(candidate) = pending.get(&id).cloned() else {
                    continue;
                };
                let candidate_key = (
                    id.clone(),
                    candidate.release_id.clone().unwrap_or_default(),
                    candidate.sha256.clone(),
                );
                if attempted.contains(&candidate_key) {
                    pending.remove(&id);
                    progressed = true;
                    continue;
                }

                let verified = match verify_candidate(
                    store,
                    &id,
                    &candidate,
                    target_triple,
                    trusted_keys,
                    allowed_capabilities,
                ) {
                    Ok(verified) => verified,
                    Err(reason) => {
                        attempted.insert(candidate_key);
                        tracing::warn!(component = %id, error = %reason, "First-party component activation rejected");
                        let fallback = store.rollback_failed(&id, &reason)?;
                        if let Some(fallback) = fallback {
                            pending.insert(id, fallback);
                        } else {
                            pending.remove(&id);
                        }
                        progressed = true;
                        continue;
                    }
                };

                match dependencies_ready(&registry, &verified.manifest) {
                    Ok(true) => {}
                    Ok(false) if has_pending_dependency(&pending, &verified.manifest) => continue,
                    Ok(false) => {
                        attempted.insert(candidate_key);
                        let reason = "required component dependency is not active";
                        tracing::warn!(component = %id, "Component activation blocked: {reason}");
                        let fallback = store.rollback_failed(&id, reason)?;
                        if let Some(fallback) = fallback {
                            pending.insert(id, fallback);
                        } else {
                            pending.remove(&id);
                        }
                        progressed = true;
                        continue;
                    }
                    Err(reason) => {
                        attempted.insert(candidate_key);
                        let fallback = store.rollback_failed(&id, &reason)?;
                        if let Some(fallback) = fallback {
                            pending.insert(id, fallback);
                        } else {
                            pending.remove(&id);
                        }
                        progressed = true;
                        continue;
                    }
                }

                let path = store.artifact_path(&candidate)?;
                let bytes = store.read_artifact(&candidate)?;
                let entrypoint = verified.manifest.entrypoint.clone();
                let driver = DynamicLibraryDriver::load(id.clone(), path, &entrypoint)
                    .map_err(|error| error.to_string());
                let activation = match driver {
                    Ok(driver) => registry
                        .load(verified.manifest.clone(), Box::new(driver), Some(&bytes))
                        .map_err(|error| error.to_string())
                        .and_then(|()| {
                            registry
                                .health_check(&id)
                                .map_err(|error| error.to_string())
                        }),
                    Err(error) => Err(error),
                };
                if let Err(reason) = activation {
                    let _ = registry.unload(&id);
                    attempted.insert(candidate_key);
                    tracing::warn!(component = %id, error = %reason, "First-party component failed activation");
                    let fallback = store.rollback_failed(&id, &reason)?;
                    if let Some(fallback) = fallback {
                        pending.insert(id, fallback);
                    } else {
                        pending.remove(&id);
                    }
                    progressed = true;
                    continue;
                }

                store.mark_active(&id)?;
                pending.remove(&id);
                tracing::info!(component = %id, version = %verified.manifest.version, "Activated first-party component for this process");
                progressed = true;
            }

            if !progressed {
                // A dependency cycle or a component whose dependencies all
                // failed. Roll back each package once; never force load order.
                let blocked = std::mem::take(&mut pending);
                for (id, candidate) in blocked {
                    let key = (
                        id.clone(),
                        candidate.release_id.clone().unwrap_or_default(),
                        candidate.sha256.clone(),
                    );
                    if attempted.insert(key) {
                        let reason = "component dependency cycle or unavailable dependency";
                        if let Some(fallback) = store.rollback_failed(&id, reason)? {
                            pending.insert(id, fallback);
                        }
                    }
                }
            }
        }

        Ok(Self {
            _registry: registry,
        })
    }
}

struct VerifiedCandidate {
    manifest: ComponentManifest,
    _release: VerifiedComponentRelease,
}

fn verify_candidate(
    store: &ComponentStore,
    id: &str,
    component: &StoredComponent,
    target_triple: &str,
    trusted_keys: &HashMap<String, [u8; 32]>,
    allowed_capabilities: &HashSet<String>,
) -> Result<VerifiedCandidate, String> {
    if component.state == "revoked" {
        return Err("release is revoked by the last signed catalog".to_owned());
    }
    let signed: &SignedComponentRelease = component
        .signed_release
        .as_ref()
        .ok_or_else(|| "persisted signed release envelope is missing".to_owned())?;
    let release = signed
        .verify(trusted_keys)
        .map_err(|error| error.to_string())?;
    let payload = release.payload();
    if payload.manifest.id != id || payload.manifest.version.to_string() != component.version {
        return Err("persisted state does not match signed component identity/version".to_owned());
    }
    if component.release_id.as_deref() != Some(payload.release_id.as_str())
        || component.sha256 != payload.artifact_sha256
    {
        return Err("persisted state does not match signed release id/digest".to_owned());
    }
    let state = store.state().map_err(|error| error.to_string())?;
    if state.revoked_release_ids.contains(&payload.release_id) {
        return Err("release is revoked by the current signed catalog".to_owned());
    }
    if component.manifest.as_ref() != Some(&payload.manifest)
        || component.target_triple.as_deref() != Some(payload.target_triple.as_str())
    {
        return Err("persisted component metadata differs from signed release".to_owned());
    }
    if !matches!(&payload.manifest.origin, ComponentOrigin::InTree) {
        return Err("third-party native components are disabled".to_owned());
    }
    if payload.target_triple != target_triple {
        return Err(format!(
            "target {} does not match node target {target_triple}",
            payload.target_triple
        ));
    }
    if payload.manifest.core_abi != CORE_ABI_VERSION {
        return Err(format!(
            "ABI {} does not match node ABI {CORE_ABI_VERSION}",
            payload.manifest.core_abi
        ));
    }
    let current_core = Version::parse(CORE_VERSION).map_err(|error| error.to_string())?;
    if !payload.manifest.core_version_req.matches(&current_core) {
        return Err(format!(
            "core version {current_core} does not satisfy {}",
            payload.manifest.core_version_req
        ));
    }
    if payload
        .manifest
        .capabilities
        .iter()
        .any(|capability| !allowed_capabilities.contains(capability))
    {
        return Err(
            "component requests a capability outside --component-capability allowlist".to_owned(),
        );
    }
    if payload
        .manifest
        .sha256
        .as_ref()
        .is_some_and(|digest| digest != &payload.artifact_sha256)
    {
        return Err("manifest sha256 differs from signed artifact digest".to_owned());
    }
    let bytes = store
        .read_artifact(component)
        .map_err(|error| error.to_string())?;
    release
        .verify_artifact(&bytes)
        .map_err(|error| error.to_string())?;
    Ok(VerifiedCandidate {
        manifest: payload.manifest.clone(),
        _release: release,
    })
}

fn dependencies_ready(
    registry: &ComponentRegistry,
    manifest: &ComponentManifest,
) -> Result<bool, String> {
    for dependency in &manifest.requires {
        let Some(info) = registry.inspect(&dependency.id) else {
            return Ok(false);
        };
        if !dependency.version_req.matches(&info.manifest.version) {
            return Err(format!(
                "dependency {} version {} does not satisfy {}",
                dependency.id, info.manifest.version, dependency.version_req
            ));
        }
    }
    Ok(true)
}

fn has_pending_dependency(
    pending: &BTreeMap<String, StoredComponent>,
    manifest: &ComponentManifest,
) -> bool {
    manifest
        .requires
        .iter()
        .any(|dependency| pending.contains_key(&dependency.id))
}
