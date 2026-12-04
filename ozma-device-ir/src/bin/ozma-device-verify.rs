// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Verify signed Device IR artifacts against a pinned ML-DSA-65 trust store.
//!
//! This is the distribution-side verifier used after release signing. It never
//! signs, never reads private key material, and never prints key bytes.

use ozma_device_ir::{
    decode_artifact, parse_revoked_key, parse_revoked_signature, parse_trusted_key, ArtifactError,
    CompiledArtifact, TrustedKey, MAX_ARTIFACT_BYTES,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

const USAGE: &str = "Usage: ozma-device-verify [OPTIONS] [ARTIFACT_OR_DIRECTORY...]\n\
\n\
Verifies every *.device-artifact.json under the given paths (default:\n\
dist/device-ir) against pinned ML-DSA-65 keys. Unsigned or invalid artifacts\n\
fail the command. Trust can also come from OZMA_DEVICE_IR_TRUSTED_KEYS,\n\
OZMA_DEVICE_IR_REVOKED_KEYS and OZMA_DEVICE_IR_REVOKED_SIGNATURES.\n\
\n\
Options:\n\
  --trusted-key KEY_ID=HEX[@NOT_BEFORE[@NOT_AFTER]]  trusted signer (repeatable)\n\
  --trusted-key-file PATH    file with comma/semicolon/whitespace-separated entries\n\
  --revoked-key KEY_ID       revoked signer key id (repeatable)\n\
  --revoked-signature HEX    revoked ML-DSA-65 signature (repeatable)\n\
  --now UNIX_SECONDS         verification time (default: current time)\n\
  -q, --quiet                only print failures and the final count\n\
  -h, --help                 show this help";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ozma-device-verify: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut trusted_keys: BTreeMap<String, TrustedKey> = BTreeMap::new();
    let mut revoked_keys: BTreeSet<String> = BTreeSet::new();
    let mut revoked_signatures: BTreeSet<[u8; ozma_device_ir::SIGNATURE_BYTES]> = BTreeSet::new();
    let mut now: Option<u64> = None;
    let mut quiet = false;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            "-q" | "--quiet" => quiet = true,
            "--trusted-key" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--trusted-key requires KEY_ID=HEX".to_owned())?;
                for entry in split_entries(&value) {
                    add_trusted_key(&mut trusted_keys, entry)?;
                }
            }
            "--trusted-key-file" => {
                let path = args
                    .next()
                    .ok_or_else(|| "--trusted-key-file requires a path".to_owned())?;
                for value in read_trust_file(&path)? {
                    add_trusted_key(&mut trusted_keys, &value)?;
                }
            }
            "--revoked-key" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--revoked-key requires a key id".to_owned())?;
                for entry in split_entries(&value) {
                    revoked_keys
                        .insert(parse_revoked_key(entry).map_err(|error| error.to_string())?);
                }
            }
            "--revoked-signature" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--revoked-signature requires hex".to_owned())?;
                for entry in split_entries(&value) {
                    revoked_signatures
                        .insert(parse_revoked_signature(entry).map_err(|error| error.to_string())?);
                }
            }
            "--now" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--now requires Unix seconds".to_owned())?;
                now = Some(
                    value
                        .parse()
                        .map_err(|_| format!("invalid --now value {value:?}"))?,
                );
            }
            value if value.starts_with('-') => {
                return Err(format!("unknown argument {value:?}\n{USAGE}"));
            }
            value => paths.push(PathBuf::from(value)),
        }
    }

    if let Ok(value) = std::env::var("OZMA_DEVICE_IR_TRUSTED_KEYS") {
        for entry in split_entries(&value) {
            add_trusted_key(&mut trusted_keys, entry)?;
        }
    }
    if let Ok(value) = std::env::var("OZMA_DEVICE_IR_REVOKED_KEYS") {
        for entry in split_entries(&value) {
            revoked_keys.insert(parse_revoked_key(entry).map_err(|error| error.to_string())?);
        }
    }
    if let Ok(value) = std::env::var("OZMA_DEVICE_IR_REVOKED_SIGNATURES") {
        for entry in split_entries(&value) {
            revoked_signatures
                .insert(parse_revoked_signature(entry).map_err(|error| error.to_string())?);
        }
    }

    if trusted_keys.is_empty() {
        return Err("at least one trusted key is required (--trusted-key[-file] or OZMA_DEVICE_IR_TRUSTED_KEYS)".to_owned());
    }
    if paths.is_empty() {
        paths.push(PathBuf::from("dist/device-ir"));
    }
    let now = now.unwrap_or_else(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0)
    });

    let mut artifacts = Vec::new();
    for path in &paths {
        collect_artifacts(path, &mut artifacts)?;
    }
    artifacts.sort();
    artifacts.dedup();
    if artifacts.is_empty() {
        return Err(format!(
            "no *.device-artifact.json files found under {}",
            paths
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    let mut failures = 0usize;
    for path in &artifacts {
        match verify_file(path, &trusted_keys, &revoked_keys, &revoked_signatures, now) {
            Ok(signer) => {
                if !quiet {
                    println!("verified {} (signer {signer})", path.display());
                }
            }
            Err(error) => {
                failures += 1;
                eprintln!("FAILED {}: {error}", path.display());
            }
        }
    }
    if failures > 0 {
        return Err(format!(
            "{failures} of {} Device IR artifacts failed verification",
            artifacts.len()
        ));
    }
    println!(
        "verified {} Device IR artifact(s) against {} trusted key(s)",
        artifacts.len(),
        trusted_keys.len()
    );
    Ok(())
}

fn add_trusted_key(trusted: &mut BTreeMap<String, TrustedKey>, value: &str) -> Result<(), String> {
    let (key_id, key) = parse_trusted_key(value).map_err(|error| error.to_string())?;
    trusted.insert(key_id, key);
    Ok(())
}

fn split_entries(value: &str) -> Vec<&str> {
    value
        .split(|character: char| character == ',' || character == ';' || character.is_whitespace())
        .filter(|entry| !entry.is_empty())
        .collect()
}

fn read_trust_file(path: &str) -> Result<Vec<String>, String> {
    let raw = fs::read_to_string(path)
        .map_err(|error| format!("read trusted-key file {path}: {error}"))?;
    Ok(split_entries(&raw).into_iter().map(str::to_owned).collect())
}

fn collect_artifacts(path: &Path, artifacts: &mut Vec<PathBuf>) -> Result<(), String> {
    let metadata =
        fs::metadata(path).map_err(|error| format!("inspect {}: {error}", path.display()))?;
    if metadata.is_dir() {
        let entries = fs::read_dir(path)
            .map_err(|error| format!("read directory {}: {error}", path.display()))?;
        for entry in entries {
            let entry = entry.map_err(|error| format!("read directory entry: {error}"))?;
            collect_artifacts(&entry.path(), artifacts)?;
        }
        return Ok(());
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if name.ends_with(".device-artifact.json") {
        artifacts.push(path.to_path_buf());
    }
    Ok(())
}

fn verify_file(
    path: &Path,
    trusted_keys: &BTreeMap<String, TrustedKey>,
    revoked_keys: &BTreeSet<String>,
    revoked_signatures: &BTreeSet<[u8; ozma_device_ir::SIGNATURE_BYTES]>,
    now: u64,
) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|error| format!("read artifact: {error}"))?;
    if bytes.len() > MAX_ARTIFACT_BYTES {
        return Err(format!(
            "artifact is {} bytes, above the {MAX_ARTIFACT_BYTES}-byte limit",
            bytes.len()
        ));
    }
    let artifact: CompiledArtifact =
        decode_artifact(&bytes).map_err(|error: ArtifactError| error.to_string())?;
    let signer = artifact
        .signature
        .as_ref()
        .map(|envelope| envelope.signer_key_id.clone())
        .ok_or_else(|| "artifact is unsigned".to_owned())?;
    artifact
        .verify_signature(trusted_keys, revoked_keys, revoked_signatures, now)
        .map_err(|error| error.to_string())?;
    Ok(signer)
}
