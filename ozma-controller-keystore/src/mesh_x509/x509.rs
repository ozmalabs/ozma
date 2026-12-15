// SPDX-License-Identifier: AGPL-3.0-only
//! X.509 for the mesh PKI with the bytes `cryptography` produces in the
//! legacy modules (`mesh_ca.py`, `mobile_enrollment.py`).
//!
//! * Parsing and verification: CSRs, certificates, ECDSA P-256/SHA-256
//!   signatures (x509-parser and ring, as `ozma-mesh` uses them).
//! * Writing: the to-be-signed certificates (`TBSCertificate`) of a mesh
//!   node leaf, a mobile client certificate and the two CA certificates,
//!   with the extension set and order of the legacy `CertificateBuilder`
//!   calls. [`assemble`] wraps a TBS and a DER signature into a certificate.
//!
//! The mesh CA key never signs here: the core signs a node leaf's TBS under
//! the `mesh-x509-tbs-v1` domain (README, *Needs from the core*). Only the
//! mobile client CA key, a secret lease of this capability, signs locally
//! ([`EcKey`]).

use num_bigint::BigUint;
use ring::signature::{self, EcdsaKeyPair, KeyPair, UnparsedPublicKey};
use x509_parser::prelude::*;
use yasna::models::{ObjectIdentifier, UTCTime, GeneralizedTime};
use yasna::{DERWriter, Tag};

use crate::util::{random_bytes, sha256, sha256_hex, utc_parts, B64};
use base64::Engine;

pub const OID_EC_PUBLIC_KEY: &[u64] = &[1, 2, 840, 10045, 2, 1];
pub const OID_P256: &[u64] = &[1, 2, 840, 10045, 3, 1, 7];
pub const OID_ECDSA_SHA256: &[u64] = &[1, 2, 840, 10045, 4, 3, 2];
pub const OID_CN: &[u64] = &[2, 5, 4, 3];
pub const OID_O: &[u64] = &[2, 5, 4, 10];
const OID_BASIC_CONSTRAINTS: &[u64] = &[2, 5, 29, 19];
const OID_KEY_USAGE: &[u64] = &[2, 5, 29, 15];
const OID_EKU: &[u64] = &[2, 5, 29, 37];
const OID_SKI: &[u64] = &[2, 5, 29, 14];
const OID_AKI: &[u64] = &[2, 5, 29, 35];
const OID_SAN: &[u64] = &[2, 5, 29, 17];
const OID_SERVER_AUTH: &[u64] = &[1, 3, 6, 1, 5, 5, 7, 3, 1];
const OID_CLIENT_AUTH: &[u64] = &[1, 3, 6, 1, 5, 5, 7, 3, 2];

pub const MESH_CA_COMMON_NAME: &str = "Ozma Mesh CA";
pub const MESH_CA_ORGANISATION: &str = "Ozma";
pub const MOBILE_CA_COMMON_NAME: &str = "Ozma Mobile Client CA";

/// PEM armour as `cryptography` writes it (64-column base64).
pub fn pem(label: &str, der: &[u8]) -> String {
    let b = B64.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for chunk in b.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

/// The DER of every `label` PEM block in `text`, in order.
pub fn pem_blocks(text: &str, label: &str) -> Vec<Vec<u8>> {
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find(&begin) {
        let after = &rest[i + begin.len()..];
        let Some(j) = after.find(&end) else { break };
        let body: String = after[..j].chars().filter(|c| !c.is_whitespace()).collect();
        if let Ok(der) = B64.decode(body) {
            out.push(der);
        } else {
            out.push(Vec::new());
        }
        rest = &after[j + end.len()..];
    }
    out
}

/// The first `label` PEM block of `text` (`None`: none, or bad base64).
pub fn pem_block(text: &str, label: &str) -> Option<Vec<u8>> {
    pem_blocks(text, label).into_iter().next().filter(|d| !d.is_empty())
}

/// Lowercase hex SHA-256 of a DER certificate (`mesh_ca._fingerprint`).
pub fn fingerprint(der: &[u8]) -> String {
    sha256_hex(der)
}

/// `x509.random_serial_number()`: a positive integer below 2^159.
pub fn random_serial() -> Vec<u8> {
    let mut b = random_bytes(20);
    b[0] &= 0x7f;
    if b.iter().all(|x| *x == 0) {
        b[19] = 1;
    }
    let first = b.iter().position(|x| *x != 0).unwrap_or(19);
    b[first..].to_vec()
}

/// `format(serial, "x")` of a big-endian unsigned serial.
pub fn serial_hex(serial: &[u8]) -> String {
    let n = BigUint::from_bytes_be(serial);
    n.to_str_radix(16)
}

// ------------------------------------------------------------------ parsing

/// A parsed P-256 public key (SubjectPublicKeyInfo).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spki {
    /// DER SubjectPublicKeyInfo.
    pub der: Vec<u8>,
    /// The uncompressed EC point.
    pub point: Vec<u8>,
    /// Whether the key is EC P-256.
    pub p256: bool,
}

impl Spki {
    pub fn parse(der: &[u8]) -> Option<Spki> {
        let (rest, spki) = SubjectPublicKeyInfo::from_der(der).ok()?;
        if !rest.is_empty() {
            return None;
        }
        Some(Self::from_parsed(&spki))
    }

    fn from_parsed(spki: &SubjectPublicKeyInfo<'_>) -> Spki {
        let ec = spki.algorithm.algorithm.iter().is_some_and(|i| i.eq(OID_EC_PUBLIC_KEY.iter().copied()));
        let p256 = ec
            && spki
                .algorithm
                .parameters
                .as_ref()
                .and_then(|p| p.as_oid().ok())
                .is_some_and(|o| o.iter().is_some_and(|i| i.eq(OID_P256.iter().copied())));
        Spki { der: spki.raw.to_vec(), point: spki.subject_public_key.data.to_vec(), p256 }
    }

    /// SPKI SHA-256 (`mesh_ca._public_key_fingerprint`, mobile `_spki_sha256`).
    pub fn sha256_hex(&self) -> String {
        sha256_hex(&self.der)
    }

    pub fn pem(&self) -> String {
        pem("PUBLIC KEY", &self.der)
    }

    /// Verify an ECDSA P-256/SHA-256 (ASN.1 DER) signature.
    pub fn verify(&self, message: &[u8], signature_der: &[u8]) -> bool {
        self.p256 && UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_ASN1, &self.point).verify(message, signature_der).is_ok()
    }
}

/// What a CSR says, after its self-signature verified.
#[derive(Debug, Clone)]
pub struct Csr {
    pub subject_der: Vec<u8>,
    pub common_names: Vec<String>,
    pub spki: Spki,
    /// `None`: no SAN extension. Otherwise (DNS names, total name count, the
    /// extension's DER value for copying into the certificate).
    pub san: Option<(Vec<String>, usize, Vec<u8>)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CsrError {
    Malformed,
    SignatureInvalid,
}

/// Parse a DER PKCS#10 CSR and verify its signature.
pub fn parse_csr(der: &[u8]) -> Result<Csr, CsrError> {
    let (rest, csr) = X509CertificationRequest::from_der(der).map_err(|_| CsrError::Malformed)?;
    if !rest.is_empty() {
        return Err(CsrError::Malformed);
    }
    if csr.verify_signature().is_err() {
        return Err(CsrError::SignatureInvalid);
    }
    let info = &csr.certification_request_info;
    let common_names = info.subject.iter_common_name().filter_map(|a| a.as_str().ok().map(str::to_string)).collect();
    let mut san = None;
    for attr in info.iter_attributes() {
        if let ParsedCriAttribute::ExtensionRequest(req) = attr.parsed_attribute() {
            for ext in &req.extensions {
                if let ParsedExtension::SubjectAlternativeName(s) = ext.parsed_extension() {
                    let dns: Vec<String> = s
                        .general_names
                        .iter()
                        .filter_map(|n| match n {
                            GeneralName::DNSName(d) => Some(d.to_string()),
                            _ => None,
                        })
                        .collect();
                    san = Some((dns, s.general_names.len(), ext.value.to_vec()));
                }
            }
        }
    }
    Ok(Csr { subject_der: info.subject.as_raw().to_vec(), common_names, spki: Spki::from_parsed(&info.subject_pki), san })
}

/// A parsed certificate with the fields the managers read.
#[derive(Debug, Clone)]
pub struct Cert {
    pub der: Vec<u8>,
    pub tbs: Vec<u8>,
    pub signature: Vec<u8>,
    pub subject_der: Vec<u8>,
    pub issuer_der: Vec<u8>,
    pub common_names: Vec<String>,
    pub serial: Vec<u8>,
    pub not_before: i64,
    pub not_after: i64,
    pub spki: Spki,
    pub is_ca: Option<bool>,
    pub ecdsa_sha256: bool,
    pub ski: Option<Vec<u8>>,
}

impl Cert {
    pub fn parse(der: &[u8]) -> Option<Cert> {
        let (rest, c) = X509Certificate::from_der(der).ok()?;
        if !rest.is_empty() {
            return None;
        }
        let tbs = &c.tbs_certificate;
        let mut is_ca = None;
        let mut ski = None;
        for ext in tbs.extensions() {
            match ext.parsed_extension() {
                ParsedExtension::BasicConstraints(bc) => is_ca = Some(bc.ca),
                ParsedExtension::SubjectKeyIdentifier(k) => ski = Some(k.0.to_vec()),
                _ => {}
            }
        }
        let serial = {
            let s = tbs.raw_serial();
            let first = s.iter().position(|x| *x != 0).unwrap_or(s.len().saturating_sub(1));
            s[first.min(s.len())..].to_vec()
        };
        Some(Cert {
            der: der.to_vec(),
            tbs: tbs.as_ref().to_vec(),
            signature: c.signature_value.data.to_vec(),
            subject_der: tbs.subject.as_raw().to_vec(),
            issuer_der: tbs.issuer.as_raw().to_vec(),
            common_names: tbs.subject.iter_common_name().filter_map(|a| a.as_str().ok().map(str::to_string)).collect(),
            serial,
            not_before: tbs.validity.not_before.timestamp(),
            not_after: tbs.validity.not_after.timestamp(),
            spki: Spki::from_parsed(&tbs.subject_pki),
            is_ca,
            ecdsa_sha256: c.signature_algorithm.algorithm.iter().is_some_and(|i| i.eq(OID_ECDSA_SHA256.iter().copied())),
            ski,
        })
    }

    pub fn from_pem(text: &str) -> Option<Cert> {
        Cert::parse(&pem_block(text, "CERTIFICATE")?)
    }

    pub fn pem(&self) -> String {
        pem("CERTIFICATE", &self.der)
    }

    pub fn fingerprint(&self) -> String {
        fingerprint(&self.der)
    }

    /// Whether `issuer` signed this certificate (ECDSA P-256/SHA-256).
    pub fn signed_by(&self, issuer: &Spki) -> bool {
        self.ecdsa_sha256 && issuer.verify(&self.tbs, &self.signature)
    }
}

// ------------------------------------------------------------------ writing

fn oid(parts: &[u64]) -> ObjectIdentifier {
    ObjectIdentifier::from_slice(parts)
}

fn write_time(w: DERWriter<'_>, secs: i64) {
    let (y, ..) = utc_parts(secs);
    let dt = time_of(secs);
    if (1950..2050).contains(&y) {
        w.write_utctime(&UTCTime::from_datetime(dt));
    } else {
        w.write_generalized_time(&GeneralizedTime::from_datetime(dt));
    }
}

fn time_of(secs: i64) -> ::time::OffsetDateTime {
    ::time::OffsetDateTime::from_unix_timestamp(secs).unwrap_or(::time::OffsetDateTime::UNIX_EPOCH)
}

/// A distinguished name of `(oid, UTF8String value)` RDNs.
pub fn name(rdns: &[(&[u64], &str)]) -> Vec<u8> {
    yasna::construct_der(|w| {
        w.write_sequence(|w| {
            for (o, v) in rdns {
                w.next().write_set(|w| {
                    w.next().write_sequence(|w| {
                        w.next().write_oid(&oid(o));
                        w.next().write_utf8_string(v);
                    })
                })
            }
        })
    })
}

/// One extension: `(oid, critical, DER value)`.
pub type Extension = (&'static [u64], bool, Vec<u8>);

pub fn basic_constraints(ca: bool, path_len: Option<u32>) -> Vec<u8> {
    yasna::construct_der(|w| {
        w.write_sequence(|w| {
            if ca {
                w.next().write_bool(true);
                if let Some(p) = path_len {
                    w.next().write_u32(p);
                }
            }
        })
    })
}

/// KeyUsage bits (bit 0 = digitalSignature, 5 = keyCertSign, 6 = cRLSign).
pub fn key_usage(bits: &[usize]) -> Vec<u8> {
    let max = bits.iter().copied().max().unwrap_or(0);
    let len = max + 1;
    let bytes = len.div_ceil(8);
    let mut v = vec![0u8; bytes];
    for b in bits {
        v[b / 8] |= 0x80 >> (b % 8);
    }
    yasna::construct_der(|w| w.write_bitvec_bytes(&v, len))
}

pub fn extended_key_usage(server: bool, client: bool) -> Vec<u8> {
    yasna::construct_der(|w| {
        w.write_sequence(|w| {
            if server {
                w.next().write_oid(&oid(OID_SERVER_AUTH));
            }
            if client {
                w.next().write_oid(&oid(OID_CLIENT_AUTH));
            }
        })
    })
}

/// `SubjectKeyIdentifier.from_public_key`: SHA-1 of the public key bits.
pub fn key_identifier(spki: &Spki) -> Vec<u8> {
    use sha1::Digest;
    sha1::Sha1::digest(&spki.point).to_vec()
}

pub fn subject_key_identifier(spki: &Spki) -> Vec<u8> {
    yasna::construct_der(|w| w.write_bytes(&key_identifier(spki)))
}

pub fn authority_key_identifier(issuer: &Spki) -> Vec<u8> {
    let id = key_identifier(issuer);
    yasna::construct_der(|w| w.write_sequence(|w| w.next().write_tagged_implicit(Tag::context(0), |w| w.write_bytes(&id))))
}

pub fn san_dns(names: &[&str]) -> Vec<u8> {
    yasna::construct_der(|w| {
        w.write_sequence(|w| {
            for n in names {
                w.next().write_tagged_implicit(Tag::context(2), |w| w.write_ia5_string(n));
            }
        })
    })
}

/// What goes into a TBSCertificate.
pub struct TbsFields<'a> {
    pub serial: &'a [u8],
    pub issuer_der: &'a [u8],
    pub not_before: i64,
    pub not_after: i64,
    pub subject_der: &'a [u8],
    pub spki_der: &'a [u8],
    pub extensions: Vec<Extension>,
}

fn write_alg(w: DERWriter<'_>) {
    w.write_sequence(|w| w.next().write_oid(&oid(OID_ECDSA_SHA256)));
}

/// DER TBSCertificate (v3, ecdsa-with-SHA256).
pub fn tbs(f: &TbsFields<'_>) -> Vec<u8> {
    yasna::construct_der(|w| {
        w.write_sequence(|w| {
            w.next().write_tagged(Tag::context(0), |w| w.write_u8(2));
            w.next().write_biguint(&BigUint::from_bytes_be(f.serial));
            write_alg(w.next());
            w.next().write_der(f.issuer_der);
            w.next().write_sequence(|w| {
                write_time(w.next(), f.not_before);
                write_time(w.next(), f.not_after);
            });
            w.next().write_der(f.subject_der);
            w.next().write_der(f.spki_der);
            if !f.extensions.is_empty() {
                w.next().write_tagged(Tag::context(3), |w| {
                    w.write_sequence(|w| {
                        for (o, critical, value) in &f.extensions {
                            w.next().write_sequence(|w| {
                                w.next().write_oid(&oid(o));
                                if *critical {
                                    w.next().write_bool(true);
                                }
                                w.next().write_bytes(value);
                            })
                        }
                    })
                })
            }
        })
    })
}

/// Certificate = TBS + algorithm + signature.
pub fn assemble(tbs: &[u8], signature_der: &[u8]) -> Vec<u8> {
    yasna::construct_der(|w| {
        w.write_sequence(|w| {
            w.next().write_der(tbs);
            write_alg(w.next());
            w.next().write_bitvec_bytes(signature_der, signature_der.len() * 8);
        })
    })
}

/// `MeshCaIssuer.sign_csr`'s TBS: the CSR's subject and key, the CA as
/// issuer, BasicConstraints(ca=False) critical, KeyUsage(digitalSignature)
/// critical, EKU server+client, SKI, AKI and the CSR's SAN copied.
pub fn mesh_leaf_tbs(csr: &Csr, ca: &Cert, serial: &[u8], not_before: i64, not_after: i64) -> Vec<u8> {
    let mut extensions: Vec<Extension> = vec![
        (OID_BASIC_CONSTRAINTS, true, basic_constraints(false, None)),
        (OID_KEY_USAGE, true, key_usage(&[0])),
        (OID_EKU, false, extended_key_usage(true, true)),
        (OID_SKI, false, subject_key_identifier(&csr.spki)),
        (OID_AKI, false, authority_key_identifier(&ca.spki)),
    ];
    if let Some((_, _, value)) = &csr.san {
        extensions.push((OID_SAN, false, value.clone()));
    }
    tbs(&TbsFields {
        serial,
        issuer_der: &ca.subject_der,
        not_before,
        not_after,
        subject_der: &csr.subject_der,
        spki_der: &csr.spki.der,
        extensions,
    })
}

/// `mesh_ca._generate_ca_pair`'s TBS (used by the mock core and tests; the
/// real mesh CA is created by the core).
pub fn mesh_ca_tbs(spki: &Spki, serial: &[u8], not_before: i64, not_after: i64) -> Vec<u8> {
    let subject = name(&[(OID_O, MESH_CA_ORGANISATION), (OID_CN, MESH_CA_COMMON_NAME)]);
    tbs(&TbsFields {
        serial,
        issuer_der: &subject,
        not_before,
        not_after,
        subject_der: &subject,
        spki_der: &spki.der,
        extensions: vec![
            (OID_BASIC_CONSTRAINTS, true, basic_constraints(true, None)),
            (OID_KEY_USAGE, true, key_usage(&[0, 5, 6])),
            (OID_SKI, false, subject_key_identifier(spki)),
            (OID_AKI, false, authority_key_identifier(spki)),
        ],
    })
}

/// `MobileClientCA._generate`'s TBS.
pub fn mobile_ca_tbs(spki: &Spki, serial: &[u8], not_before: i64, not_after: i64) -> Vec<u8> {
    let subject = name(&[(OID_CN, MOBILE_CA_COMMON_NAME)]);
    tbs(&TbsFields {
        serial,
        issuer_der: &subject,
        not_before,
        not_after,
        subject_der: &subject,
        spki_der: &spki.der,
        extensions: vec![
            (OID_BASIC_CONSTRAINTS, true, basic_constraints(true, Some(0))),
            (OID_KEY_USAGE, true, key_usage(&[5, 6])),
        ],
    })
}

/// `MobileClientCA.issue_client_cert`'s TBS: `CN=<user_id>:<device_id>`.
pub fn mobile_client_tbs(ca: &Cert, spki: &Spki, cn: &str, serial: &[u8], not_before: i64, not_after: i64) -> Vec<u8> {
    let subject = name(&[(OID_CN, cn)]);
    tbs(&TbsFields {
        serial,
        issuer_der: &ca.subject_der,
        not_before,
        not_after,
        subject_der: &subject,
        spki_der: &spki.der,
        extensions: vec![
            (OID_BASIC_CONSTRAINTS, true, basic_constraints(false, None)),
            (OID_KEY_USAGE, true, key_usage(&[0])),
            (OID_EKU, false, extended_key_usage(false, true)),
        ],
    })
}

/// Policy the core applies before signing a TBS with the mesh CA key
/// (`mesh-x509-tbs-v1`): a v3 end-entity certificate issued by this CA,
/// ecdsa-with-SHA256, BasicConstraints CA:false critical, no keyCertSign or
/// cRLSign, at most 366 days valid, AKI equal to the CA's key identifier.
/// The mock core enforces it; it is the proposal for the real one.
pub fn leaf_tbs_policy(tbs_der: &[u8], ca: &Cert) -> Result<(), String> {
    let (rest, t) = TbsCertificate::from_der(tbs_der).map_err(|_| "TBS does not parse".to_string())?;
    if !rest.is_empty() {
        return Err("trailing bytes after the TBS".into());
    }
    if t.version != X509Version::V3 {
        return Err("TBS is not v3".into());
    }
    if !t.signature.algorithm.iter().is_some_and(|i| i.eq(OID_ECDSA_SHA256.iter().copied())) {
        return Err("TBS signature algorithm is not ecdsa-with-SHA256".into());
    }
    if t.issuer.as_raw() != ca.subject_der.as_slice() {
        return Err("TBS issuer is not this CA".into());
    }
    let (nb, na) = (t.validity.not_before.timestamp(), t.validity.not_after.timestamp());
    if na <= nb || na - nb > 366 * 86_400 + 600 {
        return Err("TBS validity exceeds the leaf limit".into());
    }
    let mut bc_ok = false;
    let mut aki_ok = false;
    for ext in t.extensions() {
        match ext.parsed_extension() {
            ParsedExtension::BasicConstraints(bc) => bc_ok = !bc.ca && ext.critical,
            ParsedExtension::KeyUsage(ku) => {
                if ku.key_cert_sign() || ku.crl_sign() {
                    return Err("TBS asks for keyCertSign or cRLSign".into());
                }
            }
            ParsedExtension::AuthorityKeyIdentifier(a) => {
                aki_ok = a.key_identifier.as_ref().map(|k| k.0) == Some(key_identifier(&ca.spki).as_slice());
            }
            ParsedExtension::UnsupportedExtension { .. } | ParsedExtension::ParseError { .. } => {
                return Err("TBS carries an extension the policy does not know".into());
            }
            _ => {}
        }
    }
    if !bc_ok {
        return Err("TBS must be CA:false (critical)".into());
    }
    if !aki_ok {
        return Err("TBS authority key identifier is not this CA's".into());
    }
    Ok(())
}

// ------------------------------------------------------------------ local EC key

/// A P-256 key held by this capability (the mobile client CA, opened from
/// its secret lease). PKCS#8 as `cryptography` writes it.
pub struct EcKey {
    pair: EcdsaKeyPair,
}

impl EcKey {
    pub fn from_pkcs8(der: &[u8]) -> Option<EcKey> {
        let rng = ring::rand::SystemRandom::new();
        EcdsaKeyPair::from_pkcs8(&signature::ECDSA_P256_SHA256_ASN1_SIGNING, der, &rng).ok().map(|pair| EcKey { pair })
    }

    /// A fresh key: (key, PKCS#8 DER).
    pub fn generate() -> (EcKey, Vec<u8>) {
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&signature::ECDSA_P256_SHA256_ASN1_SIGNING, &rng).expect("P-256 key generation");
        let der = pkcs8.as_ref().to_vec();
        (EcKey::from_pkcs8(&der).expect("generated PKCS#8"), der)
    }

    pub fn sign(&self, message: &[u8]) -> Vec<u8> {
        let rng = ring::rand::SystemRandom::new();
        self.pair.sign(&rng, message).expect("ECDSA signing").as_ref().to_vec()
    }

    /// The SubjectPublicKeyInfo of the key.
    pub fn spki(&self) -> Spki {
        let point = self.pair.public_key().as_ref().to_vec();
        let der = yasna::construct_der(|w| {
            w.write_sequence(|w| {
                w.next().write_sequence(|w| {
                    w.next().write_oid(&oid(OID_EC_PUBLIC_KEY));
                    w.next().write_oid(&oid(OID_P256));
                });
                w.next().write_bitvec_bytes(&point, point.len() * 8);
            })
        });
        Spki { der, point, p256: true }
    }
}

/// SHA-256 of DER bytes (re-export for callers holding certificates).
pub fn der_sha256(der: &[u8]) -> [u8; 32] {
    sha256(der)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_bytes_match_cryptography() {
        assert_eq!(basic_constraints(false, None), [0x30, 0x00]);
        assert_eq!(basic_constraints(true, None), [0x30, 0x03, 0x01, 0x01, 0xff]);
        assert_eq!(basic_constraints(true, Some(0)), [0x30, 0x06, 0x01, 0x01, 0xff, 0x02, 0x01, 0x00]);
        assert_eq!(key_usage(&[0]), [0x03, 0x02, 0x07, 0x80]);
        assert_eq!(key_usage(&[0, 5, 6]), [0x03, 0x02, 0x01, 0x86]);
        assert_eq!(key_usage(&[5, 6]), [0x03, 0x02, 0x01, 0x06]);
    }

    #[test]
    fn self_signed_ca_round_trip() {
        let (key, _) = EcKey::generate();
        let spki = key.spki();
        let serial = random_serial();
        let tbs = mesh_ca_tbs(&spki, &serial, 1_700_000_000, 2_000_000_000);
        let der = assemble(&tbs, &key.sign(&tbs));
        let cert = Cert::parse(&der).unwrap();
        assert!(cert.signed_by(&spki));
        assert_eq!(cert.is_ca, Some(true));
        assert_eq!(cert.common_names, vec!["Ozma Mesh CA".to_string()]);
        assert_eq!(cert.serial, serial);
        assert_eq!((cert.not_before, cert.not_after), (1_700_000_000, 2_000_000_000));
        assert_eq!(Cert::from_pem(&cert.pem()).unwrap().der, der);
        // A CA TBS is refused by the leaf signing policy.
        assert!(leaf_tbs_policy(&tbs, &cert).is_err());
        // 2050 and later use GeneralizedTime.
        let tbs = mesh_ca_tbs(&spki, &serial, 1_700_000_000, 2_600_000_000);
        let c = Cert::parse(&assemble(&tbs, &key.sign(&tbs))).unwrap();
        assert_eq!(c.not_after, 2_600_000_000);
    }

    #[test]
    fn serials() {
        assert_eq!(serial_hex(&[0x0f, 0xff]), "fff");
        for _ in 0..50 {
            let s = random_serial();
            assert!(s[0] != 0 && s.len() <= 20 && s[0] & 0x80 == 0 || s.len() < 20);
        }
    }
}
