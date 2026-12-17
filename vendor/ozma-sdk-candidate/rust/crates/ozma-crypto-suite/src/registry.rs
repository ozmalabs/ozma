// SPDX-License-Identifier: MIT
//! The `org.ozma.crypto-suite/1` algorithm registry and signing-domain table.
//!
//! The registry is data. [`default_registry`] parses the copy embedded from
//! `spec/crypto/algorithms-v1.json`; [`Registry::from_json`] accepts a
//! replacement (for example a newer revision distributed by configuration).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::error::CryptoError;
use crate::id::{valid_algorithm_id, AlgorithmId, Class, Purpose, Status};

pub const REGISTRY_SCHEMA: &str = "org.ozma.crypto-suite/1";
const EMBEDDED_REGISTRY: &str = include_str!("../data/algorithms-v1.json");

/// Registry document validation failures.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RegistryError {
    #[error("registry JSON is malformed: {0}")]
    Json(String),
    #[error("registry schema must be {REGISTRY_SCHEMA}, got '{0}'")]
    Schema(String),
    #[error("invalid algorithm id '{0}'")]
    InvalidId(String),
    #[error("algorithm id or alias '{0}' is registered twice")]
    DuplicateId(String),
    #[error("numeric code {0} is registered twice")]
    DuplicateCode(u16),
    #[error("code {code} of '{id}' is outside the {purpose} block")]
    CodeOutsideBlock {
        id: String,
        code: u16,
        purpose: Purpose,
    },
    #[error("'{id}' is missing the '{field}' size")]
    MissingSize { id: String, field: &'static str },
    #[error("transitions of '{0}' must be strictly later and stricter than its status")]
    BadTransitions(String),
    #[error("components of '{0}' are invalid")]
    BadComponents(String),
    #[error("signing domain '{0}' is invalid")]
    BadSigningDomain(String),
    #[error("domain string {0:?} belongs to more than one signing domain")]
    SharedDomainString(String),
}

/// Scheduled status change, in Unix seconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Transition {
    pub status: Status,
    pub from: u64,
}

/// Sizes in bytes. Which fields are required depends on the purpose.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sizes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_key: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encapsulation_key: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decapsulation_key: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ciphertext: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_secret: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nonce: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_max: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prk: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_min: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub salt_min: Option<usize>,
}

/// One registered algorithm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AlgorithmEntry {
    pub id: AlgorithmId,
    pub code: u16,
    pub purpose: Purpose,
    pub class: Class,
    pub status: Status,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transitions: Vec<Transition>,
    pub sizes: Sizes,
    pub encoding: String,
    pub references: Vec<String>,
    /// Exact spellings used by formats that predate this registry.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    /// Component algorithms of a hybrid, in encoding order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<AlgorithmId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub construction: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

impl AlgorithmEntry {
    /// Registry status at `now` (Unix seconds), after scheduled transitions.
    pub fn status_at(&self, now: u64) -> Status {
        self.transitions
            .iter()
            .filter(|t| t.from <= now)
            .map(|t| t.status)
            .next_back()
            .unwrap_or(self.status)
    }

    /// The one-byte suite value used by the v2 suite-byte framing. Only
    /// signature algorithms have one.
    pub fn suite_byte(&self) -> Option<u8> {
        (self.purpose == Purpose::Signature)
            .then(|| u8::try_from(self.code).ok())
            .flatten()
    }

    fn required(&self, field: &'static str, value: Option<usize>) -> Result<usize, RegistryError> {
        value.ok_or(RegistryError::MissingSize {
            id: self.id.to_string(),
            field,
        })
    }
}

/// How a signing domain frames its signed bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Framing {
    /// `domain || 0 || suite byte || u32be(len key id) || key id || payload`.
    SuiteByteV2,
    /// `domain || 0 || u32be(len id) || id || u32be(len key id) || key id || payload`.
    AlgorithmIdV1,
    /// `domain (with its trailing NUL) || payload`, Ed25519 only.
    LegacyConcatV1,
    /// A profile-specific layout defined by the owning OzmaOS format.
    OzmaosProfile,
}

/// One versioned format of a signing domain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SigningDomainFormat {
    pub version: u32,
    pub framing: Framing,
    pub domains: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Algorithms the format can carry. Empty means any signature algorithm.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub algorithms: Vec<AlgorithmId>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub legacy: bool,
}

/// A trust boundary: keys and policy configured for one domain never apply
/// to another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SigningDomain {
    pub id: String,
    pub owner: String,
    pub description: String,
    pub formats: Vec<SigningDomainFormat>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistryDocument {
    schema: String,
    revision: u32,
    #[serde(default)]
    description: Option<String>,
    algorithms: Vec<AlgorithmEntry>,
    #[serde(default)]
    signing_domains: Vec<SigningDomain>,
}

/// A validated registry.
#[derive(Debug, Clone)]
pub struct Registry {
    revision: u32,
    entries: BTreeMap<AlgorithmId, AlgorithmEntry>,
    aliases: BTreeMap<String, AlgorithmId>,
    codes: BTreeMap<u16, AlgorithmId>,
    domains: BTreeMap<String, SigningDomain>,
}

/// The registry embedded in this crate, parsed once.
pub fn default_registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        Registry::from_json(EMBEDDED_REGISTRY).expect("embedded crypto-suite registry is valid")
    })
}

/// The embedded registry document, byte for byte.
pub fn embedded_registry_json() -> &'static str {
    EMBEDDED_REGISTRY
}

impl Registry {
    pub fn from_json(json: &str) -> Result<Self, RegistryError> {
        let doc: RegistryDocument =
            serde_json::from_str(json).map_err(|e| RegistryError::Json(e.to_string()))?;
        let _ = doc.description;
        if doc.schema != REGISTRY_SCHEMA {
            return Err(RegistryError::Schema(doc.schema));
        }
        let mut registry = Self {
            revision: doc.revision,
            entries: BTreeMap::new(),
            aliases: BTreeMap::new(),
            codes: BTreeMap::new(),
            domains: BTreeMap::new(),
        };
        for entry in doc.algorithms {
            registry.add(entry)?;
        }
        for entry in registry.entries.values() {
            registry.check_components(entry)?;
        }
        let mut domain_strings = BTreeSet::new();
        for domain in doc.signing_domains {
            registry.check_domain(&domain, &mut domain_strings)?;
            if registry.domains.contains_key(&domain.id) {
                return Err(RegistryError::BadSigningDomain(domain.id));
            }
            registry.domains.insert(domain.id.clone(), domain);
        }
        Ok(registry)
    }

    fn add(&mut self, entry: AlgorithmEntry) -> Result<(), RegistryError> {
        let id = entry.id.to_string();
        if self.entries.contains_key(&entry.id) || self.aliases.contains_key(&id) {
            return Err(RegistryError::DuplicateId(id));
        }
        let block = entry.purpose.code_block();
        if entry.code & 0xff00 != block || entry.code == 0 {
            return Err(RegistryError::CodeOutsideBlock {
                id,
                code: entry.code,
                purpose: entry.purpose,
            });
        }
        if self.codes.contains_key(&entry.code) {
            return Err(RegistryError::DuplicateCode(entry.code));
        }
        let s = &entry.sizes;
        match entry.purpose {
            Purpose::Signature => {
                entry.required("public_key", s.public_key)?;
                entry.required("signature", s.signature)?;
                entry.required("seed", s.seed)?;
            }
            Purpose::Kem => {
                entry.required("encapsulation_key", s.encapsulation_key)?;
                entry.required("decapsulation_key", s.decapsulation_key)?;
                entry.required("ciphertext", s.ciphertext)?;
                entry.required("shared_secret", s.shared_secret)?;
            }
            Purpose::Aead => {
                entry.required("key", s.key)?;
                entry.required("nonce", s.nonce)?;
                entry.required("tag", s.tag)?;
            }
            Purpose::Hash | Purpose::PasswordHash => {
                entry.required("output", s.output)?;
            }
            Purpose::Kdf => {
                entry.required("output_max", s.output_max)?;
                entry.required("prk", s.prk)?;
            }
            Purpose::Mac => {
                entry.required("tag", s.tag)?;
            }
        }
        let mut last = (0u64, entry.status);
        for (index, transition) in entry.transitions.iter().enumerate() {
            if (index > 0 && transition.from <= last.0) || transition.status <= last.1 {
                return Err(RegistryError::BadTransitions(id));
            }
            last = (transition.from, transition.status);
        }
        for alias in &entry.aliases {
            if !valid_algorithm_id(alias) {
                return Err(RegistryError::InvalidId(alias.clone()));
            }
            if self.aliases.contains_key(alias)
                || self.entries.keys().any(|known| known.as_str() == alias)
            {
                return Err(RegistryError::DuplicateId(alias.clone()));
            }
            self.aliases.insert(alias.clone(), entry.id.clone());
        }
        self.codes.insert(entry.code, entry.id.clone());
        self.entries.insert(entry.id.clone(), entry);
        Ok(())
    }

    fn check_components(&self, entry: &AlgorithmEntry) -> Result<(), RegistryError> {
        let bad = || RegistryError::BadComponents(entry.id.to_string());
        if entry.class != Class::Hybrid {
            return if entry.components.is_empty() {
                Ok(())
            } else {
                Err(bad())
            };
        }
        if entry.components.len() < 2 {
            return Err(bad());
        }
        let mut classes = BTreeSet::new();
        for component in &entry.components {
            let part = self.entries.get(component).ok_or_else(bad)?;
            if part.purpose != entry.purpose || part.class == Class::Hybrid {
                return Err(bad());
            }
            classes.insert(format!("{:?}", part.class));
        }
        if !(classes.contains("Classical") && classes.contains("PostQuantum")) {
            return Err(bad());
        }
        if entry.construction.as_deref() == Some("ozma-composite-v1") {
            let sum = |f: fn(&Sizes) -> Option<usize>| -> Option<usize> {
                entry
                    .components
                    .iter()
                    .map(|c| f(&self.entries[c].sizes))
                    .sum()
            };
            if sum(|s| s.public_key) != entry.sizes.public_key
                || sum(|s| s.signature) != entry.sizes.signature
                || sum(|s| s.seed) != entry.sizes.seed
            {
                return Err(bad());
            }
        }
        Ok(())
    }

    fn check_domain(
        &self,
        domain: &SigningDomain,
        seen: &mut BTreeSet<String>,
    ) -> Result<(), RegistryError> {
        let bad = || RegistryError::BadSigningDomain(domain.id.clone());
        if domain.id.is_empty() || domain.formats.is_empty() {
            return Err(bad());
        }
        let mut versions = BTreeSet::new();
        for format in &domain.formats {
            if format.domains.is_empty() || !versions.insert(format.version) {
                return Err(bad());
            }
            for algorithm in &format.algorithms {
                match self.entries.get(algorithm) {
                    Some(entry) if entry.purpose == Purpose::Signature => {}
                    _ => return Err(bad()),
                }
            }
            for string in &format.domains {
                if string.is_empty() || !string.is_ascii() {
                    return Err(bad());
                }
                if !seen.insert(string.clone()) {
                    return Err(RegistryError::SharedDomainString(string.clone()));
                }
            }
        }
        Ok(())
    }

    pub fn revision(&self) -> u32 {
        self.revision
    }

    /// Look up a canonical ID. Aliases are not accepted here.
    pub fn get(&self, id: &str) -> Option<&AlgorithmEntry> {
        self.entries
            .iter()
            .find(|(known, _)| known.as_str() == id)
            .map(|(_, entry)| entry)
    }

    /// Look up a canonical ID or an exact alias spelling.
    pub fn resolve(&self, id: &str) -> Option<&AlgorithmEntry> {
        self.get(id)
            .or_else(|| self.aliases.get(id).and_then(|c| self.entries.get(c)))
    }

    pub fn by_code(&self, code: u16) -> Option<&AlgorithmEntry> {
        self.codes.get(&code).and_then(|id| self.entries.get(id))
    }

    /// Look up `id` (canonical only) and require `purpose`.
    pub fn require(&self, id: &str, purpose: Purpose) -> Result<&AlgorithmEntry, CryptoError> {
        let entry = self
            .get(id)
            .ok_or_else(|| CryptoError::UnknownAlgorithm(id.to_owned()))?;
        if entry.purpose != purpose {
            return Err(CryptoError::WrongPurpose {
                algorithm: entry.id.clone(),
                expected: purpose,
                actual: entry.purpose,
            });
        }
        Ok(entry)
    }

    pub fn entries(&self) -> impl Iterator<Item = &AlgorithmEntry> {
        self.entries.values()
    }

    pub fn signing_domain(&self, id: &str) -> Option<&SigningDomain> {
        self.domains.get(id)
    }

    pub fn signing_domains(&self) -> impl Iterator<Item = &SigningDomain> {
        self.domains.values()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_registry_is_valid_and_keeps_compat_codes() {
        let registry = default_registry();
        assert_eq!(registry.get("ed25519").unwrap().code, 1);
        assert_eq!(registry.get("ml-dsa-65").unwrap().code, 2);
        assert_eq!(registry.get("ml-dsa-65").unwrap().suite_byte(), Some(2));
        assert_eq!(
            registry.resolve("ml-dsa-65-v1").unwrap().id,
            AlgorithmId::ML_DSA_65
        );
        assert!(registry.get("ml-dsa-65-v1").is_none());
        assert_eq!(
            registry.by_code(7).unwrap().id,
            AlgorithmId::ML_DSA_65_ED25519
        );
        assert_eq!(registry.entries().count(), 22);
        assert!(registry.signing_domain("controller-capability").is_some());
        assert!(matches!(
            registry.require("aes-256-gcm", Purpose::Signature),
            Err(CryptoError::WrongPurpose { .. })
        ));
        assert!(matches!(
            registry.require("rsa-pss", Purpose::Signature),
            Err(CryptoError::UnknownAlgorithm(_))
        ));
    }

    #[test]
    fn transitions_apply_over_time() {
        let ed = default_registry().get("ed25519").unwrap();
        assert_eq!(ed.status_at(1_700_000_000), Status::Allowed);
        assert_eq!(ed.status_at(1_893_456_000), Status::Deprecated);
        assert_eq!(ed.status_at(2_082_758_400), Status::Forbidden);
    }

    #[test]
    fn invalid_documents_are_typed_errors() {
        let base: serde_json::Value = serde_json::from_str(EMBEDDED_REGISTRY).unwrap();
        let mutate = |f: &dyn Fn(&mut serde_json::Value)| {
            let mut doc = base.clone();
            f(&mut doc);
            Registry::from_json(&doc.to_string()).unwrap_err()
        };
        assert!(matches!(
            mutate(&|d| d["algorithms"][2]["code"] = 1.into()),
            RegistryError::DuplicateCode(1)
        ));
        assert!(matches!(
            mutate(&|d| d["algorithms"][0]["code"] = 300.into()),
            RegistryError::CodeOutsideBlock { .. }
        ));
        assert!(matches!(
            mutate(&|d| d["algorithms"][0]["id"] = "Ed25519".into()),
            RegistryError::Json(_)
        ));
        assert!(matches!(
            mutate(&|d| d["schema"] = "org.ozma.crypto-suite/2".into()),
            RegistryError::Schema(_)
        ));
        assert!(matches!(
            mutate(&|d| d["algorithms"][6]["components"][1] = "ml-dsa-87".into()),
            RegistryError::BadComponents(_)
        ));
        assert!(matches!(
            mutate(&|d| d["signing_domains"][1]["formats"][0]["domains"][0] =
                "ozma-component-release-v2".into()),
            RegistryError::SharedDomainString(_)
        ));
        assert!(matches!(
            mutate(&|d| d["algorithms"][0]["extra"] = true.into()),
            RegistryError::Json(_)
        ));
    }
}
