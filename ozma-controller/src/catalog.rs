// SPDX-License-Identifier: AGPL-3.0-only
//! What the core can start for each capability (plan node B6).
//!
//! Every capability of the A3 map ([`KNOWN_CAPABILITIES`]) may be named in
//! `capabilities.<id>` of the core config; `legacy` is always available.
//! The other implementations exist only for capabilities with a
//! [`Descriptor`]: the contract manifest copied into this crate, and the
//! artifacts for `python` (a worker script embedded here, so the artifact
//! started is the one hashed), `rust-process` (a worker binary next to the
//! controller) and `rust-inproc` (a factory linked in). Adding a capability
//! is one descriptor plus its legacy exclusion entry
//! (`legacy/split_services.json`); see the README.

use std::sync::Arc;

use anyhow::{bail, Context};
use ozma_capability::manifest::ManifestDocument;
use ozma_capability::Capability;
use serde_json::{json, Value};

use crate::delivery::EnvGrant;
use crate::selection::Implementation;

/// The capability IDs of the A3 map (`tools/controller_migration/capability_map.py`).
pub const KNOWN_CAPABILITIES: [&str; 25] = [
    "nodes-proxy",
    "input",
    "audio",
    "video-streams",
    "screens",
    "control-surfaces",
    "discovery",
    "mesh-connect",
    "automation",
    "observability",
    "remote-access",
    "rpa-vision",
    "power-devices",
    "media",
    "cameras",
    "voice",
    "home-iot",
    "broadcast",
    "msp-it",
    "security-filtering",
    "identity-services",
    "storage-backup",
    "network-services",
    "grid",
    "plugins",
];

/// The legacy exclusion table, passed to the launcher (`--split-services`).
pub const SPLIT_SERVICES: &str = include_str!("../legacy/split_services.json");

/// A Python worker embedded in the controller.
pub struct PythonWorker {
    pub source: &'static str,
    pub file: &'static str,
    /// Files the worker imports from the controller directory.
    pub needs: &'static [&'static str],
}

/// Builds the in-process capability from its delivered leases and holder name.
pub type InprocFactory = fn(EnvGrant, &str) -> anyhow::Result<Arc<dyn Capability>>;

pub struct Descriptor {
    pub id: &'static str,
    /// The contract manifest (unsigned source document).
    pub manifest_source: &'static str,
    pub python: Option<PythonWorker>,
    /// Worker binary file name, next to the controller binary by default.
    pub rust_process: Option<&'static str>,
    pub rust_inproc: Option<(InprocFactory, &'static str)>,
    /// Storage resource ID → the legacy controller's directory for it,
    /// relative to the controller directory.
    pub legacy_storage: &'static [(&'static str, &'static str)],
    /// Topics the split capability publishes that the legacy event bus
    /// (`state.events`, the event WebSocket) carried before: topic → legacy
    /// event `type`. The core forwards them to the legacy controller.
    pub legacy_events: &'static [(&'static str, &'static str)],
}

fn grid_inproc(grant: EnvGrant, holder: &str) -> anyhow::Result<Arc<dyn Capability>> {
    let leases: ozma_grid::LeaseGrant = serde_json::from_value(serde_json::to_value(grant)?)?;
    Ok(Arc::new(ozma_grid::GridCapability::new(ozma_grid::GridConfig {
        leases: Some(leases),
        holder: holder.into(),
    })))
}

#[cfg(feature = "identity-inproc")]
fn identity_inproc(grant: EnvGrant, _holder: &str) -> anyhow::Result<Arc<dyn Capability>> {
    let state_dir = grant
        .storage
        .get("vault-data")
        .map(|dir| dir.join(".ozma-identity-state"));
    Ok(Arc::new(ozma_identity_services::IdentityServices::new(
        ozma_identity_services::Config {
            state_dir,
            idp_config_dir: grant.storage.get("idp-config").cloned(),
            vault_data_dir: grant.storage.get("vault-data").cloned(),
            ..Default::default()
        },
    )))
}

pub static CATALOG: [Descriptor; 2 + cfg!(feature = "identity-inproc") as usize] = [
    Descriptor {
        id: crate::grid::GRID_ID,
        manifest_source: include_str!("../capabilities/grid/manifest.json"),
        python: Some(PythonWorker {
            source: include_str!("../capabilities/grid-python/ozma_grid_capability.py"),
            file: "ozma_grid_capability.py",
            needs: &["grid.py"],
        }),
        rust_process: Some("ozma-grid-capability"),
        rust_inproc: Some((grid_inproc, "ozma_grid::GridCapability")),
        legacy_storage: &[("state", "grid_data")],
        legacy_events: &[],
    },
    Descriptor {
        id: "discovery",
        manifest_source: include_str!("../capabilities/discovery/manifest.json"),
        python: Some(PythonWorker {
            source: include_str!("../capabilities/discovery-python/ozma_discovery_capability.py"),
            file: "ozma_discovery_capability.py",
            needs: &["auto_configure.py", "node_reconciler.py", "discovery.py", "state.py"],
        }),
        rust_process: None,
        rust_inproc: None,
        legacy_storage: &[("state", "auto_configure_data")],
        legacy_events: &[("org.ozma.controller.discovery.device_discovered", "device_discovered")],
    },
    #[cfg(feature = "identity-inproc")]
    Descriptor {
        id: ozma_identity_services::CAPABILITY_ID,
        manifest_source: include_str!("../../ozma-identity-services/manifest.json"),
        python: None,
        rust_process: None,
        rust_inproc: Some((identity_inproc, "ozma_identity_services::IdentityServices")),
        // An operator may point these grants to imported identity storage.
        legacy_storage: &[("idp-config", "identity-services"), ("vault-data", "vaultwarden-data")],
        legacy_events: &[],
    },
];

pub fn descriptor(id: &str) -> Option<&'static Descriptor> {
    CATALOG.iter().find(|d| d.id == id)
}

impl Descriptor {
    pub fn offers(&self, implementation: Implementation) -> bool {
        match implementation {
            Implementation::Legacy => true,
            Implementation::Python => self.python.is_some(),
            Implementation::RustProcess => self.rust_process.is_some(),
            Implementation::RustInproc => self.rust_inproc.is_some(),
        }
    }

    /// The manifest object for `implementation`: the contract's, with the
    /// fields the build step sets (implementation, entrypoint, artifact
    /// digest, worker group). Routes, scopes, requirements, resources and
    /// dispatch stay as the contract has them.
    pub fn manifest_for(&self, implementation: Implementation, artifact_sha256: Option<&str>) -> anyhow::Result<Value> {
        let source: Value = serde_json::from_str(self.manifest_source)?;
        let mut m = source.get("manifest").cloned().context("manifest source")?;
        let o = m.as_object_mut().context("manifest object")?;
        let (kind, entrypoint) = match implementation {
            Implementation::Python => {
                let p = self.python.as_ref().context("no python worker")?;
                ("python-process", format!("ozma-controller/capabilities/{}-python/{}", self.id, p.file))
            }
            Implementation::RustProcess => ("rust-process", self.rust_process.context("no rust worker")?.to_string()),
            Implementation::RustInproc => ("rust-inproc", self.rust_inproc.context("no in-process implementation")?.1.to_string()),
            Implementation::Legacy => bail!("the legacy implementation has no manifest of its own"),
        };
        o.insert("implementation".into(), json!(kind));
        o.insert("entrypoint".into(), json!(entrypoint));
        if implementation == Implementation::Python {
            o.insert("worker_group".into(), json!(self.id));
        } else {
            o.remove("worker_group");
        }
        match artifact_sha256 {
            Some(d) => o.insert("artifact_sha256".into(), json!(d)),
            None => o.remove("artifact_sha256"),
        };
        Ok(m)
    }

    /// The contract manifest as parsed (the routing reference).
    pub fn reference(&self) -> anyhow::Result<ManifestDocument> {
        let any = [Implementation::RustProcess, Implementation::Python, Implementation::RustInproc]
            .into_iter()
            .find(|i| self.offers(*i))
            .context("descriptor offers no implementation")?;
        document(self.manifest_for(any, None)?)
    }
}

/// An unsigned document (placeholder signature; sign before admission).
pub fn document(manifest: Value) -> anyhow::Result<ManifestDocument> {
    ManifestDocument::from_value(json!({
        "schema": "org.ozma.controller-capability/1",
        "manifest": manifest,
        "signatures": [{"algorithm": "ml-dsa-65", "key_id": "unsigned", "signature": "00"}]
    }))
    .map_err(|e| anyhow::anyhow!("manifest: {e}"))
}

/// Refuse a selection the core cannot start.
pub fn check_selectable(id: &str, implementation: Implementation) -> anyhow::Result<()> {
    if !KNOWN_CAPABILITIES.contains(&id) {
        bail!("capabilities.{id}: not a capability of the A3 map");
    }
    if implementation == Implementation::Legacy {
        return Ok(());
    }
    match descriptor(id) {
        Some(d) if d.offers(implementation) => Ok(()),
        _ => bail!(
            "capabilities.{id}.implementation={implementation}: no {implementation} implementation of {id} is built in \
             (see README, 'Splitting a further capability')"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifests_keep_the_contract_and_pass_the_set_rules() {
        use ozma_capability::routes::TemplateMatcher;
        use ozma_capability::set::{verify_set, SetRules};
        let legacy = crate::legacy::document(&crate::legacy::launcher_digest()).unwrap();
        let policy = crate::legacy::route_policy();
        let rules = SetRules {
            routes: &TemplateMatcher,
            topics: &ozma_capability::topics::WildcardTopics,
            policy: &policy,
        };
        let mut all = vec![legacy.manifest.clone()];
        for d in &CATALOG {
            let source: Value = serde_json::from_str(d.manifest_source).unwrap();
            for imp in [Implementation::Python, Implementation::RustProcess, Implementation::RustInproc] {
                if !d.offers(imp) {
                    continue;
                }
                let m = d.manifest_for(imp, Some(&"ab".repeat(32))).unwrap();
                for k in ["routes", "requires", "provides", "resources", "events", "dispatch", "id"] {
                    assert_eq!(m[k], source["manifest"][k], "{} {imp} {k}", d.id);
                }
                let doc = document(m).unwrap();
                verify_set(&[&legacy.manifest, &doc.manifest], &crate::legacy::core_descriptor(), &rules).unwrap();
            }
            all.push(d.reference().unwrap().manifest);
        }
        // Every split capability at once next to legacy.
        let refs: Vec<&ozma_capability::Manifest> = all.iter().collect();
        verify_set(&refs, &crate::legacy::core_descriptor(), &rules).unwrap();
    }

    #[test]
    fn split_services_cover_the_catalog() {
        let v: Value = serde_json::from_str(SPLIT_SERVICES).unwrap();
        for d in &CATALOG {
            let entry = &v["capabilities"][d.id];
            assert!(entry["switchable"].is_array(), "{} has no legacy exclusion entry", d.id);
            for s in entry["switchable"].as_array().unwrap() {
                for (res, _) in s["storage"].as_object().into_iter().flatten() {
                    assert!(d.legacy_storage.iter().any(|(r, _)| r == res), "{}: storage {res} has no legacy location", d.id);
                }
            }
        }
    }
}
