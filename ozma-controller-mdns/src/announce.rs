// SPDX-License-Identifier: AGPL-3.0-only
//! The controller's `_ozma-ctrl._tcp` announcement, signed with the
//! controller identity.
//!
//! # Record set
//!
//! As legacy `DiscoveryService.announce_controller` (controller/discovery.py)
//! registers it: instance `<controller_id>._ozma-ctrl._tcp.local.`, SRV
//! target `<controller_id>.local.` on the API port, one A record (the
//! address `_get_local_ip` picks), TXT `api_port`, `controller_id`,
//! `version=1`, `mesh_transports=wg,quic` and, when configured,
//! `api_origin`. The controller ID is legacy's
//! `mesh_ca.controller_keypair.fingerprint()` (main.py:967): the first 16
//! bytes of SHA-256 of the controller identity public key, upper-case hex
//! in groups of four separated by spaces ([`legacy_controller_id`]); the
//! C4 key store holds that same key (`mesh_registry.json`), so peers that
//! linked this controller by its legacy ID keep it.
//!
//! # Signature (new)
//!
//! Appended TXT entries, in this order:
//!
//! | Key | Value |
//! |---|---|
//! | `id_key` | the controller identity Ed25519 public key, standard base64 |
//! | `id_kid` | its key ID, `hex(sha256(public key))[..16]` (`controller.info.controller_id`) |
//! | `id_ts` | signing time, Unix seconds |
//! | `id_addrs` | the announced addresses, comma-separated, as in the A/AAAA records |
//! | `id_sig` | the Ed25519 signature, standard base64; always last |
//!
//! The signature is the C4 key store's `identity.sign` scoped domain
//! for the core (A6 `algorithm-id-v1` framing, `ozma-controller-keystore`
//! `signing.rs`):
//!
//! ```text
//! message = "ozma-controller-identity-v1/core/mdns-controller-ad" || 0x00
//!           || u32be(7) || "ed25519" || u32be(len kid) || kid || payload
//! payload = "ozma-ctrl-ad-id-v1"
//!           || lp(instance) || lp(SRV target) || lp(decimal SRV port)
//!           || lp(entry) for every TXT entry except `id_sig`, sorted bytewise
//! lp(x)   = u32be(len x) || x
//! ```
//!
//! The capability part of the domain is `core`, the name the host gives the
//! core as a caller; capabilities sign only under their own name, and only
//! msp-it and mesh-connect may sign with the controller identity at all, so
//! no capability can produce this domain.
//!
//! A verifier ([`verify`]) checks the signature with `id_key`, that `id_kid`
//! is that key's ID, and reports whether `controller_id` is the key's legacy
//! fingerprint (the announcement then names the key that signed it) and
//! whether a given address is among `id_addrs`. Which keys to trust stays the
//! verifier's (peer handling, in discovery). The signature carries no nonce
//! and is renewed only when the announcement changes, so legacy peers see no
//! periodic TXT updates; a recorded announcement can be replayed while its
//! content stays true (same key, ports and addresses).
//!
//! Legacy Python peers and ozma-node ignore the extra TXT entries: zeroconf
//! hands them to `_resolve_peer` as properties nobody reads, and ozma-node
//! browses no `_ozma-ctrl._tcp` (its only signed mDNS is ozma-mesh's
//! cluster-key scheme on `_ozma-mesh._udp`).

use std::fmt::Write as _;
use std::net::IpAddr;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use sha2::{Digest, Sha256};

use crate::engine::Service;

pub const SERVICE_TYPE: &str = "_ozma-ctrl._tcp.local.";
/// The A6 signing domain (`SignDomain::Scoped { capability: "core", label }`).
pub const SIGN_CAPABILITY: &str = "core";
pub const SIGN_LABEL: &str = "mdns-controller-ad";
pub const DOMAIN: &str = "ozma-controller-identity-v1/core/mdns-controller-ad";
pub const PAYLOAD_PREFIX: &[u8] = b"ozma-ctrl-ad-id-v1";
pub const ALGORITHM: &str = "ed25519";
/// Legacy's ID when no controller key exists (main.py:970).
pub const FALLBACK_ID: &str = "ozma-controller";

/// Signs announcements with the controller identity (the core's key store).
pub trait AdSigner: Send + Sync {
    /// The Ed25519 public key; `None` while the key store has none yet
    /// (main.py creates it on a first start).
    fn public_key(&self) -> Option<[u8; 32]>;
    /// Ed25519 signature with the key `public` over
    /// `domain_message(kid(public), payload)`; an error when the store's key
    /// is no longer `public`.
    fn sign(&self, public: &[u8; 32], payload: &[u8]) -> Result<[u8; 64], String>;
}

fn hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        let _ = write!(s, "{x:02x}");
    }
    s
}

/// The key store's key ID (`jwt_ring::kid`).
pub fn key_id(public: &[u8; 32]) -> String {
    hex(&Sha256::digest(public))[..16].to_string()
}

/// `transport.IdentityKeyPair.fingerprint()`: SHA-256 hex, first 32
/// characters, upper case, groups of four joined by spaces.
pub fn legacy_controller_id(public: &[u8; 32]) -> String {
    let h = hex(&Sha256::digest(public)).to_ascii_uppercase();
    (0..32).step_by(4).map(|i| &h[i..i + 4]).collect::<Vec<_>>().join(" ")
}

fn lp(out: &mut Vec<u8>, b: &[u8]) {
    out.extend_from_slice(&(b.len() as u32).to_be_bytes());
    out.extend_from_slice(b);
}

/// A6 `algorithm_id_message(domain, ed25519, kid, payload)`.
pub fn domain_message(kid: &str, payload: &[u8]) -> Vec<u8> {
    let mut m = DOMAIN.as_bytes().to_vec();
    m.push(0);
    lp(&mut m, ALGORITHM.as_bytes());
    lp(&mut m, kid.as_bytes());
    m.extend_from_slice(payload);
    m
}

/// The signed payload of a record set (TXT entries other than `id_sig`).
pub fn payload(instance: &str, target: &str, port: u16, txt: &[Vec<u8>]) -> Vec<u8> {
    let mut entries: Vec<&Vec<u8>> = txt.iter().filter(|e| !e.starts_with(b"id_sig=") && e.as_slice() != b"id_sig").collect();
    entries.sort();
    let mut p = PAYLOAD_PREFIX.to_vec();
    lp(&mut p, instance.as_bytes());
    lp(&mut p, target.as_bytes());
    lp(&mut p, port.to_string().as_bytes());
    for e in entries {
        lp(&mut p, e);
    }
    p
}

/// What this controller announces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Announcement {
    pub controller_id: String,
    pub api_port: u16,
    /// `OZMA_API_PUBLIC_ORIGIN` (advertised as `api_origin` when set).
    pub api_origin: String,
    pub addresses: Vec<IpAddr>,
}

impl Announcement {
    pub fn instance(&self) -> String {
        format!("{}.{SERVICE_TYPE}", self.controller_id)
    }

    pub fn host(&self) -> String {
        format!("{}.local.", self.controller_id)
    }

    fn txt_pairs(&self) -> Vec<(String, String)> {
        let mut t = vec![
            ("api_port".to_string(), self.api_port.to_string()),
            ("controller_id".to_string(), self.controller_id.clone()),
            ("version".to_string(), "1".to_string()),
            ("mesh_transports".to_string(), "wg,quic".to_string()),
        ];
        if !self.api_origin.is_empty() {
            t.push(("api_origin".into(), self.api_origin.clone()));
        }
        t
    }

    /// The record set; signed when a signer is given (`ts`: signing time).
    pub fn service(&self, signer: Option<&dyn AdSigner>, ts: u64) -> Result<Service, String> {
        let mut txt: Vec<Vec<u8>> = self.txt_pairs().into_iter().map(|(k, v)| format!("{k}={v}").into_bytes()).collect();
        let mut svc = Service {
            service_type: SERVICE_TYPE.into(),
            instance: self.instance(),
            host: self.host(),
            addresses: self.addresses.clone(),
            port: self.api_port,
            txt: Vec::new(),
        };
        if let Some(s) = signer {
            let pk = s.public_key().ok_or("no controller identity key")?;
            let kid = key_id(&pk);
            let addrs: Vec<String> = self.addresses.iter().map(IpAddr::to_string).collect();
            txt.push(format!("id_key={}", B64.encode(pk)).into_bytes());
            txt.push(format!("id_kid={kid}").into_bytes());
            txt.push(format!("id_ts={ts}").into_bytes());
            txt.push(format!("id_addrs={}", addrs.join(",")).into_bytes());
            let sig = s.sign(&pk, &payload(&svc.instance, &svc.host, svc.port, &txt))?;
            txt.push(format!("id_sig={}", B64.encode(sig)).into_bytes());
        }
        svc.txt = txt;
        Ok(svc)
    }
}

/// A verified announcement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified {
    pub public_key: [u8; 32],
    pub key_id: String,
    pub signed_at: u64,
    pub addresses: Vec<String>,
    /// `controller_id` is the legacy fingerprint of the signing key.
    pub id_matches_key: bool,
}

impl Verified {
    pub fn covers_address(&self, a: &IpAddr) -> bool {
        self.addresses.iter().any(|x| x.parse::<IpAddr>().ok().as_ref() == Some(a))
    }
}

fn txt_value<'a>(txt: &'a [Vec<u8>], key: &str) -> Option<&'a [u8]> {
    let prefix = format!("{key}=");
    txt.iter().find(|e| e.starts_with(prefix.as_bytes())).map(|e| &e[prefix.len()..])
}

/// Check an announcement's identity signature. `Ok(None)`: not signed.
pub fn verify(instance: &str, target: &str, port: u16, txt: &[Vec<u8>]) -> Result<Option<Verified>, String> {
    let Some(sig) = txt_value(txt, "id_sig") else {
        return Ok(None);
    };
    let text = |k: &str| -> Result<String, String> {
        let v = txt_value(txt, k).ok_or_else(|| format!("signed announcement has no {k}"))?;
        String::from_utf8(v.to_vec()).map_err(|_| format!("{k} is not UTF-8"))
    };
    let pk: [u8; 32] = B64
        .decode(text("id_key")?)
        .ok()
        .and_then(|b| b.try_into().ok())
        .ok_or("id_key is not a base64 Ed25519 public key")?;
    let kid = text("id_kid")?;
    if kid != key_id(&pk) {
        return Err("id_kid is not the key ID of id_key".into());
    }
    let signed_at: u64 = text("id_ts")?.parse().map_err(|_| "id_ts is not a number")?;
    let addresses: Vec<String> = text("id_addrs")?.split(',').filter(|s| !s.is_empty()).map(str::to_string).collect();
    let sig: [u8; 64] = B64.decode(sig).ok().and_then(|b| b.try_into().ok()).ok_or("id_sig is not a base64 Ed25519 signature")?;
    let key = VerifyingKey::from_bytes(&pk).map_err(|e| format!("id_key: {e}"))?;
    key.verify(&domain_message(&kid, &payload(instance, target, port, txt)), &Signature::from_bytes(&sig))
        .map_err(|_| "id_sig does not verify".to_string())?;
    let id = txt_value(txt, "controller_id").map(|v| String::from_utf8_lossy(v).into_owned());
    Ok(Some(Verified {
        public_key: pk,
        key_id: kid,
        signed_at,
        addresses,
        id_matches_key: id.as_deref() == Some(legacy_controller_id(&pk).as_str()),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use std::net::Ipv4Addr;

    struct K(SigningKey);
    impl K {
        fn pk(&self) -> [u8; 32] {
            self.0.verifying_key().to_bytes()
        }
    }
    impl AdSigner for K {
        fn public_key(&self) -> Option<[u8; 32]> {
            Some(self.pk())
        }
        fn sign(&self, public: &[u8; 32], payload: &[u8]) -> Result<[u8; 64], String> {
            assert_eq!(public, &self.pk());
            Ok(self.0.sign(&domain_message(&key_id(public), payload)).to_bytes())
        }
    }

    #[test]
    fn signed_announcement_verifies_and_tampering_fails() {
        let k = K(SigningKey::from_bytes(&[4; 32]));
        let id = legacy_controller_id(&k.pk());
        assert_eq!(id.len(), 39);
        assert_eq!(id.split(' ').count(), 8);
        let a = Announcement { controller_id: id.clone(), api_port: 7380, api_origin: String::new(), addresses: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)] };
        let s = a.service(Some(&k), 1_700_000_000).unwrap();
        let txt: Vec<String> = s.txt.iter().map(|t| String::from_utf8(t.clone()).unwrap()).collect();
        assert_eq!(&txt[..4], ["api_port=7380", format!("controller_id={id}").as_str(), "version=1", "mesh_transports=wg,quic"]);
        assert!(txt[8].starts_with("id_sig="));
        let v = verify(&s.instance, &s.host, s.port, &s.txt).unwrap().unwrap();
        assert!(v.id_matches_key);
        assert_eq!(v.key_id, key_id(&k.pk()));
        assert!(v.covers_address(&IpAddr::V4(Ipv4Addr::LOCALHOST)));
        assert!(!v.covers_address(&IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))));
        // TXT order does not matter.
        let mut shuffled = s.txt.clone();
        shuffled.reverse();
        assert!(verify(&s.instance, &s.host, s.port, &shuffled).unwrap().is_some());
        // Port, instance, target, a TXT value: each breaks it.
        assert!(verify(&s.instance, &s.host, 7381, &s.txt).is_err());
        assert!(verify("x._ozma-ctrl._tcp.local.", &s.host, s.port, &s.txt).is_err());
        assert!(verify(&s.instance, "x.local.", s.port, &s.txt).is_err());
        let mut t = s.txt.clone();
        t[0] = b"api_port=1".to_vec();
        assert!(verify(&s.instance, &s.host, s.port, &t).is_err());
        let mut t = s.txt.clone();
        t[7] = b"id_addrs=10.0.0.1".to_vec();
        assert!(verify(&s.instance, &s.host, s.port, &t).is_err());
        // Another key's signature over the same content.
        let other = K(SigningKey::from_bytes(&[5; 32]));
        let mut t = s.txt.clone();
        let forged = a.service(Some(&other), 1_700_000_000).unwrap();
        t[8] = forged.txt[8].clone();
        assert!(verify(&s.instance, &s.host, s.port, &t).is_err());
        // Signed by another key but naming this controller: verifies, the ID does not match.
        let v = verify(&forged.instance, &forged.host, forged.port, &forged.txt).unwrap().unwrap();
        assert!(!v.id_matches_key);
        // Unsigned.
        let plain = a.service(None, 0).unwrap();
        assert_eq!(plain.txt.len(), 4);
        assert!(verify(&plain.instance, &plain.host, plain.port, &plain.txt).unwrap().is_none());
    }
}
