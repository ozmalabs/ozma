// SPDX-License-Identifier: AGPL-3.0-only
//! `ozma-keystore`: operator commands for the controller key store.
//!
//! Every command takes `--controller-dir` (the Python controller's
//! directory; `state/`, `mesh_registry.json` and `key_data/` under it) and
//! honours `OZMA_CONTROLLER_MASTER_KEY_FILE`, `OZMA_CONTROLLER_KEY_PASSPHRASE_FILE`
//! and `OZMA_JWT_KEY_FILE` as the controller does. Output is JSON. Run
//! `rewrap` with the controller stopped. No command prints a private key;
//! `zk-init-export` prints the recovery words once, as `init_export` does;
//! `mesh-ca-export` writes the X.509 mesh CA keys as plaintext PEM files
//! (the legacy `OZMA_MESH_CA_DIR` format, for rollback), never to stdout.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use clap::{Parser, Subcommand};
use ozma_controller_keystore::at_rest::KeyPaths;
use ozma_controller_keystore::jwt_ring::JwtKeyRing;
use ozma_controller_keystore::mesh_x509::feed::RevocationEntry;
use ozma_controller_keystore::mesh_x509::{csr, x509, MeshCaX509Options};
use ozma_controller_keystore::revocation::RevocationList;
use ozma_controller_keystore::rewrap::{self, NewMaster};
use ozma_controller_keystore::signing::SignDomain;
use ozma_controller_keystore::zk_store::ZkStore;
use ozma_controller_keystore::{KeyError, KeyStore, KeyStoreOptions, MasterSpec};
use serde_json::{json, Value};

#[derive(Parser)]
#[command(name = "ozma-keystore", about = "Controller key store operator commands")]
struct Cli {
    #[arg(long, global = true, default_value = "controller")]
    controller_dir: PathBuf,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Key IDs, sources and the key_store.py state (no key material).
    Status,
    /// identity.public_keys.
    PublicKeys,
    /// The JWKS (current and overlapping keys).
    Jwks,
    /// Retire the JWT key (verifiable for --overlap-secs) and wrap a new one.
    JwtRotate {
        #[arg(long, default_value_t = ozma_controller_keystore::jwt_ring::DEFAULT_OVERLAP_SECS)]
        overlap_secs: i64,
    },
    /// Revoke a token (--token), every token of a subject (--sub) or a jti.
    JwtRevoke {
        #[arg(long)]
        token: Option<String>,
        #[arg(long)]
        sub: Option<String>,
        #[arg(long)]
        jti: Option<String>,
        /// Expiry of the --jti token (seconds since the epoch).
        #[arg(long)]
        exp: Option<i64>,
        #[arg(long, default_value_t = 86_400 + 300)]
        max_lifetime: i64,
    },
    /// Re-wrap every envelope under a new master key (controller stopped).
    Rewrap {
        /// A new random master at state/controller-master.key.
        #[arg(long)]
        generate: bool,
        #[arg(long)]
        master_file: Option<PathBuf>,
        #[arg(long)]
        passphrase_file: Option<PathBuf>,
        /// Keep the master; fresh nonces and salts.
        #[arg(long)]
        same: bool,
        /// Finish or undo an interrupted re-wrap.
        #[arg(long)]
        recover: bool,
        #[arg(long, hide = true)]
        test_pause_after: Option<u32>,
    },
    /// key_store.py state.
    ZkStatus,
    /// key_store.py init_password (password from a file).
    ZkInitPassword {
        #[arg(long)]
        password_file: PathBuf,
        #[arg(long)]
        argon2_m: Option<u32>,
    },
    /// key_store.py init_export: prints the recovery words once.
    ZkInitExport,
    /// Unlock and print the key ID of a subkey (camera_recording._key_id form).
    ZkUnlock {
        #[arg(long)]
        password_file: Option<PathBuf>,
        /// Recovery words (24 BIP39 words or the hex token), space separated.
        #[arg(long)]
        words: Option<String>,
        #[arg(long, default_value = "footage")]
        subkey: String,
    },
    /// Provision a new audit HMAC key file (never overwrites).
    AuditKeyInit { path: PathBuf },
    /// Sign a node certificate with the mesh CA (pairing.NodeCertificate bytes).
    SignNodeCert {
        #[arg(long)]
        node_id: String,
        #[arg(long)]
        public_key_hex: String,
        #[arg(long, default_value = "")]
        capabilities: String,
        #[arg(long)]
        not_after: f64,
    },
    /// Write a new mesh_registry.json with fresh mesh CA and controller keys (tests; refuses to overwrite).
    RegistryCreate,
    /// Seal a node token for C2's store (token on stdin).
    NodeTokenSeal {
        #[arg(long)]
        node_id: String,
    },
    /// Unseal a node token (sealed form on stdin); prints its lookup digest only.
    NodeTokenCheck {
        #[arg(long)]
        node_id: String,
    },
    /// X.509 mesh CA: the certificates (identity.public_keys purpose mesh-ca-x509).
    MeshCaStatus,
    /// X.509 mesh CA: create one when the store has none.
    MeshCaCreate,
    /// X.509 mesh CA: import a legacy OZMA_MESH_CA_DIR (left unchanged).
    MeshCaImport {
        #[arg(long)]
        dir: PathBuf,
        /// Replace the store's CA.
        #[arg(long)]
        replace: bool,
    },
    /// X.509 mesh CA: write the store's CA as a legacy OZMA_MESH_CA_DIR (rollback; plaintext keys).
    MeshCaExport {
        #[arg(long)]
        dir: PathBuf,
        #[arg(long)]
        overwrite: bool,
    },
    /// X.509 mesh CA: rotate, keeping the previous CA for --overlap-secs.
    MeshCaRotate {
        #[arg(long, default_value_t = ozma_controller_keystore::mesh_x509::ca::DEFAULT_OVERLAP_SECONDS)]
        overlap_secs: i64,
        #[arg(long, hide = true)]
        test_pause_after: Option<u32>,
    },
    /// X.509 mesh CA: set (or end, with 0) the previous CA's overlap.
    MeshCaOverlap {
        #[arg(long)]
        overlap_secs: i64,
    },
    /// X.509 mesh CA: finish or undo an interrupted rotation.
    MeshCaRecover,
    /// X.509 mesh CA: issue a node leaf for the CSR on stdin (mesh_ca.sign_csr
    /// through the mesh-x509-tbs-v1 policy).
    MeshCaSignCsr {
        #[arg(long)]
        node_id: String,
        #[arg(long, default_value_t = 90)]
        days: i64,
    },
    /// X.509 mesh CA: a revocation feed for the entries on stdin
    /// ([{fingerprint, serial, reason}]), dual-signed during the overlap.
    MeshCaSignFeed {
        #[arg(long, default_value_t = 300)]
        ttl: i64,
    },
    /// X.509 mesh CA: verify a leaf and/or a feed against the store's CAs.
    MeshCaVerify {
        #[arg(long)]
        leaf: Option<PathBuf>,
        #[arg(long)]
        feed: Option<PathBuf>,
    },
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

fn read_secret_file(p: &Path) -> Result<String, KeyError> {
    let raw = ozma_controller_keystore::fsio::read_private(p, 8192)?;
    Ok(String::from_utf8_lossy(&raw).trim_end_matches(['\n', '\r']).to_string())
}

fn stdin_text() -> String {
    let mut s = String::new();
    std::io::Read::read_to_string(&mut std::io::stdin(), &mut s).ok();
    s.trim().to_string()
}

fn open_store(paths: &KeyPaths) -> Result<KeyStore, KeyError> {
    KeyStore::open(paths.clone(), KeyStoreOptions::default())
}

fn open_mesh_ca(paths: &KeyPaths) -> Result<KeyStore, KeyError> {
    KeyStore::open(paths.clone(), KeyStoreOptions { mesh_ca_x509: MeshCaX509Options::existing_only(), ..Default::default() })
}

fn x509_json(store: &KeyStore) -> Result<Value, KeyError> {
    Ok(json!(store
        .mesh_ca_x509_keys()?
        .into_iter()
        .map(|k| json!({"key_id": k.key_id, "current": k.current, "certificate_pem": x509::pem("CERTIFICATE", &k.certificate_der),
                        "not_after": k.not_after, "overlap_until": k.overlap_until, "can_sign": k.can_sign}))
        .collect::<Vec<_>>()))
}

fn mesh_ca_cmd(paths: &KeyPaths, cmd: Cmd) -> Result<Value, KeyError> {
    let store = open_mesh_ca(paths)?;
    let rot = |r: ozma_controller_keystore::mesh_x509::RotationResult| json!({"key_id": r.key_id, "previous_key_id": r.previous_key_id, "overlap_until": r.overlap_until});
    match cmd {
        Cmd::MeshCaStatus => x509_json(&store),
        Cmd::MeshCaCreate => Ok(json!({"key_id": store.mesh_ca_x509_create()?})),
        Cmd::MeshCaImport { dir, replace } => {
            let r = store.mesh_ca_x509_import(&dir, replace)?;
            Ok(json!({"key_id": r.key_id, "previous_key_id": r.previous_key_id, "previous_key": r.previous_key, "overlap_until": r.overlap_until, "from_staged": r.from_staged}))
        }
        Cmd::MeshCaExport { dir, overwrite } => Ok(json!({"written": store.mesh_ca_x509_export(&dir, overwrite)?})),
        Cmd::MeshCaRotate { overlap_secs, test_pause_after } => Ok(rot(store.mesh_ca_x509_rotate(overlap_secs, test_pause_after)?)),
        Cmd::MeshCaOverlap { overlap_secs } => Ok(rot(store.mesh_ca_x509_set_overlap(overlap_secs)?)),
        Cmd::MeshCaRecover => Ok(json!({"recovery": format!("{:?}", store.mesh_ca_x509_recover()?)})),
        Cmd::MeshCaSignCsr { node_id, days } => {
            let code = |e: ozma_controller_keystore::mesh_x509::feed::CodeError| KeyError::Invalid(format!("{}: {}", e.code, e.message));
            if !(1..=365).contains(&days) {
                return Err(KeyError::Invalid("mesh CA node validity must be between 1 and 365 days".into()));
            }
            let node_id = csr::validate_node_id(&node_id).map_err(code)?;
            let req = csr::load_csr(&stdin_text()).map_err(code)?;
            csr::verify_csr_node(&req, &node_id).map_err(code)?;
            let ca = store.mesh_ca_x509()?.ok_or_else(|| KeyError::Missing("no mesh CA".into()))?;
            let t = now();
            let serial = x509::random_serial();
            let tbs = x509::mesh_leaf_tbs(&req, &ca.current.cert, &serial, t - 300, t + days * 86_400);
            let sig = store.mesh_ca_x509_sign_tbs(&ca.current.key_id(), &tbs)?;
            let leaf = x509::Cert::parse(&x509::assemble(&tbs, &sig)).ok_or_else(|| KeyError::Invalid("signed leaf does not parse".into()))?;
            let mut chain = ca.current.cert.pem();
            if let Some(p) = ca.previous.as_ref().filter(|p| p.overlap_active(now() as f64)) {
                chain.push_str(&p.ca.cert.pem());
            }
            Ok(json!({"certificate_pem": leaf.pem(), "chain_pem": chain, "fingerprint": leaf.fingerprint(), "serial": x509::serial_hex(&serial),
                      "mesh_ca_fingerprint": ca.current.key_id()}))
        }
        Cmd::MeshCaSignFeed { ttl } => {
            let v: Value = serde_json::from_str(&stdin_text()).map_err(|e| KeyError::Invalid(format!("entries: {e}")))?;
            let f = |e: &Value, k: &str| e.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            let entries: Vec<RevocationEntry> = v
                .as_array()
                .ok_or_else(|| KeyError::Invalid("entries must be a list".into()))?
                .iter()
                .map(|e| RevocationEntry { fingerprint: f(e, "fingerprint"), serial: f(e, "serial"), reason: f(e, "reason"), revoked_at: 0.0 })
                .collect();
            store.mesh_ca_x509_revocation_feed(&entries, ttl)
        }
        Cmd::MeshCaVerify { leaf, feed } => {
            let keys = store.mesh_ca_x509_keys()?;
            let certs: Vec<x509::Cert> = keys.iter().filter_map(|k| x509::Cert::parse(&k.certificate_der)).collect();
            let mut out = json!({});
            if let Some(p) = leaf {
                let l = x509::Cert::from_pem(&std::fs::read_to_string(p)?).ok_or_else(|| KeyError::Invalid("leaf is not a certificate".into()))?;
                let issuer = certs.iter().find(|c| c.subject_der == l.issuer_der && l.signed_by(&c.spki)).map(|c| c.fingerprint());
                out["leaf_issuer"] = json!(issuer);
                out["leaf_is_ca"] = json!(l.is_ca);
            }
            if let Some(p) = feed {
                let v: Value = serde_json::from_slice(&std::fs::read(p)?).map_err(|e| KeyError::Invalid(format!("feed: {e}")))?;
                let entries = v.get("signatures").and_then(Value::as_array).cloned().unwrap_or_else(|| vec![v.clone()]);
                let mut verified = Vec::new();
                for e in entries {
                    let payload = B64.decode(e["signed_payload"].as_str().unwrap_or("")).map_err(|_| KeyError::Invalid("signed_payload".into()))?;
                    let body: Value = serde_json::from_slice(&payload).map_err(|_| KeyError::Invalid("signed body".into()))?;
                    let rev: Vec<RevocationEntry> = body["revoked"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .iter()
                        .map(|r| RevocationEntry { fingerprint: r["fingerprint"].as_str().unwrap_or("").into(), serial: r["serial"].as_str().unwrap_or("").into(), reason: r["reason"].as_str().unwrap_or("").into(), revoked_at: 0.0 })
                        .collect();
                    let canonical = ozma_controller_keystore::mesh_x509::feed::canonical_body(body["issued_at"].as_str().unwrap_or(""), body["expires_at"].as_str().unwrap_or(""), body["key_id"].as_str().unwrap_or(""), &rev)
                        .map(|c| c == payload)
                        .unwrap_or(false);
                    let kid = e["key_id"].as_str().unwrap_or("");
                    let sig = B64.decode(e["signature"].as_str().unwrap_or("")).unwrap_or_default();
                    let ok = certs.iter().any(|c| c.fingerprint() == kid && c.spki.verify(&payload, &sig));
                    verified.push(json!({"key_id": kid, "canonical": canonical, "signature_valid": ok, "body_key_id_matches": body["key_id"] == kid}));
                }
                out["feed"] = json!(verified);
            }
            Ok(out)
        }
        _ => unreachable!("not a mesh CA command"),
    }
}

fn keys_json(store: &KeyStore) -> Value {
    let keys: Vec<Value> = store
        .public_keys(now())
        .into_iter()
        .map(|k| json!({"purpose": k.purpose, "key_id": k.key_id, "public_key_b64": B64.encode(k.public_key), "current": k.current, "verify_until": k.verify_until}))
        .collect();
    json!(keys)
}

fn run(cli: Cli) -> Result<Value, KeyError> {
    let paths = KeyPaths::from_env(&cli.controller_dir);
    match cli.cmd {
        cmd @ (Cmd::MeshCaStatus
        | Cmd::MeshCaCreate
        | Cmd::MeshCaImport { .. }
        | Cmd::MeshCaExport { .. }
        | Cmd::MeshCaRotate { .. }
        | Cmd::MeshCaOverlap { .. }
        | Cmd::MeshCaRecover
        | Cmd::MeshCaSignCsr { .. }
        | Cmd::MeshCaSignFeed { .. }
        | Cmd::MeshCaVerify { .. }) => mesh_ca_cmd(&paths, cmd),
        Cmd::Status => {
            let store = open_store(&paths)?;
            let zk = store.zk().status();
            Ok(json!({
                "jwt_key": paths.jwt_key, "jwt_origin": format!("{:?}", store.jwt().origin()),
                "root_key_id": store.root_key_id()?, "keys": keys_json(&store), "key_store": zk,
                "audit_key_id": store.audit_key()?.map(|k| k.key_id()),
            }))
        }
        Cmd::PublicKeys => Ok(keys_json(&open_store(&paths)?)),
        Cmd::Jwks => Ok(JwtKeyRing::open(&paths)?.jwks(now())),
        Cmd::JwtRotate { overlap_secs } => {
            let (old, new) = JwtKeyRing::with_overlap(&paths, overlap_secs)?.rotate(now())?;
            Ok(json!({"retired_kid": old, "current_kid": new, "verify_until": now() + overlap_secs}))
        }
        Cmd::JwtRevoke { token, sub, jti, exp, max_lifetime } => {
            let list = RevocationList::open(paths.jwt_revocations())?;
            match (token, sub, jti) {
                (Some(t), None, None) => list.revoke_token(&t, max_lifetime, now())?,
                (None, Some(s), None) => list.revoke_subject(&s, max_lifetime, now())?,
                (None, None, Some(j)) => list.revoke_jti(&j, exp.unwrap_or(now() + max_lifetime), now())?,
                _ => return Err(KeyError::Invalid("give exactly one of --token, --sub, --jti".into())),
            }
            Ok(json!({"entries": list.len()}))
        }
        Cmd::Rewrap { generate, master_file, passphrase_file, same, recover, test_pause_after } => {
            if recover {
                return Ok(json!({"recovery": format!("{:?}", rewrap::recover(&paths)?)}));
            }
            let new = match (generate, master_file, passphrase_file, same) {
                (true, None, None, false) => NewMaster::Generate,
                (false, Some(f), None, false) => NewMaster::Spec(MasterSpec::File(f)),
                (false, None, Some(p), false) => NewMaster::Spec(MasterSpec::Passphrase(p)),
                (false, None, None, true) => NewMaster::Same,
                _ => return Err(KeyError::Invalid("give exactly one of --generate, --master-file, --passphrase-file, --same, --recover".into())),
            };
            let r = rewrap::rewrap(&paths, new, test_pause_after)?;
            Ok(json!({
                "rewrapped": r.rewrapped, "skipped": r.skipped.iter().map(|(p, why)| json!({"path": p, "why": why})).collect::<Vec<_>>(),
                "new_master": r.new_master, "notes": r.notes,
            }))
        }
        Cmd::ZkStatus => Ok(ZkStore::open(&paths.zk_dir, "", false)?.status()),
        Cmd::ZkInitPassword { password_file, argon2_m } => {
            let mut zk = ZkStore::open(&paths.zk_dir, "", false)?;
            if zk.status()["has_blob"] == json!(true) {
                return Err(KeyError::Invalid("key_data/key.json exists; refusing to replace it".into()));
            }
            zk.argon2_m_override = argon2_m;
            zk.init_password(&read_secret_file(&password_file)?)?;
            Ok(json!({"footage_key_id": zk.subkey_id("footage")?, "status": zk.status()}))
        }
        Cmd::ZkInitExport => {
            let mut zk = ZkStore::open(&paths.zk_dir, "", false)?;
            if zk.status()["has_blob"] == json!(true) {
                return Err(KeyError::Invalid("key_data/key.json exists; refusing to replace it".into()));
            }
            let w = zk.init_export()?;
            Ok(json!({"words": w.words, "hex_fallback": w.hex.as_str(), "footage_key_id": zk.subkey_id("footage")?}))
        }
        Cmd::ZkUnlock { password_file, words, subkey } => {
            let mut zk = ZkStore::open(&paths.zk_dir, "", false)?;
            let ok = match (password_file, words) {
                (Some(p), None) => zk.unlock_password(&read_secret_file(&p)?)?,
                (None, Some(w)) => zk.unlock_export(&w.split_whitespace().map(str::to_string).collect::<Vec<_>>())?,
                _ => return Err(KeyError::Invalid("give --password-file or --words".into())),
            };
            if !ok {
                return Ok(json!({"unlocked": false, "status": zk.status()}));
            }
            Ok(json!({"unlocked": true, "subkey": subkey, "key_id": zk.subkey_id(&subkey)?}))
        }
        Cmd::AuditKeyInit { path } => {
            let k = ozma_controller_keystore::audit_key::AuditKey::provision(&path)?;
            Ok(json!({"path": path, "key_id": k.key_id()}))
        }
        Cmd::SignNodeCert { node_id, public_key_hex, capabilities, not_after } => {
            let pk: [u8; 32] = unhex(&public_key_hex).and_then(|v| v.try_into().ok()).ok_or_else(|| KeyError::Invalid("public key must be 32 bytes hex".into()))?;
            let caps: Vec<String> = capabilities.split(',').filter(|s| !s.is_empty()).map(str::to_string).collect();
            let sig = open_store(&paths)?.sign(&SignDomain::MeshNodeCertificate { node_id, public_key: pk, capabilities: caps, not_after })?;
            Ok(json!({"signature_hex": sig.signature.iter().map(|b| format!("{b:02x}")).collect::<String>(), "key_id": sig.key_id}))
        }
        Cmd::RegistryCreate => {
            if std::fs::symlink_metadata(&paths.registry).is_ok() {
                return Err(KeyError::Invalid(format!("{} exists", paths.registry.display())));
            }
            let master = paths.load_master_key(true)?;
            let (v, ca, ctl) = ozma_controller_keystore::registry::create_for_tests(&master)?;
            let text = ozma_controller_keystore::pyjson::indent2(&ozma_controller_keystore::pyjson::J::from_value(&v, false)).expect("finite");
            ozma_controller_keystore::fsio::write_private(&paths.registry, text.as_bytes())?;
            let h = |k: [u8; 32]| k.iter().map(|b| format!("{b:02x}")).collect::<String>();
            Ok(json!({"mesh_ca_public_key": h(ca), "controller_public_key": h(ctl)}))
        }
        Cmd::NodeTokenSeal { node_id } => {
            let n = open_store(&paths)?.node_tokens()?;
            let token = stdin_text();
            Ok(json!({"sealed": n.seal(&node_id, &token)?, "lookup": n.lookup_digest(&token)?, "key_id": n.key_id()}))
        }
        Cmd::NodeTokenCheck { node_id } => {
            let n = open_store(&paths)?.node_tokens()?;
            let token = n.unseal(&node_id, &stdin_text())?;
            Ok(json!({"lookup": n.lookup_digest(&token)?}))
        }
    }
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(v) => {
            println!("{}", serde_json::to_string_pretty(&v).expect("json"));
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{}", json!({"error": e.code(), "message": e.to_string()}));
            ExitCode::from(1)
        }
    }
}
