// SPDX-License-Identifier: MIT
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Provenance of a loadable Ozma component.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ComponentOrigin {
    /// Built and maintained within the Ozma workspace.
    InTree,
    /// Provided by an external publisher.
    ThirdParty { publisher: String, verified: bool },
}

/// Versioned dependency on another loaded component.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentDependency {
    pub id: String,
    pub version_req: semver::VersionReq,
}

/// Metadata describing a loadable component, its ABI contract, and dependencies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentManifest {
    pub id: String,
    pub version: semver::Version,
    pub core_abi: u32,
    pub core_version_req: semver::VersionReq,
    pub origin: ComponentOrigin,
    pub capabilities: Vec<String>,
    pub requires: Vec<ComponentDependency>,
    pub sha256: Option<String>,
    pub entrypoint: String,
}

/// Compute the lowercase hexadecimal SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Validate that a component identifier is non-empty and free of path/whitespace characters.
pub fn validate_component_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}
