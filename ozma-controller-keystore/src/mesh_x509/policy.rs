// SPDX-License-Identifier: AGPL-3.0-only
//! The `mesh-x509-tbs-v1` signing policy: what the core checks in a
//! to-be-signed certificate before the mesh CA key signs it.
//!
//! Two layers, both required:
//!
//! 1. [`x509::leaf_tbs_policy`], the policy the mesh-connect port proposed
//!    and its mock core enforces, in the verbatim copy of the port's
//!    `x509.rs`: a v3 end-entity certificate, ecdsa-with-SHA256, issuer equal
//!    to this CA's subject, validity at most 366 days (plus 600 s), critical
//!    BasicConstraints CA:false, no keyCertSign or cRLSign, AKI equal to this
//!    CA's key identifier, no extension x509-parser does not know.
//! 2. [`core_rules`], what the core adds (proposed back to the port, see the
//!    README): notBefore no earlier than now minus `mesh_ca.CLOCK_SKEW`
//!    (plus [`SIGN_GRACE_SECONDS`] for the round trip) and no later than now
//!    plus the skew; a positive serial of at most 20 octets; only the six
//!    extensions `mesh_ca.sign_csr` writes (BasicConstraints, KeyUsage, EKU,
//!    SKI, AKI, SAN), each at most once; KeyUsage present with
//!    digitalSignature; EKU, when present, only serverAuth and clientAuth;
//!    and the SAN rule of the port's CSR check (`mesh_ca::verify_csr_node`):
//!    exactly one name, a DNS name that is a valid node ID
//!    (`validate_node_id`), equal to the subject's only CN.
//!
//! Every TBS the port builds with [`x509::mesh_leaf_tbs`] from a CSR it
//! accepted passes both layers (`tests/mesh_pki.rs`).

use x509_parser::prelude::*;

use super::csr::is_node_id;
use super::x509::{self, Cert};

/// `mesh_ca.CLOCK_SKEW`.
pub const CLOCK_SKEW_SECONDS: i64 = 300;
/// Time between the capability building a TBS and the core checking it.
pub const SIGN_GRACE_SECONDS: i64 = 120;
/// Largest TBS the core parses.
pub const MAX_TBS_BYTES: usize = 16 * 1024;

const OID_BASIC_CONSTRAINTS: &[u64] = &[2, 5, 29, 19];
const OID_KEY_USAGE: &[u64] = &[2, 5, 29, 15];
const OID_EKU: &[u64] = &[2, 5, 29, 37];
const OID_SKI: &[u64] = &[2, 5, 29, 14];
const OID_AKI: &[u64] = &[2, 5, 29, 35];
const OID_SAN: &[u64] = &[2, 5, 29, 17];
const ALLOWED: [&[u64]; 6] = [OID_BASIC_CONSTRAINTS, OID_KEY_USAGE, OID_EKU, OID_SKI, OID_AKI, OID_SAN];

fn is_oid(o: &x509_parser::der_parser::oid::Oid<'_>, want: &[u64]) -> bool {
    o.iter().is_some_and(|i| i.eq(want.iter().copied()))
}

/// Both layers; `Err` carries the reason (returned to the caller as `denied`).
pub fn check_leaf_tbs(tbs_der: &[u8], ca: &Cert, now: i64) -> Result<(), String> {
    if tbs_der.len() > MAX_TBS_BYTES {
        return Err("TBS exceeds the size limit".into());
    }
    x509::leaf_tbs_policy(tbs_der, ca)?;
    core_rules(tbs_der, now)
}

/// The core's additions to the port's policy (module documentation).
pub fn core_rules(tbs_der: &[u8], now: i64) -> Result<(), String> {
    let (_, t) = TbsCertificate::from_der(tbs_der).map_err(|_| "TBS does not parse".to_string())?;
    let nb = t.validity.not_before.timestamp();
    if nb < now - CLOCK_SKEW_SECONDS - SIGN_GRACE_SECONDS {
        return Err("TBS notBefore is earlier than now minus the clock skew".into());
    }
    if nb > now + CLOCK_SKEW_SECONDS {
        return Err("TBS notBefore is in the future".into());
    }
    let serial = t.raw_serial();
    if serial.is_empty() || serial.len() > 21 || serial[0] & 0x80 != 0 || serial.iter().all(|b| *b == 0) || (serial.len() == 21 && serial[0] != 0) {
        return Err("TBS serial must be a positive integer of at most 20 octets".into());
    }
    let mut seen: Vec<&[u64]> = Vec::new();
    let mut key_usage = false;
    let mut san_name: Option<String> = None;
    for ext in t.extensions() {
        let Some(known) = ALLOWED.iter().find(|o| is_oid(&ext.oid, o)) else {
            return Err(format!("TBS extension {} is not allowed", ext.oid));
        };
        if seen.contains(known) {
            return Err(format!("TBS extension {} appears twice", ext.oid));
        }
        seen.push(known);
        match ext.parsed_extension() {
            ParsedExtension::KeyUsage(ku) => {
                if !ku.digital_signature() {
                    return Err("TBS KeyUsage lacks digitalSignature".into());
                }
                key_usage = true;
            }
            ParsedExtension::ExtendedKeyUsage(eku) => {
                if eku.any || !eku.other.is_empty() || eku.code_signing || eku.email_protection || eku.time_stamping || eku.ocsp_signing {
                    return Err("TBS EKU allows more than serverAuth and clientAuth".into());
                }
            }
            ParsedExtension::SubjectAlternativeName(san) => {
                let [GeneralName::DNSName(name)] = san.general_names.as_slice() else {
                    return Err("TBS SAN must be exactly one DNS name".into());
                };
                san_name = Some(name.to_string());
            }
            _ => {}
        }
    }
    if !key_usage {
        return Err("TBS has no KeyUsage".into());
    }
    let Some(name) = san_name else {
        return Err("TBS has no SAN".into());
    };
    if !is_node_id(&name) {
        return Err("TBS SAN is not a mesh node ID".into());
    }
    let cns: Vec<&str> = t.subject.iter_common_name().filter_map(|a| a.as_str().ok()).collect();
    if cns != [name.as_str()] || t.subject.iter_common_name().count() != 1 {
        return Err("TBS subject CN is not the SAN node ID".into());
    }
    Ok(())
}
