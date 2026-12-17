// SPDX-License-Identifier: AGPL-3.0-only
//! Signing with the controller identity and mesh CA keys, under explicit
//! domains (A6: distinct domains, no implicit trust transfer).
//!
//! | Domain | Key | Signed bytes | Who |
//! |---|---|---|---|
//! | [`SignDomain::Scoped`] | controller identity | A6 `algorithm-id-v1` framing: `"ozma-controller-identity-v1/<capability>/<label>" \|\| 0 \|\| u32be(len "ed25519") \|\| "ed25519" \|\| u32be(len kid) \|\| kid \|\| payload` | `identity.sign` (msp-it, mesh-connect) |
//! | [`SignDomain::MeshNodeCertificate`] | mesh CA | `pairing.NodeCertificate.to_bytes()`: `node_id \|\| 0 \|\| public_key \|\| ",".join(caps) \|\| 0 \|\| f64be(not_after)` built by the core from typed fields | `identity.sign` (mesh-connect) |
//! | [`SignDomain::SessionInit`] | controller identity | `session.py`: `eph_pub \|\| node_id \|\| f64be(ts) \|\| "controller"` | core only (session key exchange stays in the core) |
//!
//! The capability name in a scoped domain is the caller's, set by the core,
//! so no capability can sign in another's domain; the legacy framings are
//! only reachable through typed fields that cannot produce the other
//! framings' bytes (node IDs and capability names may not contain NUL or
//! `,`). Scoped signatures use the crypto suite's signer and framing;
//! legacy ones the same Ed25519 key through `ozma-crypto`.

use ozma_crypto::keys::IdentityKeyPair;
use ozma_crypto_suite::{algorithm_id_message, AlgorithmId};

use crate::error::KeyError;
use crate::jwt_ring::kid;

pub const SCOPED_DOMAIN_PREFIX: &str = "ozma-controller-identity-v1";
pub const ED25519: &str = "ed25519";

/// The core's signing keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CoreKey {
    ControllerIdentity,
    MeshCa,
    /// The X.509 mesh CA (ECDSA P-256, [`crate::mesh_x509`]).
    MeshCaX509,
    /// The JWT signing ring's current key (core minor 5,
    /// OIDC-ID-TOKEN-DOMAIN): signs only `oidc-id-token-v1`.
    Jwt,
}

impl CoreKey {
    pub fn as_str(self) -> &'static str {
        match self {
            CoreKey::ControllerIdentity => "controller-identity",
            CoreKey::MeshCa => "mesh-ca",
            CoreKey::MeshCaX509 => "mesh-ca-x509",
            CoreKey::Jwt => "jwt",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "controller-identity" => Some(CoreKey::ControllerIdentity),
            "mesh-ca" => Some(CoreKey::MeshCa),
            "mesh-ca-x509" => Some(CoreKey::MeshCaX509),
            "jwt" => Some(CoreKey::Jwt),
            _ => None,
        }
    }

    /// Capabilities allowed to open a signing handle for this key (contract
    /// `identity.sign`: msp-it and mesh-connect; mesh CA: mesh-connect,
    /// which holds the certificate registry; X.509 mesh CA: mesh-connect,
    /// which holds the issuance ledger and revocations).
    pub fn allowed_callers(self) -> &'static [&'static str] {
        match self {
            CoreKey::ControllerIdentity => &["msp-it", "mesh-connect"],
            CoreKey::MeshCa | CoreKey::MeshCaX509 => &["mesh-connect"],
            CoreKey::Jwt => &["identity-services"],
        }
    }
}

/// What to sign.
#[derive(Debug, Clone, PartialEq)]
pub enum SignDomain {
    Scoped { capability: String, label: String, payload: Vec<u8> },
    MeshNodeCertificate { node_id: String, public_key: [u8; 32], capabilities: Vec<String>, not_after: f64 },
    SessionInit { ephemeral_public: [u8; 32], node_id: String, timestamp: f64 },
}

fn label_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
}

fn field_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 256 && !s.contains('\0') && !s.contains(',')
}

impl SignDomain {
    /// The key this domain signs with.
    pub fn key(&self) -> CoreKey {
        match self {
            SignDomain::Scoped { .. } | SignDomain::SessionInit { .. } => CoreKey::ControllerIdentity,
            SignDomain::MeshNodeCertificate { .. } => CoreKey::MeshCa,
        }
    }

    /// The A6 signing-domain string of a scoped domain.
    pub fn scoped_domain(capability: &str, label: &str) -> String {
        format!("{SCOPED_DOMAIN_PREFIX}/{capability}/{label}")
    }

    /// The exact signed bytes for a key with ID `key_id`.
    pub fn message(&self, key_id: &str) -> Result<Vec<u8>, KeyError> {
        match self {
            SignDomain::Scoped { capability, label, payload } => {
                if !label_ok(label) || !label_ok(capability) {
                    return Err(KeyError::Invalid("label must be 1-64 of [a-z0-9.-]".into()));
                }
                let alg = AlgorithmId::new(ED25519).expect("registered");
                Ok(algorithm_id_message(Self::scoped_domain(capability, label).as_bytes(), &alg, key_id, payload))
            }
            SignDomain::MeshNodeCertificate { node_id, public_key, capabilities, not_after } => {
                if !field_ok(node_id) || !capabilities.iter().all(|c| field_ok(c)) || !not_after.is_finite() {
                    return Err(KeyError::Invalid("certificate fields: node_id and capabilities without NUL or ',', finite not_after".into()));
                }
                let mut m = node_id.as_bytes().to_vec();
                m.push(0);
                m.extend_from_slice(public_key);
                m.extend_from_slice(capabilities.join(",").as_bytes());
                m.push(0);
                m.extend_from_slice(&not_after.to_be_bytes());
                Ok(m)
            }
            SignDomain::SessionInit { ephemeral_public, node_id, timestamp } => {
                if !field_ok(node_id) || !timestamp.is_finite() {
                    return Err(KeyError::Invalid("session init: node_id and finite timestamp".into()));
                }
                let mut m = ephemeral_public.to_vec();
                m.extend_from_slice(node_id.as_bytes());
                m.extend_from_slice(&timestamp.to_be_bytes());
                m.extend_from_slice(b"controller");
                Ok(m)
            }
        }
    }
}

/// A signature and what it was made with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signature {
    pub key: CoreKey,
    pub key_id: String,
    pub algorithm: &'static str,
    pub signature: [u8; 64],
}

/// Sign `domain` with `pair` (the key `domain.key()` names).
pub(crate) fn sign(pair: &IdentityKeyPair, domain: &SignDomain) -> Result<Signature, KeyError> {
    let pk = pair.public_key();
    let key_id = kid(&pk);
    let msg = domain.message(&key_id)?;
    let signature = match domain {
        SignDomain::Scoped { .. } => {
            let providers = crate::secrets::providers();
            let alg = AlgorithmId::new(ED25519).expect("registered");
            let seed = &pair.private_key_bytes()[..32];
            let signer = providers.signer_from_seed(&alg, seed).map_err(|e| KeyError::Invalid(e.to_string()))?;
            if signer.public_key() != pk {
                return Err(KeyError::Invalid("crypto suite signer derived a different public key".into()));
            }
            signer
                .sign(&msg)
                .map_err(|e| KeyError::Invalid(e.to_string()))?
                .try_into()
                .map_err(|_| KeyError::Invalid("Ed25519 signature is not 64 bytes".into()))?
        }
        _ => pair.sign(&msg),
    };
    Ok(Signature {
        key: domain.key(),
        key_id,
        algorithm: ED25519,
        signature,
    })
}

/// Verify a signature over `domain` with `public_key` (for consumers and tests).
pub fn verify(public_key: &[u8; 32], domain: &SignDomain, signature: &[u8; 64]) -> bool {
    domain.message(&kid(public_key)).is_ok_and(|m| IdentityKeyPair::verify(&m, signature, public_key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domains_are_separated() {
        let pair = IdentityKeyPair::from_seed(&[4u8; 32]);
        let pk = pair.public_key();
        let a = SignDomain::Scoped { capability: "msp-it".into(), label: "ota-envelope".into(), payload: b"x".to_vec() };
        let s = sign(&pair, &a).unwrap();
        assert!(verify(&pk, &a, &s.signature));
        for other in [
            SignDomain::Scoped { capability: "mesh-connect".into(), label: "ota-envelope".into(), payload: b"x".to_vec() },
            SignDomain::Scoped { capability: "msp-it".into(), label: "other".into(), payload: b"x".to_vec() },
        ] {
            assert!(!verify(&pk, &other, &s.signature));
        }
        // Raw signing of the payload is not what the domain signs.
        assert!(!IdentityKeyPair::verify(b"x", &s.signature, &pk));
        assert!(SignDomain::Scoped { capability: "msp-it".into(), label: "A/B".into(), payload: vec![] }.message("k").is_err());
    }

    #[test]
    fn legacy_framings_match_python() {
        // NodeCertificate.to_bytes and session.py's payload.
        let cert = SignDomain::MeshNodeCertificate {
            node_id: "n1".into(),
            public_key: [1u8; 32],
            capabilities: vec!["hid".into(), "video".into()],
            not_after: 1.5,
        };
        let mut want = b"n1\0".to_vec();
        want.extend_from_slice(&[1u8; 32]);
        want.extend_from_slice(b"hid,video\0");
        want.extend_from_slice(&1.5f64.to_be_bytes());
        assert_eq!(cert.message("k").unwrap(), want);
        let bad = SignDomain::MeshNodeCertificate { node_id: "n\u{0}1".into(), public_key: [0; 32], capabilities: vec![], not_after: 1.0 };
        assert!(bad.message("k").is_err());
        let ses = SignDomain::SessionInit { ephemeral_public: [2u8; 32], node_id: "n1".into(), timestamp: 2.0 };
        let mut want = [2u8; 32].to_vec();
        want.extend_from_slice(b"n1");
        want.extend_from_slice(&2.0f64.to_be_bytes());
        want.extend_from_slice(b"controller");
        assert_eq!(ses.message("k").unwrap(), want);
    }
}
