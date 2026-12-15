// SPDX-License-Identifier: AGPL-3.0-only
//! `ozma-keystore`: operator commands for the controller key store.
//!
//! Every command takes `--controller-dir` (the Python controller's
//! directory; `state/`, `mesh_registry.json` and `key_data/` under it) and
//! honours `OZMA_CONTROLLER_MASTER_KEY_FILE`, `OZMA_CONTROLLER_KEY_PASSPHRASE_FILE`
//! and `OZMA_JWT_KEY_FILE` as the controller does. Output is JSON. Run
//! `rewrap` with the controller stopped. No command prints a private key;
//! `zk-init-export` prints the recovery words once, as `init_export` does.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use clap::{Parser, Subcommand};
use ozma_controller_keystore::at_rest::KeyPaths;
use ozma_controller_keystore::jwt_ring::JwtKeyRing;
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
