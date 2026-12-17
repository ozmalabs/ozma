// SPDX-License-Identifier: AGPL-3.0-only
//! mesh-connect's PKI tests (`ozma-mesh-connect/tests/pki.rs`, R-mesh-connect
//! `4929e3b60`) against the real key store instead of the port's mock core,
//! with the port's exact calls (`tests/support`), TBS builder and feed body
//! (the verbatim `x509.rs` copy and the copied `canonical_body`), so the
//! bytes signed are the bytes the port sends:
//!
//! * Python-issued leaves and Python-signed (single and dual) feeds verify
//!   in Rust (our verifier and `ozma_mesh::revocations`, the node's), and the
//!   core's policies accept exactly what Python produced;
//! * the Python CA is imported from a legacy directory and served;
//! * Rust-issued leaves are accepted by the node (`MeshTlsIdentity`), Rust
//!   feeds by `ozma_mesh::revocations` before, during and after a rotation
//!   overlap;
//! * the core's policies refuse CA, wrong-issuer, over-long, keyCertSign,
//!   foreign-AKI, SAN and extension violations and foreign feeds;
//! * `secrets.mac` reproduces Python's TURN credentials without the secret
//!   leaving the core.

mod support;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use ozma_capability::fault::Fault;
use ozma_controller_keystore::mesh_x509::feed::{canonical_body, check_payload, RevocationEntry};
use ozma_controller_keystore::mesh_x509::policy;
use ozma_controller_keystore::mesh_x509::x509::{self, pem_blocks, Cert, Extension, TbsFields};
use ozma_mesh::revocations::RevocationFeed;
use ozma_mesh::MeshTlsIdentity;
use serde_json::{json, Value};
use support::*;

#[test]
fn python_leaf_and_feeds_verify_in_rust() {
    let c = fixture();
    let i = &c["interop"];
    let ca = Cert::from_pem(i["ca_pem"].as_str().unwrap()).unwrap();
    let ca2 = Cert::from_pem(i["ca2_pem"].as_str().unwrap()).unwrap();
    let leaf = Cert::from_pem(i["leaf"]["certificate_pem"].as_str().unwrap()).unwrap();
    assert!(leaf.signed_by(&ca.spki));
    assert!(!leaf.signed_by(&ca2.spki));
    assert_eq!(leaf.fingerprint(), i["leaf"]["fingerprint"].as_str().unwrap());
    assert_eq!(x509::serial_hex(&leaf.serial), i["leaf"]["serial"].as_str().unwrap());
    assert_eq!(leaf.is_ca, Some(false));
    // The CSR Python signed passes the port's CSR checks for its node.
    let req = ozma_controller_keystore::mesh_x509::csr::load_csr(i["leaf"]["csr_pem"].as_str().unwrap()).unwrap();
    ozma_controller_keystore::mesh_x509::csr::verify_csr_node(&req, "interop-node").unwrap();
    // The core would have signed Python's own TBS (both policy layers).
    policy::check_leaf_tbs(&leaf.tbs, &ca, leaf.not_before + 300).expect("Python's mesh_ca.sign_csr TBS passes the core policy");
    // ... and the port builds the same extensions from the same CSR.
    let ours = x509::mesh_leaf_tbs(&req, &ca, &leaf.serial, leaf.not_before, leaf.not_after);
    assert_eq!(ours, leaf.tbs, "the port's TBS for Python's CSR, serial and validity is Python's TBS, byte for byte");

    let single = serde_json::to_vec(&i["feed_single"]).unwrap();
    let feed = RevocationFeed::verify(&single, &ca.der).expect("node verifier accepts the Python feed");
    assert_eq!(feed.revoked.len(), 2);
    assert!(RevocationFeed::verify(&single, &ca2.der).is_err());
    let dual = serde_json::to_vec(&i["feed_dual"]).unwrap();
    let set = RevocationFeed::verify_all(&dual, &[ca.der.clone(), ca2.der.clone()]).expect("dual-signed feed");
    assert_eq!(set.key_ids().len(), 2);
    assert!(RevocationFeed::verify(&dual, &ca.der).is_ok() && RevocationFeed::verify(&dual, &ca2.der).is_ok());

    // Our canonical body is Python's signed payload, byte for byte; the core's
    // feed rule accepts it; Python's signature verifies under the CA.
    for f in [&i["feed_single"], &i["feed_dual"]] {
        let entries: Vec<Value> = f.get("signatures").and_then(Value::as_array).cloned().unwrap_or_else(|| vec![f.clone()]);
        for e in entries {
            let payload = B64.decode(e["signed_payload"].as_str().unwrap()).unwrap();
            let body: Value = serde_json::from_slice(&payload).unwrap();
            let rev: Vec<RevocationEntry> = body["revoked"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| entry(r["fingerprint"].as_str().unwrap(), r["serial"].as_str().unwrap(), r["reason"].as_str().unwrap()))
                .collect();
            let issued = ozma_controller_keystore::mesh_x509::parse_timestamp(body["issued_at"].as_str().unwrap()).unwrap() as i64;
            let ours = canonical_body(body["issued_at"].as_str().unwrap(), body["expires_at"].as_str().unwrap(), body["key_id"].as_str().unwrap(), &rev).unwrap();
            assert_eq!(ours, payload);
            check_payload(&payload, body["key_id"].as_str().unwrap(), issued).expect("the core signs exactly Python's feed bodies");
            let signer = if e["key_id"] == ca.fingerprint() { &ca } else { &ca2 };
            assert!(signer.spki.verify(&payload, &B64.decode(e["signature"].as_str().unwrap()).unwrap()));
        }
    }
}

#[tokio::test]
async fn the_imported_python_ca_is_served_and_signs() {
    let f = fx(true);
    let c = fixture();
    let python = Cert::from_pem(c["mesh_ca"]["certificate_pem"].as_str().unwrap()).unwrap();
    let keys = call(&f.svc, "identity.public_keys", json!({})).await.unwrap();
    let x: Vec<&Value> = keys["keys"].as_array().unwrap().iter().filter(|k| k["purpose"] == "mesh-ca-x509").collect();
    assert_eq!(x.len(), 1);
    assert_eq!(x[0]["key_id"], python.fingerprint());
    assert_eq!(x[0]["algorithm"], "ecdsa-p256-sha256");
    assert_eq!(x[0]["current"], true);
    assert_eq!(B64.decode(x[0]["certificate_der_b64"].as_str().unwrap()).unwrap(), python.der);
    assert_eq!(B64.decode(x[0]["public_key_b64"].as_str().unwrap()).unwrap(), python.spki.der);
    let h = call(&f.svc, "secrets.open", json!({"key": "mesh-ca-x509", "operations": ["sign"]})).await.unwrap();
    assert_eq!((h["secret"].as_str(), h["algorithm"].as_str(), h["key_id"].as_str()), (Some("mesh-ca-x509"), Some("ecdsa-p256-sha256"), Some(python.fingerprint().as_str())));
    let (csr_pem, _) = csr("node-a", &["node-a"]);
    let (leaf, chain) = issue(&f.svc, &csr_pem, "node-a", 90).await.unwrap();
    assert!(leaf.signed_by(&python.spki), "signed by the Python CA's key, now in the store");
    assert_eq!(pem_blocks(&chain, "CERTIFICATE"), vec![python.der.clone()]);
    // The legacy directory is untouched (rollback).
    let legacy = f.ctl.join("mesh_ca");
    assert_eq!(std::fs::read_to_string(legacy.join("mesh-ca.cert.pem")).unwrap(), c["mesh_ca"]["certificate_pem"].as_str().unwrap());
    assert_eq!(std::fs::read_dir(&legacy).unwrap().count(), 2);
}

#[tokio::test]
async fn rust_leaf_is_accepted_by_the_node() {
    let f = fx(true);
    let node_dir = tempfile::tempdir().unwrap();
    // The node's own enrollment key and CSR (ozma-mesh, rcgen).
    let csr_pem = MeshTlsIdentity::prepare_csr(node_dir.path(), "node-q").unwrap();
    let (leaf, chain) = issue(&f.svc, &csr_pem, "node-q", 90).await.unwrap();
    let (identity, cas) = MeshTlsIdentity::commit_issued(node_dir.path(), "node-q", &leaf.pem(), &chain, None, None).expect("the node accepts the leaf the core signed");
    assert_eq!(identity.node_id(), Some("node-q"));
    assert_eq!(cas.len(), 1);
}

#[tokio::test]
async fn rust_feeds_are_accepted_by_the_node_across_rotation() {
    let f = fx(true);
    let revoked = [entry(&"ab".repeat(32), "ff", "lost")];
    let ca1 = CaView::load(&f.svc).await.unwrap().current;
    let feed = serde_json::to_vec(&feed_of(&f.svc, &revoked, 300).await).unwrap();
    let v = RevocationFeed::verify(&feed, &ca1.der).unwrap();
    assert_eq!(v.revoked.len(), 1);
    v.ensure_fresh(now_secs()).unwrap();

    // Rotation with an overlap: dual-signed, either CA verifies.
    let r = call(&f.svc, "identity.rotate_mesh_ca", json!({"overlap_seconds": 3600})).await.unwrap();
    assert_eq!(r["previous_key_id"], ca1.fingerprint());
    let view = CaView::load(&f.svc).await.unwrap();
    let ca2 = view.current.clone();
    assert_eq!(r["key_id"], ca2.fingerprint());
    assert_ne!(ca2.fingerprint(), ca1.fingerprint());
    assert_eq!(ca2.common_names, ["Ozma Mesh CA"]);
    assert_eq!(ca2.not_after - ca2.not_before, 3650 * 86_400 + 300, "10-year CA, notBefore now minus the skew");
    let (p, until, can_sign) = view.previous.as_ref().unwrap();
    assert_eq!((p.fingerprint(), *can_sign), (ca1.fingerprint(), true));
    assert!(until.unwrap() > (now_secs() + 3500) as f64);
    assert_eq!(pem_blocks(&view.chain_pem(), "CERTIFICATE").len(), 2, "the chain lists both during the overlap");
    let feed = feed_of(&f.svc, &revoked, 300).await;
    let bytes = serde_json::to_vec(&feed).unwrap();
    assert_eq!(RevocationFeed::verify_all(&bytes, &[ca1.der.clone(), ca2.der.clone()]).unwrap().key_ids().len(), 2);
    assert!(RevocationFeed::verify(&bytes, &ca1.der).is_ok());
    // New leaves come from the new CA only; the previous one may not issue.
    let (csr_pem, _) = csr("node-r", &["node-r"]);
    let (leaf, _) = issue(&f.svc, &csr_pem, "node-r", 30).await.unwrap();
    assert!(leaf.signed_by(&ca2.spki));
    let req = ozma_controller_keystore::mesh_x509::csr::load_csr(&csr_pem).unwrap();
    let t = now_secs();
    let old_tbs = x509::mesh_leaf_tbs(&req, &ca1, &x509::random_serial(), t - 300, t + 86_400);
    assert_eq!(sign_leaf_tbs(&f.svc, &ca1.fingerprint(), &old_tbs).await.unwrap_err().fault, Fault::Denied);

    // Overlap cleared: the previous key no longer signs.
    call(&f.svc, "identity.set_mesh_ca_overlap", json!({"overlap_seconds": 0})).await.unwrap();
    let view = CaView::load(&f.svc).await.unwrap();
    assert!(!view.previous.as_ref().unwrap().2, "can_sign false");
    let feed = feed_of(&f.svc, &revoked, 300).await;
    let bytes = serde_json::to_vec(&feed).unwrap();
    assert!(RevocationFeed::verify(&bytes, &ca1.der).is_err());
    assert!(RevocationFeed::verify(&bytes, &ca2.der).is_ok());
    assert!(feed.get("signatures").is_none());
    let i = rfc3339(now_secs());
    let body = canonical_body(&i, &rfc3339(now_secs() + 60), &ca1.fingerprint(), &revoked).unwrap();
    assert_eq!(sign_feed(&f.svc, &ca1.fingerprint(), &body).await.unwrap_err().fault, Fault::Denied);
    // Overlap can be set again, but the dropped key stays gone.
    call(&f.svc, "identity.set_mesh_ca_overlap", json!({"overlap_seconds": 600})).await.unwrap();
    let view = CaView::load(&f.svc).await.unwrap();
    assert!(view.overlap_active() && !view.previous.as_ref().unwrap().2);
}

fn ext_tbs(ca: &Cert, issuer: &[u8], subject_cn: &str, nb: i64, na: i64, extensions: Vec<Extension>) -> Vec<u8> {
    let (key, _) = x509::EcKey::generate();
    let subject = x509::name(&[(x509::OID_CN, subject_cn)]);
    let _ = ca;
    x509::tbs(&TbsFields { serial: &x509::random_serial(), issuer_der: issuer, not_before: nb, not_after: na, subject_der: &subject, spki_der: &key.spki().der, extensions })
}

const BC: &[u64] = &[2, 5, 29, 19];
const KU: &[u64] = &[2, 5, 29, 15];
const EKU: &[u64] = &[2, 5, 29, 37];
const SKI: &[u64] = &[2, 5, 29, 14];
const AKI: &[u64] = &[2, 5, 29, 35];
const SAN: &[u64] = &[2, 5, 29, 17];
const NAME_CONSTRAINTS: &[u64] = &[2, 5, 29, 30];

fn leaf_exts(ca: &Cert, ku: &[usize], sans: &[&str]) -> Vec<Extension> {
    let (k, _) = x509::EcKey::generate();
    vec![
        (BC, true, x509::basic_constraints(false, None)),
        (KU, true, x509::key_usage(ku)),
        (EKU, false, x509::extended_key_usage(true, true)),
        (SKI, false, x509::subject_key_identifier(&k.spki())),
        (AKI, false, x509::authority_key_identifier(&ca.spki)),
        (SAN, false, x509::san_dns(sans)),
    ]
}

#[tokio::test]
async fn the_core_policy_refuses_what_is_not_a_node_leaf() {
    let f = fx(true);
    let ca = CaView::load(&f.svc).await.unwrap().current;
    let kid = ca.fingerprint();
    let t = now_secs();
    let denied = |r: Result<Vec<u8>, ozma_capability::fault::FaultError>, what: &str| {
        let e = r.expect_err(what);
        assert_eq!(e.fault, Fault::Denied, "{what}: {e}");
        e.detail
    };
    // A CA certificate (the port's test).
    let (key, _) = x509::EcKey::generate();
    let ca_tbs = x509::mesh_ca_tbs(&key.spki(), &x509::random_serial(), t, t + 86_400);
    let d = denied(sign_leaf_tbs(&f.svc, &kid, &ca_tbs).await, "CA:true");
    assert!(d.contains("keyCertSign"), "CA:true: {d}");
    // CA:true without the CA key usages is refused by the basicConstraints rule.
    let mut ca_bc = leaf_exts(&ca, &[0], &["node-z"]);
    ca_bc[0] = (BC, true, x509::basic_constraints(true, None));
    let d = denied(sign_leaf_tbs(&f.svc, &kid, &ext_tbs(&ca, &ca.subject_der, "node-z", t, t + 86_400, ca_bc)).await, "BC CA:true");
    assert!(d.contains("CA:false"), "{d}");
    let mut non_critical = leaf_exts(&ca, &[0], &["node-z"]);
    non_critical[0].1 = false;
    denied(sign_leaf_tbs(&f.svc, &kid, &ext_tbs(&ca, &ca.subject_der, "node-z", t, t + 86_400, non_critical)).await, "BC not critical");
    let (csr_pem, _) = csr("node-z", &["node-z"]);
    let req = ozma_controller_keystore::mesh_x509::csr::load_csr(&csr_pem).unwrap();
    // Over-long validity (the port's test) and the 366-day limit.
    let d = denied(sign_leaf_tbs(&f.svc, &kid, &x509::mesh_leaf_tbs(&req, &ca, &x509::random_serial(), t, t + 400 * 86_400)).await, "400 days");
    assert!(d.contains("validity"), "400 days: {d}");
    sign_leaf_tbs(&f.svc, &kid, &x509::mesh_leaf_tbs(&req, &ca, &x509::random_serial(), t, t + 366 * 86_400)).await.expect("366 days");
    // notBefore older than now minus the skew, or in the future.
    let d = denied(sign_leaf_tbs(&f.svc, &kid, &x509::mesh_leaf_tbs(&req, &ca, &x509::random_serial(), t - 3600, t + 86_400)).await, "backdated");
    assert!(d.contains("earlier than now"), "backdated: {d}");
    let d = denied(sign_leaf_tbs(&f.svc, &kid, &x509::mesh_leaf_tbs(&req, &ca, &x509::random_serial(), t + 3600, t + 86_400)).await, "future");
    assert!(d.contains("in the future"), "future: {d}");
    // Wrong issuer name.
    let other = x509::name(&[(x509::OID_O, "Ozma"), (x509::OID_CN, "Another CA")]);
    let detail = denied(sign_leaf_tbs(&f.svc, &kid, &ext_tbs(&ca, &other, "node-z", t, t + 86_400, leaf_exts(&ca, &[0], &["node-z"]))).await, "issuer");
    assert!(detail.contains("issuer"), "{detail}");
    // Same subject, another CA's key identifier (ca2 has the legacy subject too).
    let ca2 = Cert::from_pem(fixture()["interop"]["ca2_pem"].as_str().unwrap()).unwrap();
    assert_eq!(ca2.subject_der, ca.subject_der);
    let d = denied(sign_leaf_tbs(&f.svc, &kid, &x509::mesh_leaf_tbs(&req, &ca2, &x509::random_serial(), t, t + 86_400)).await, "AKI");
    assert!(d.contains("authority key identifier"), "AKI: {d}");
    // keyCertSign or cRLSign on a CA:false leaf.
    for ku in [&[0usize, 5][..], &[0, 6]] {
        let detail = denied(sign_leaf_tbs(&f.svc, &kid, &ext_tbs(&ca, &ca.subject_der, "node-z", t, t + 86_400, leaf_exts(&ca, ku, &["node-z"]))).await, "keyCertSign");
        assert!(detail.contains("keyCertSign"), "{detail}");
    }
    // KeyUsage without digitalSignature, or none.
    let d = denied(sign_leaf_tbs(&f.svc, &kid, &ext_tbs(&ca, &ca.subject_der, "node-z", t, t + 86_400, leaf_exts(&ca, &[2], &["node-z"]))).await, "KU");
    assert!(d.contains("digitalSignature"), "KU: {d}");
    let mut no_ku = leaf_exts(&ca, &[0], &["node-z"]);
    no_ku.remove(1);
    let d = denied(sign_leaf_tbs(&f.svc, &kid, &ext_tbs(&ca, &ca.subject_der, "node-z", t, t + 86_400, no_ku)).await, "no KU");
    assert!(d.contains("no KeyUsage"), "no KU: {d}");
    // SANs: two names, a name that is not the CN, not a node ID, none.
    let d = denied(sign_leaf_tbs(&f.svc, &kid, &ext_tbs(&ca, &ca.subject_der, "node-z", t, t + 86_400, leaf_exts(&ca, &[0], &["node-z", "evil"]))).await, "two SANs");
    assert!(d.contains("exactly one DNS name"), "two SANs: {d}");
    let d = denied(sign_leaf_tbs(&f.svc, &kid, &ext_tbs(&ca, &ca.subject_der, "node-z", t, t + 86_400, leaf_exts(&ca, &[0], &["node-y"]))).await, "SAN != CN");
    assert!(d.contains("CN is not the SAN"), "SAN != CN: {d}");
    let d = denied(sign_leaf_tbs(&f.svc, &kid, &ext_tbs(&ca, &ca.subject_der, "*.mesh", t, t + 86_400, leaf_exts(&ca, &[0], &["*.mesh"]))).await, "wildcard");
    assert!(d.contains("not a mesh node ID"), "wildcard: {d}");
    let mut no_san = leaf_exts(&ca, &[0], &["node-z"]);
    no_san.pop();
    let d = denied(sign_leaf_tbs(&f.svc, &kid, &ext_tbs(&ca, &ca.subject_der, "node-z", t, t + 86_400, no_san)).await, "no SAN");
    assert!(d.contains("no SAN"), "no SAN: {d}");
    // An extension x509-parser knows but mesh_ca.sign_csr never writes, and a duplicate.
    let mut nc = leaf_exts(&ca, &[0], &["node-z"]);
    nc.push((NAME_CONSTRAINTS, true, yasna::construct_der(|w| w.write_sequence(|_| {}))));
    let d = denied(sign_leaf_tbs(&f.svc, &kid, &ext_tbs(&ca, &ca.subject_der, "node-z", t, t + 86_400, nc)).await, "name constraints");
    assert!(d.contains("not allowed"), "name constraints: {d}");
    let mut dup = leaf_exts(&ca, &[0], &["node-z"]);
    dup.push((EKU, false, x509::extended_key_usage(true, false)));
    assert!(sign_leaf_tbs(&f.svc, &kid, &ext_tbs(&ca, &ca.subject_der, "node-z", t, t + 86_400, dup)).await.is_err(), "duplicate");
    // The same builder with legal fields signs (the refusals are the fields).
    let ok = sign_leaf_tbs(&f.svc, &kid, &ext_tbs(&ca, &ca.subject_der, "node-z", t, t + 86_400, leaf_exts(&ca, &[0], &["node-z"]))).await.unwrap();
    assert!(!ok.is_empty());
    // Garbage and an unknown CA.
    assert_eq!(sign_leaf_tbs(&f.svc, &kid, b"not der").await.unwrap_err().fault, Fault::Denied);
    assert_eq!(sign_leaf_tbs(&f.svc, &"00".repeat(32), &ca_tbs).await.unwrap_err().fault, Fault::NotFound);

    // Feeds: another CA's body, a non-canonical body, a stale one.
    let body = canonical_body(&rfc3339(t), &rfc3339(t + 300), &"cd".repeat(32), &[]).unwrap();
    assert_eq!(sign_feed(&f.svc, &kid, &body).await.unwrap_err().fault, Fault::Denied);
    let body = canonical_body(&rfc3339(t), &rfc3339(t + 300), &kid, &[entry(&"ab".repeat(32), "1", "r")]).unwrap();
    sign_feed(&f.svc, &kid, &body).await.unwrap();
    let spaced = String::from_utf8(body.clone()).unwrap().replace("\":", "\": ");
    assert_eq!(sign_feed(&f.svc, &kid, spaced.as_bytes()).await.unwrap_err().fault, Fault::Denied);
    let stale = canonical_body("2020-01-01T00:00:00Z", "2020-01-01T00:05:00Z", &kid, &[]).unwrap();
    assert_eq!(sign_feed(&f.svc, &kid, &stale).await.unwrap_err().fault, Fault::Denied);
    // A certificate TBS is not a feed and a feed is not a TBS.
    assert_eq!(sign_feed(&f.svc, &kid, &ca_tbs).await.unwrap_err().fault, Fault::Denied);
    assert_eq!(sign_leaf_tbs(&f.svc, &kid, &body).await.unwrap_err().fault, Fault::Denied);
}

#[tokio::test]
async fn handle_rules_for_the_x509_ca() {
    let f = fx(true);
    let s = &f.svc;
    // Only mesh-connect may open it (C4's rule) or rotate it.
    for cap in ["msp-it", "grid"] {
        let e = call_as(s, cap, "secrets.open", json!({"key": "mesh-ca-x509", "operations": ["sign"]})).await.unwrap_err();
        assert_eq!(e.fault, Fault::Denied, "{cap}");
        let e = call_as(s, cap, "identity.rotate_mesh_ca", json!({"overlap_seconds": 60})).await.unwrap_err();
        assert_eq!(e.fault, Fault::Denied, "{cap}");
    }
    assert_eq!(call(s, "secrets.open", json!({"key": "mesh-ca-x509", "operations": ["seal"]})).await.unwrap_err().fault, Fault::Denied);
    let h = open_key(s, "mesh-ca-x509").await.unwrap();
    // The X.509 handle signs only the X.509 domains, and other handles cannot sign them.
    let e = call(s, "identity.sign", json!({"handle": h, "domain": "scoped", "label": "x", "payload_b64": B64.encode(b"p")})).await.unwrap_err();
    assert_eq!(e.fault, Fault::Denied);
    let e = call(s, "identity.sign", json!({"handle": h, "domain": "mesh-node-certificate-v1", "node_id": "n", "public_key_b64": B64.encode([1u8; 32]), "capabilities": [], "not_after": 1.0})).await.unwrap_err();
    assert_eq!(e.fault, Fault::Denied);
    let ca = CaView::load(s).await.unwrap().current;
    let body = canonical_body(&rfc3339(now_secs()), &rfc3339(now_secs() + 60), &ca.fingerprint(), &[]).unwrap();
    let id = call(s, "secrets.open", json!({"key": "controller-identity", "operations": ["sign"]})).await;
    if let Ok(id) = id {
        let e = call(s, "identity.sign", json!({"handle": id["handle"], "domain": "mesh-revocation-feed-v1", "key_id": ca.fingerprint(), "payload_b64": B64.encode(&body)})).await.unwrap_err();
        assert_eq!(e.fault, Fault::Denied);
    }
    // Unknown fields, another capability's handle, a closed handle.
    let e = call(s, "identity.sign", json!({"handle": h, "domain": "mesh-revocation-feed-v1", "key_id": ca.fingerprint(), "payload_b64": B64.encode(&body), "x": 1})).await.unwrap_err();
    assert_eq!(e.fault, Fault::InvalidRequest);
    let e = call_as(s, "msp-it", "identity.sign", json!({"handle": h, "domain": "mesh-revocation-feed-v1", "key_id": ca.fingerprint(), "payload_b64": B64.encode(&body)})).await.unwrap_err();
    assert_eq!(e.fault, Fault::NotFound);
    call(s, "secrets.close", json!({"handle": h})).await.unwrap();
    let e = call(s, "identity.sign", json!({"handle": h, "domain": "mesh-revocation-feed-v1", "key_id": ca.fingerprint(), "payload_b64": B64.encode(&body)})).await.unwrap_err();
    assert_eq!(e.fault, Fault::NotFound);
    // Overlap rules: no previous yet is a conflict; bounds.
    assert_eq!(call(s, "identity.set_mesh_ca_overlap", json!({"overlap_seconds": 60})).await.unwrap_err().fault, Fault::Conflict);
    for bad in [json!({"overlap_seconds": -1}), json!({"overlap_seconds": 365 * 86_400 + 1}), json!({"overlap_seconds": "1"}), json!({})] {
        assert_eq!(call(s, "identity.rotate_mesh_ca", bad.clone()).await.unwrap_err().fault, Fault::InvalidRequest, "{bad}");
    }
    // A rotation without overlap keeps the previous certificate listed, without its key.
    call(s, "identity.rotate_mesh_ca", json!({"overlap_seconds": 0})).await.unwrap();
    let v = CaView::load(s).await.unwrap();
    assert!(!v.overlap_active());
    let (p, _, can_sign) = v.previous.unwrap();
    assert_eq!((p.fingerprint(), can_sign), (ca.fingerprint(), false));
    // A store without the CA enabled lists none and refuses handles.
    let dir = tempfile::tempdir().unwrap();
    let paths = ozma_controller_keystore::at_rest::KeyPaths::for_controller(dir.path());
    let off = ozma_controller_keystore::KeystoreService::new(std::sync::Arc::new(ozma_controller_keystore::KeyStore::open(paths, Default::default()).unwrap()), f.leases.clone());
    let keys = call(&off, "identity.public_keys", json!({})).await.unwrap();
    assert!(keys["keys"].as_array().unwrap().iter().all(|k| k["purpose"] != "mesh-ca-x509"));
    assert_eq!(call(&off, "secrets.open", json!({"key": "mesh-ca-x509", "operations": ["sign"]})).await.unwrap_err().fault, Fault::Unavailable);
}

#[tokio::test]
async fn turn_credentials_through_secrets_mac() {
    let f = fx(false);
    let s = &f.svc;
    let aad = B64.encode("org.ozma.controller.mesh-connect/turn/secret_sealed");
    let h = call(s, "secrets.open", json!({"lease": "turn-secret", "operations": ["seal", "unseal", "mac"]})).await.unwrap();
    let c = fixture();
    for v in c["turn"]["vectors"].as_array().unwrap() {
        let secret = v["secret"].as_str().unwrap();
        let sealed = call(s, "secrets.seal", json!({"handle": h["handle"], "plaintext_b64": B64.encode(secret), "aad_b64": aad, "usage": "mac-key"})).await.unwrap();
        assert!(!sealed.to_string().contains(secret));
        let m = call(s, "secrets.mac", json!({"handle": h["handle"], "key": sealed["sealed"], "aad_b64": aad, "data_b64": B64.encode(v["username"].as_str().unwrap()), "algorithm": v["profile"]})).await.unwrap();
        assert_eq!(m["mac_b64"], v["credential"], "turn_credentials.credential_for vector {v}");
        // The sealed MAC key never opens, with this handle or a derive of the lease.
        let e = call(s, "secrets.unseal", json!({"handle": h["handle"], "sealed": sealed["sealed"], "aad_b64": aad})).await.unwrap_err();
        assert_eq!(e.fault, Fault::InvalidRequest);
        // Wrong AAD or algorithm.
        let e = call(s, "secrets.mac", json!({"handle": h["handle"], "key": sealed["sealed"], "data_b64": B64.encode("x"), "algorithm": v["profile"]})).await.unwrap_err();
        assert_eq!(e.fault, Fault::InvalidRequest);
        let e = call(s, "secrets.mac", json!({"handle": h["handle"], "key": sealed["sealed"], "aad_b64": aad, "data_b64": B64.encode("x"), "algorithm": "md5"})).await.unwrap_err();
        assert_eq!(e.fault, Fault::InvalidRequest);
    }
    // Data sealed normally is not a MAC key.
    let data = call(s, "secrets.seal", json!({"handle": h["handle"], "plaintext_b64": B64.encode("k"), "aad_b64": aad})).await.unwrap();
    let e = call(s, "secrets.mac", json!({"handle": h["handle"], "key": data["sealed"], "aad_b64": aad, "data_b64": B64.encode("x"), "algorithm": "hmac-sha1"})).await.unwrap_err();
    assert_eq!(e.fault, Fault::InvalidRequest);
    // Handle rules: the operation must be on the handle; reserved purposes; other capabilities.
    let sealed = call(s, "secrets.seal", json!({"handle": h["handle"], "plaintext_b64": B64.encode("Kp3x9QvT2mWz7LrB5nYc8HdJ4fGs6AeU"), "usage": "mac-key"})).await.unwrap();
    let so = call(s, "secrets.open", json!({"lease": "turn-secret", "operations": ["seal"]})).await.unwrap();
    let e = call(s, "secrets.mac", json!({"handle": so["handle"], "key": sealed["sealed"], "data_b64": B64.encode("x"), "algorithm": "hmac-sha1"})).await.unwrap_err();
    assert_eq!(e.fault, Fault::Denied);
    let e = call(s, "secrets.derive", json!({"lease": "turn-secret", "purpose": "core.mac:", "operations": ["unseal"]})).await.unwrap_err();
    assert_eq!(e.fault, Fault::Denied);
    let e = call_as(s, "msp-it", "secrets.mac", json!({"handle": h["handle"], "key": sealed["sealed"], "data_b64": B64.encode("x"), "algorithm": "hmac-sha1"})).await.unwrap_err();
    assert_eq!(e.fault, Fault::NotFound);
    let wg = call(s, "secrets.open", json!({"lease": "wg-keys", "operations": ["mac"]})).await.unwrap();
    let e = call(s, "secrets.mac", json!({"handle": wg["handle"], "key": sealed["sealed"], "data_b64": B64.encode("x"), "algorithm": "hmac-sha1"})).await.unwrap_err();
    assert_eq!(e.fault, Fault::InvalidRequest, "a MAC key is bound to its lease");
    assert_eq!(call(s, "secrets.seal", json!({"handle": h["handle"], "plaintext_b64": "", "usage": "mac-key"})).await.unwrap_err().fault, Fault::InvalidRequest);
}

#[tokio::test]
async fn no_x509_response_carries_the_ca_key() {
    let f = fx(true);
    let s = &f.svc;
    let mut text = String::new();
    let (csr_pem, _) = csr("node-k", &["node-k"]);
    issue(s, &csr_pem, "node-k", 10).await.unwrap();
    text.push_str(&feed_of(s, &[entry(&"ab".repeat(32), "1", "x")], 60).await.to_string());
    for (m, a) in [
        ("secrets.open", json!({"key": "mesh-ca-x509", "operations": ["sign"]})),
        ("identity.public_keys", json!({})),
        ("identity.rotate_mesh_ca", json!({"overlap_seconds": 600})),
        ("identity.set_mesh_ca_overlap", json!({"overlap_seconds": 60})),
        ("identity.public_keys", json!({})),
    ] {
        text.push_str(&call(s, m, a).await.unwrap().to_string());
    }
    let der = x509::pem_block(fixture()["mesh_ca"]["key_pem"].as_str().unwrap(), "PRIVATE KEY").unwrap();
    let scalar = p256_scalar(&der);
    for form in [hex(&scalar), B64.encode(&scalar), B64.encode(&der)] {
        assert!(!text.contains(&form));
    }
    for w in scalar.windows(8) {
        assert!(!text.contains(&hex(w)));
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}
