use std::collections::{BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::{debug, info, warn};

use crate::manifest::{sha256_hex, validate_component_id, ComponentManifest, ComponentOrigin};
use crate::{CORE_ABI_VERSION, CORE_VERSION};

/// Errors produced during component validation, lifecycle, or invocation.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ComponentError {
    #[error("invalid component id: '{0}'")]
    InvalidId(String),

    #[error("component '{id}' (version {version}) is already loaded")]
    AlreadyLoaded {
        id: String,
        version: semver::Version,
    },

    #[error("component '{0}' is not loaded")]
    NotFound(String),

    #[error(
        "ABI mismatch for component '{id}': core expects {expected}, component targets {actual}"
    )]
    AbiMismatch {
        id: String,
        expected: u32,
        actual: u32,
    },

    #[error("component '{id}' requires core version {req}, but core is {actual}")]
    CoreVersionIncompatible {
        id: String,
        req: semver::VersionReq,
        actual: String,
    },

    #[error("third-party component '{id}' rejected by policy")]
    ThirdPartyDisabled { id: String },

    #[error("third-party component '{id}' requires a sha256 digest")]
    Sha256Required { id: String },

    #[error("component '{id}' specifies a sha256 digest, but no artifact bytes were provided")]
    Sha256ArtifactMissing { id: String },

    #[error("sha256 mismatch for component '{id}': expected {expected}, got {actual}")]
    Sha256Mismatch {
        id: String,
        expected: String,
        actual: String,
    },

    #[error("capability '{capability}' on component '{id}' is disallowed by third-party policy")]
    CapabilityDisallowed { id: String, capability: String },

    #[error("component '{id}' does not declare capability '{capability}'")]
    CapabilityNotSupported { id: String, capability: String },

    #[error("component '{id}' requires missing dependency '{dependency}'")]
    MissingDependency { id: String, dependency: String },

    #[error(
        "component '{id}' requires dependency '{dependency}' matching {req}, but loaded version is {actual}"
    )]
    DependencyVersionMismatch {
        id: String,
        dependency: String,
        req: semver::VersionReq,
        actual: semver::Version,
    },

    #[error("component '{0}' cannot depend on itself")]
    SelfDependency(String),

    #[error("component '{id}' is in use by {refcount} dependent component(s)")]
    InUse { id: String, refcount: usize },

    #[error("component '{id}' initialization failed: {reason}")]
    InitFailed { id: String, reason: String },

    #[error("component '{id}' health check failed: {reason}")]
    HealthCheckFailed { id: String, reason: String },

    #[error("component '{id}' capability '{capability}' invocation failed: {reason}")]
    InvokeFailed {
        id: String,
        capability: String,
        reason: String,
    },

    #[error("component '{id}' shutdown failed: {reason}")]
    ShutdownFailed { id: String, reason: String },

    #[error("failed to load dynamic library '{path}': {reason}")]
    DynamicLoad { path: String, reason: String },
}

/// Runtime context passed to a component during initialization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentContext {
    pub core_abi: u32,
    pub core_version: String,
    pub component_id: String,
    pub component_version: semver::Version,
    pub capabilities: Vec<String>,
}

impl ComponentContext {
    /// Construct a context for the given component manifest.
    pub fn from_manifest(manifest: &ComponentManifest) -> Self {
        Self {
            core_abi: CORE_ABI_VERSION,
            core_version: CORE_VERSION.to_string(),
            component_id: manifest.id.clone(),
            component_version: manifest.version.clone(),
            capabilities: manifest.capabilities.clone(),
        }
    }
}

/// Kernel-style driver interface implemented by all loadable components.
pub trait ComponentDriver: Send + Sync {
    /// Initialize component state when loaded or hot-updated.
    fn init(&mut self, ctx: &ComponentContext) -> Result<(), ComponentError>;

    /// Invoke a declared capability with a JSON payload.
    fn invoke(
        &self,
        capability: &str,
        payload: serde_json::Value,
    ) -> Result<serde_json::Value, ComponentError>;

    /// Verify that the component is healthy and ready to serve requests.
    fn health_check(&self) -> Result<(), ComponentError>;

    /// Tear down component resources prior to unloading or after replacement.
    fn shutdown(&mut self) -> Result<(), ComponentError>;
}

/// Security and capability policy governing third-party components.
#[derive(Debug, Clone)]
pub struct ThirdPartyPolicy {
    pub allow_third_party: bool,
    pub require_sha256_for_third_party: bool,
    pub allowed_capabilities: Option<HashSet<String>>,
}

impl Default for ThirdPartyPolicy {
    fn default() -> Self {
        Self {
            allow_third_party: false,
            require_sha256_for_third_party: true,
            allowed_capabilities: None,
        }
    }
}

/// Read-only inspection view of a loaded component (`lsmod` / `modinfo`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentInfo {
    pub manifest: ComponentManifest,
    pub refcount: usize,
}

struct LoadedEntry {
    manifest: ComponentManifest,
    driver: Box<dyn ComponentDriver>,
    refcount: usize,
    deps: BTreeSet<String>,
}

/// Registry managing loaded components, dependency refcounting, and atomic hot-updates.
pub struct ComponentRegistry {
    entries: HashMap<String, LoadedEntry>,
    policy: ThirdPartyPolicy,
}

impl Default for ComponentRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ComponentRegistry {
    /// Create a registry with the default (restrictive) third-party policy.
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
            policy: ThirdPartyPolicy::default(),
        }
    }

    /// Create a registry with an explicit third-party policy.
    pub fn with_policy(policy: ThirdPartyPolicy) -> Self {
        Self {
            entries: HashMap::new(),
            policy,
        }
    }

    /// Return the active third-party policy.
    pub fn policy(&self) -> &ThirdPartyPolicy {
        &self.policy
    }

    /// Replace the active third-party policy.
    pub fn set_policy(&mut self, policy: ThirdPartyPolicy) {
        self.policy = policy;
    }

    /// Load a component (`insmod`) after validating ABI, policy, digest, and dependencies.
    pub fn load(
        &mut self,
        manifest: ComponentManifest,
        mut driver: Box<dyn ComponentDriver>,
        artifact_bytes: Option<&[u8]>,
    ) -> Result<(), ComponentError> {
        if !validate_component_id(&manifest.id) {
            return Err(ComponentError::InvalidId(manifest.id));
        }

        if let Some(existing) = self.entries.get(&manifest.id) {
            return Err(ComponentError::AlreadyLoaded {
                id: manifest.id,
                version: existing.manifest.version.clone(),
            });
        }

        self.validate_manifest(&manifest, artifact_bytes)?;
        let dep_ids = self.validate_dependencies(&manifest)?;

        let ctx = ComponentContext::from_manifest(&manifest);
        driver.init(&ctx)?;

        for dep_id in &dep_ids {
            if let Some(dep_entry) = self.entries.get_mut(dep_id) {
                dep_entry.refcount += 1;
            }
        }

        info!(
            component = %manifest.id,
            version = %manifest.version,
            "loaded component"
        );

        self.entries.insert(
            manifest.id.clone(),
            LoadedEntry {
                manifest,
                driver,
                refcount: 0,
                deps: dep_ids,
            },
        );

        Ok(())
    }

    /// Atomically hot-update a loaded component to a new version without restarting core.
    ///
    /// If `init` or `health_check` fails on `new_driver`, the previous version remains active
    /// with its refcount and dependency edges untouched.
    pub fn update(
        &mut self,
        id: &str,
        new_manifest: ComponentManifest,
        mut new_driver: Box<dyn ComponentDriver>,
        artifact_bytes: Option<&[u8]>,
    ) -> Result<(), ComponentError> {
        if !self.entries.contains_key(id) {
            return Err(ComponentError::NotFound(id.to_string()));
        }

        if new_manifest.id != id {
            return Err(ComponentError::InvalidId(new_manifest.id));
        }

        self.validate_manifest(&new_manifest, artifact_bytes)?;
        let new_deps = self.validate_dependencies(&new_manifest)?;

        // Ensure no currently loaded dependent would have its version requirement broken.
        for (other_id, other_entry) in &self.entries {
            if other_id == id {
                continue;
            }
            for dep in &other_entry.manifest.requires {
                if dep.id == id && !dep.version_req.matches(&new_manifest.version) {
                    return Err(ComponentError::DependencyVersionMismatch {
                        id: other_id.clone(),
                        dependency: id.to_string(),
                        req: dep.version_req.clone(),
                        actual: new_manifest.version,
                    });
                }
            }
        }

        let ctx = ComponentContext::from_manifest(&new_manifest);
        new_driver.init(&ctx)?;

        if let Err(err) = new_driver.health_check() {
            warn!(
                component = %id,
                version = %new_manifest.version,
                error = %err,
                "new component failed health check; rolling back to previous version"
            );
            let _ = new_driver.shutdown();
            return Err(err);
        }

        // Swap active entry atomically, preserving refcount and updating dependency edges.
        let old_entry = self
            .entries
            .remove(id)
            .ok_or_else(|| ComponentError::NotFound(id.to_string()))?;

        let preserved_refcount = old_entry.refcount;
        let old_deps = old_entry.deps;
        let old_version = old_entry.manifest.version.clone();
        let mut old_driver = old_entry.driver;

        for dep_id in old_deps.difference(&new_deps) {
            if let Some(dep_entry) = self.entries.get_mut(dep_id) {
                dep_entry.refcount = dep_entry.refcount.saturating_sub(1);
            }
        }
        for dep_id in new_deps.difference(&old_deps) {
            if let Some(dep_entry) = self.entries.get_mut(dep_id) {
                dep_entry.refcount += 1;
            }
        }

        info!(
            component = %id,
            old_version = %old_version,
            new_version = %new_manifest.version,
            "hot-updated component"
        );

        self.entries.insert(
            id.to_string(),
            LoadedEntry {
                manifest: new_manifest,
                driver: new_driver,
                refcount: preserved_refcount,
                deps: new_deps,
            },
        );

        if let Err(err) = old_driver.shutdown() {
            warn!(
                component = %id,
                old_version = %old_version,
                error = %err,
                "old component version reported error during post-swap shutdown"
            );
        }

        Ok(())
    }

    /// Unload a component (`rmmod`), rejecting if any loaded component still depends on it.
    pub fn unload(&mut self, id: &str) -> Result<(), ComponentError> {
        let refcount = match self.entries.get(id) {
            Some(entry) => entry.refcount,
            None => return Err(ComponentError::NotFound(id.to_string())),
        };

        if refcount > 0 {
            return Err(ComponentError::InUse {
                id: id.to_string(),
                refcount,
            });
        }

        if let Some(entry) = self.entries.get_mut(id) {
            entry.driver.shutdown()?;
        }

        let removed = self
            .entries
            .remove(id)
            .ok_or_else(|| ComponentError::NotFound(id.to_string()))?;

        for dep_id in &removed.deps {
            if let Some(dep_entry) = self.entries.get_mut(dep_id) {
                dep_entry.refcount = dep_entry.refcount.saturating_sub(1);
            }
        }

        info!(
            component = %id,
            version = %removed.manifest.version,
            "unloaded component"
        );

        Ok(())
    }

    /// List all currently loaded components (`lsmod`), sorted by component id.
    pub fn list(&self) -> Vec<ComponentInfo> {
        let mut items: Vec<ComponentInfo> = self
            .entries
            .values()
            .map(|entry| ComponentInfo {
                manifest: entry.manifest.clone(),
                refcount: entry.refcount,
            })
            .collect();
        items.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
        items
    }

    /// Inspect metadata and refcount for a single loaded component (`modinfo`).
    pub fn inspect(&self, id: &str) -> Option<ComponentInfo> {
        self.entries.get(id).map(|entry| ComponentInfo {
            manifest: entry.manifest.clone(),
            refcount: entry.refcount,
        })
    }

    /// Invoke a declared capability on a loaded component.
    pub fn invoke(
        &self,
        id: &str,
        capability: &str,
        payload: serde_json::Value,
    ) -> Result<serde_json::Value, ComponentError> {
        let entry = self
            .entries
            .get(id)
            .ok_or_else(|| ComponentError::NotFound(id.to_string()))?;

        if !entry.manifest.capabilities.iter().any(|c| c == capability) {
            return Err(ComponentError::CapabilityNotSupported {
                id: id.to_string(),
                capability: capability.to_string(),
            });
        }

        debug!(component = %id, capability = %capability, "invoking component capability");
        entry.driver.invoke(capability, payload)
    }

    /// Run a health check on a loaded component.
    pub fn health_check(&self, id: &str) -> Result<(), ComponentError> {
        let entry = self
            .entries
            .get(id)
            .ok_or_else(|| ComponentError::NotFound(id.to_string()))?;
        entry.driver.health_check()
    }

    fn validate_manifest(
        &self,
        manifest: &ComponentManifest,
        artifact_bytes: Option<&[u8]>,
    ) -> Result<(), ComponentError> {
        if manifest.core_abi != CORE_ABI_VERSION {
            return Err(ComponentError::AbiMismatch {
                id: manifest.id.clone(),
                expected: CORE_ABI_VERSION,
                actual: manifest.core_abi,
            });
        }

        let core_ver = semver::Version::parse(CORE_VERSION).map_err(|_| {
            ComponentError::CoreVersionIncompatible {
                id: manifest.id.clone(),
                req: manifest.core_version_req.clone(),
                actual: CORE_VERSION.to_string(),
            }
        })?;

        if !manifest.core_version_req.matches(&core_ver) {
            return Err(ComponentError::CoreVersionIncompatible {
                id: manifest.id.clone(),
                req: manifest.core_version_req.clone(),
                actual: CORE_VERSION.to_string(),
            });
        }

        if let ComponentOrigin::ThirdParty { .. } = &manifest.origin {
            if !self.policy.allow_third_party {
                return Err(ComponentError::ThirdPartyDisabled {
                    id: manifest.id.clone(),
                });
            }

            if self.policy.require_sha256_for_third_party && manifest.sha256.is_none() {
                return Err(ComponentError::Sha256Required {
                    id: manifest.id.clone(),
                });
            }

            if let Some(allowed) = &self.policy.allowed_capabilities {
                for cap in &manifest.capabilities {
                    if !allowed.contains(cap) {
                        return Err(ComponentError::CapabilityDisallowed {
                            id: manifest.id.clone(),
                            capability: cap.clone(),
                        });
                    }
                }
            }
        }

        if let Some(expected_hex) = &manifest.sha256 {
            let bytes = artifact_bytes.ok_or_else(|| ComponentError::Sha256ArtifactMissing {
                id: manifest.id.clone(),
            })?;
            let actual_hex = sha256_hex(bytes);
            if !expected_hex.eq_ignore_ascii_case(&actual_hex) {
                return Err(ComponentError::Sha256Mismatch {
                    id: manifest.id.clone(),
                    expected: expected_hex.clone(),
                    actual: actual_hex,
                });
            }
        }

        Ok(())
    }

    fn validate_dependencies(
        &self,
        manifest: &ComponentManifest,
    ) -> Result<BTreeSet<String>, ComponentError> {
        let mut deps = BTreeSet::new();
        for dep in &manifest.requires {
            if dep.id == manifest.id {
                return Err(ComponentError::SelfDependency(manifest.id.clone()));
            }
            let target =
                self.entries
                    .get(&dep.id)
                    .ok_or_else(|| ComponentError::MissingDependency {
                        id: manifest.id.clone(),
                        dependency: dep.id.clone(),
                    })?;

            if !dep.version_req.matches(&target.manifest.version) {
                return Err(ComponentError::DependencyVersionMismatch {
                    id: manifest.id.clone(),
                    dependency: dep.id.clone(),
                    req: dep.version_req.clone(),
                    actual: target.manifest.version.clone(),
                });
            }

            deps.insert(dep.id.clone());
        }
        Ok(deps)
    }
}
