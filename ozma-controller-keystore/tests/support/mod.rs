// SPDX-License-Identifier: AGPL-3.0-only
//! Shared fixture for the mesh PKI tests: a controller directory with a
//! generated master, the key store with the X.509 mesh CA enabled, the
//! `KeystoreService` with mesh-connect's leases, and mesh-connect's calls
//! with the exact argument shapes of `ozma-mesh-connect/src/core.rs`
//! (R-mesh-connect `4929e3b60`).
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use ozma_capability::context::Caller;
use ozma_capability::fault::FaultError;
use ozma_capability::host::{CoreCall, CoreService};
use ozma_capability::manifest::{Lease, LeaseAccess, LeaseKind, LeaseUse};
use ozma_controller_keystore::at_rest::KeyPaths;
use ozma_controller_keystore::mesh_x509::feed::{self, RevocationEntry};
use ozma_controller_keystore::mesh_x509::x509::{self, Cert};
use ozma_controller_keystore::mesh_x509::MeshCaX509Options;
use ozma_controller_keystore::service::StaticLeases;
use ozma_controller_keystore::{KeyStore, KeyStoreOptions, KeystoreService};
use serde_json::{json, Value};

pub fn fixture() -> Value {
    serde_json::from_str(include_str!("../fixtures/mesh_pki.json")).unwrap()
}

pub fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

pub fn lease(id: &str, name: &str, kind: LeaseKind) -> Lease {
    Lease { id: id.into(), kind, name: name.into(), use_: LeaseUse::Exclusive, share_within: None, access: LeaseAccess::ReadWrite, egress: None, overlap: None }
}

pub struct Fx {
    pub dir: tempfile::TempDir,
    pub ctl: PathBuf,
    pub paths: KeyPaths,
    pub svc: KeystoreService,
    pub leases: Arc<StaticLeases>,
}

/// Write the fixture's Python CA (`crypto.json` `mesh_ca`) as a legacy
/// `OZMA_MESH_CA_DIR`.
pub fn write_python_ca(dir: &Path) {
    let c = fixture();
    std::fs::create_dir_all(dir).unwrap();
    ozma_controller_keystore::fsio::write_private(&dir.join("mesh-ca.cert.pem"), c["mesh_ca"]["certificate_pem"].as_str().unwrap().as_bytes()).unwrap();
    ozma_controller_keystore::fsio::write_private(&dir.join("mesh-ca.key.pem"), c["mesh_ca"]["key_pem"].as_str().unwrap().as_bytes()).unwrap();
}

pub fn store_options(legacy: Option<PathBuf>) -> KeyStoreOptions {
    KeyStoreOptions { mesh_ca_x509: MeshCaX509Options { enabled: true, legacy_dir: legacy, create_if_missing: true }, ..Default::default() }
}

/// A controller whose store imports the fixture's Python CA on first use
/// (as the port's mock core is seeded with it), or creates one.
pub fn fx(python_ca: bool) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let ctl = dir.path().join("ctl");
    let paths = KeyPaths::for_controller(&ctl);
    paths.load_master_key(true).unwrap();
    let legacy = ctl.join("mesh_ca");
    if python_ca {
        write_python_ca(&legacy);
    }
    let store = Arc::new(KeyStore::open(paths.clone(), store_options(Some(legacy))).unwrap());
    let leases = Arc::new(StaticLeases::default());
    leases.set(
        "mesh-connect",
        1,
        vec![
            lease("turn-secret", "mesh-connect/turn-hmac", LeaseKind::Secret),
            lease("wg-keys", "mesh-connect/wg-keys", LeaseKind::Secret),
        ],
    );
    leases.set("msp-it", 1, vec![]);
    leases.set("grid", 1, vec![]);
    Fx { svc: KeystoreService::new(store, leases.clone()), leases, paths, ctl, dir }
}

pub async fn call_as(svc: &KeystoreService, cap: &str, method: &str, args: Value) -> Result<Value, FaultError> {
    svc.call(CoreCall {
        caller: Caller { capability: cap.into(), generation: 1 },
        contract: "org.ozma.controller.core".into(),
        major: 1,
        method: method.into(),
        args: args.as_object().unwrap().clone(),
        delegated: None,
        timeout_ms: 30_000,
    })
    .await
}

pub async fn call(svc: &KeystoreService, method: &str, args: Value) -> Result<Value, FaultError> {
    call_as(svc, "mesh-connect", method, args).await
}

// ------------------------------------------------------------------ mesh-connect's core.rs calls

fn b64_field(v: &Value, k: &str) -> Vec<u8> {
    B64.decode(v[k].as_str().unwrap_or_else(|| panic!("no {k} in {v}"))).unwrap()
}

/// `core::open_key`.
pub async fn open_key(svc: &KeystoreService, key: &str) -> Result<String, FaultError> {
    let v = call(svc, "secrets.open", json!({"key": key, "operations": ["sign"]})).await?;
    Ok(v["handle"].as_str().unwrap().to_string())
}

/// `core::sign_leaf_tbs`.
pub async fn sign_leaf_tbs(svc: &KeystoreService, ca_key_id: &str, tbs: &[u8]) -> Result<Vec<u8>, FaultError> {
    let handle = open_key(svc, "mesh-ca-x509").await?;
    let v = call(svc, "identity.sign", json!({"handle": handle, "domain": "mesh-x509-tbs-v1", "key_id": ca_key_id, "tbs_der_b64": B64.encode(tbs)})).await?;
    Ok(b64_field(&v, "signature_b64"))
}

/// `core::sign_feed`.
pub async fn sign_feed(svc: &KeystoreService, ca_key_id: &str, payload: &[u8]) -> Result<Vec<u8>, FaultError> {
    let handle = open_key(svc, "mesh-ca-x509").await?;
    let v = call(svc, "identity.sign", json!({"handle": handle, "domain": "mesh-revocation-feed-v1", "key_id": ca_key_id, "payload_b64": B64.encode(payload)})).await?;
    Ok(b64_field(&v, "signature_b64"))
}

/// `mesh_ca::CaView`, from `identity.public_keys` as the port reads it.
pub struct CaView {
    pub current: Cert,
    pub previous: Option<(Cert, Option<f64>, bool)>,
}

fn parse_frac(s: &str) -> Option<f64> {
    ozma_controller_keystore::mesh_x509::parse_timestamp(s)
}

impl CaView {
    pub async fn load(svc: &KeystoreService) -> Option<CaView> {
        let keys = call(svc, "identity.public_keys", json!({})).await.unwrap()["keys"].as_array().unwrap().clone();
        let ca: Vec<&Value> = keys.iter().filter(|k| k["purpose"] == "mesh-ca-x509").collect();
        let cert = |k: &Value| k["certificate_der_b64"].as_str().and_then(|s| B64.decode(s).ok()).and_then(|d| Cert::parse(&d));
        let current = ca.iter().find(|k| k["current"] == true).and_then(|k| cert(k))?;
        let previous = ca.iter().find(|k| k["current"] == false).and_then(|k| {
            let until = k["overlap_until"].as_str().and_then(parse_frac);
            Some((cert(k)?, until, k["can_sign"].as_bool().unwrap_or(false)))
        });
        Some(CaView { current, previous })
    }

    pub fn overlap_active(&self) -> bool {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64();
        matches!(&self.previous, Some((_, Some(until), _)) if *until > now)
    }

    pub fn chain_pem(&self) -> String {
        let mut s = self.current.pem();
        if let (Some((p, _, _)), true) = (&self.previous, self.overlap_active()) {
            s.push_str(&p.pem());
        }
        s
    }
}

/// `mesh_ca::sign_csr` (after the port's CSR checks): the leaf PEM and chain.
pub async fn issue(svc: &KeystoreService, csr_pem: &str, node_id: &str, days: i64) -> Result<(Cert, String), FaultError> {
    use ozma_controller_keystore::mesh_x509::csr;
    let ca = CaView::load(svc).await.expect("mesh CA configured");
    let req = csr::load_csr(csr_pem).unwrap();
    csr::verify_csr_node(&req, node_id).unwrap();
    let t = now_secs();
    let serial = x509::random_serial();
    let tbs = x509::mesh_leaf_tbs(&req, &ca.current, &serial, t - 300, t + days * 86_400);
    let sig = sign_leaf_tbs(svc, &ca.current.fingerprint(), &tbs).await?;
    let cert = Cert::parse(&x509::assemble(&tbs, &sig)).unwrap();
    assert!(cert.signed_by(&ca.current.spki));
    Ok((cert, ca.chain_pem()))
}

/// `mesh_ca::sign_feed`: current CA, plus the previous one during the overlap.
pub async fn feed_of(svc: &KeystoreService, entries: &[RevocationEntry], ttl: i64) -> Value {
    let ca = CaView::load(svc).await.unwrap();
    let issued = now_secs();
    let (i, x) = (rfc3339(issued), rfc3339(issued + ttl));
    let kid = ca.current.fingerprint();
    let payload = feed::canonical_body(&i, &x, &kid, entries).unwrap();
    let primary = feed::signature_entry(&payload, &kid, &sign_feed(svc, &kid, &payload).await.unwrap());
    let mut all = vec![primary.clone()];
    if let (Some((prev, _, true)), true) = (&ca.previous, ca.overlap_active()) {
        let pid = prev.fingerprint();
        let pp = feed::canonical_body(&i, &x, &pid, entries).unwrap();
        all.push(feed::signature_entry(&pp, &pid, &sign_feed(svc, &pid, &pp).await.unwrap()));
    }
    feed::build_feed(&i, &x, &primary, &payload, all)
}

pub fn rfc3339(secs: i64) -> String {
    ozma_controller_keystore::mesh_x509::format_timestamp(secs)
}

/// A P-256 CSR for `cn` with DNS SANs `sans` (the port's `tests/support::csr`).
pub fn csr(cn: &str, sans: &[&str]) -> (String, x509::EcKey) {
    let (key, _) = x509::EcKey::generate();
    let spki = key.spki();
    let subject = x509::name(&[(x509::OID_CN, cn)]);
    let san = x509::san_dns(sans);
    let info = yasna_csr_info(&subject, &spki.der, &san);
    let sig = key.sign(&info);
    let der = yasna::construct_der(|w| {
        w.write_sequence(|w| {
            w.next().write_der(&info);
            w.next().write_sequence(|w| w.next().write_oid(&yasna::models::ObjectIdentifier::from_slice(x509::OID_ECDSA_SHA256)));
            w.next().write_bitvec_bytes(&sig, sig.len() * 8);
        })
    });
    (x509::pem("CERTIFICATE REQUEST", &der), key)
}

fn yasna_csr_info(subject: &[u8], spki: &[u8], san: &[u8]) -> Vec<u8> {
    use yasna::models::ObjectIdentifier as Oid;
    yasna::construct_der(|w| {
        w.write_sequence(|w| {
            w.next().write_u8(0);
            w.next().write_der(subject);
            w.next().write_der(spki);
            w.next().write_tagged_implicit(yasna::Tag::context(0), |w| {
                w.write_set(|w| {
                    w.next().write_sequence(|w| {
                        w.next().write_oid(&Oid::from_slice(&[1, 2, 840, 113549, 1, 9, 14]));
                        w.next().write_set(|w| {
                            w.next().write_sequence(|w| {
                                w.next().write_sequence(|w| {
                                    w.next().write_oid(&Oid::from_slice(&[2, 5, 29, 17]));
                                    w.next().write_bytes(san);
                                })
                            })
                        })
                    })
                })
            });
        })
    })
}

/// The 32-byte private scalar of a PKCS#8 P-256 key (`04 20` after version 1).
pub fn p256_scalar(pkcs8: &[u8]) -> Vec<u8> {
    let i = pkcs8.windows(5).position(|w| w == [0x02, 0x01, 0x01, 0x04, 0x20]).expect("ECPrivateKey");
    pkcs8[i + 5..i + 37].to_vec()
}

pub fn entry(fp: &str, serial: &str, reason: &str) -> RevocationEntry {
    RevocationEntry { fingerprint: fp.into(), serial: serial.into(), reason: reason.into(), revoked_at: 0.0 }
}
