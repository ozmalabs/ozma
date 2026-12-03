//! Sign a component release using the exact Rust manifest serializer used by
//! node-side signature verification.

use std::collections::HashMap;
use std::{env, fs, path::PathBuf, process};
use zeroize::Zeroizing;

use ozma_component::distribution::DISTRIBUTION_SCHEMA_VERSION;
use ozma_component::MAX_ARTIFACT_BYTES;
use ozma_component::{ComponentManifest, ComponentReleasePayload, SignedComponentRelease};
use ozma_crypto::IdentityKeyPair;

fn main() {
    if let Err(error) = run() {
        eprintln!("ozma-sign-component: {error}");
        process::exit(2);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let supplied: Vec<String> = env::args().skip(1).collect();
    if supplied.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("Usage: ozma-sign-component --manifest JSON --artifact PATH --target-triple TRIPLE --release-id ID --key-id ID --key PATH --output JSON");
        return Ok(());
    }
    if supplied.len() % 2 != 0 {
        return Err("arguments must be --name value pairs".into());
    }
    let mut args = supplied.into_iter();
    let mut options = std::collections::HashMap::new();
    while let Some(flag) = args.next() {
        let value = args
            .next()
            .ok_or_else(|| format!("missing value for {flag}"))?;
        if !flag.starts_with("--") || options.insert(flag, value).is_some() {
            return Err("arguments must be unique --name value pairs".into());
        }
    }
    let take = |key: &str| -> Result<String, Box<dyn std::error::Error>> {
        options
            .get(key)
            .cloned()
            .ok_or_else(|| format!("missing required {key}").into())
    };
    let manifest_path = PathBuf::from(take("--manifest")?);
    let artifact_path = PathBuf::from(take("--artifact")?);
    let target_triple = take("--target-triple")?;
    let release_id = take("--release-id")?;
    let key_id = take("--key-id")?;
    let key_path = PathBuf::from(take("--key")?);
    let output_path = PathBuf::from(take("--output")?);

    let manifest: ComponentManifest = serde_json::from_slice(&fs::read(manifest_path)?)?;
    let artifact = fs::read(artifact_path)?;
    if artifact.is_empty() || artifact.len() as u64 > MAX_ARTIFACT_BYTES {
        return Err(format!("artifact must be between 1 and {MAX_ARTIFACT_BYTES} bytes").into());
    }
    let key_bytes = Zeroizing::new(fs::read(key_path)?);
    let key_bytes = if key_bytes.len() == 64 {
        key_bytes
    } else {
        let encoded = std::str::from_utf8(&key_bytes)?.trim();
        decode_hex(encoded)?
    };
    let key = IdentityKeyPair::from_private_bytes(&key_bytes)?;
    let digest = ozma_component::sha256_hex(&artifact);
    let mut manifest = manifest;
    manifest.sha256 = Some(digest.clone());
    let payload = ComponentReleasePayload {
        schema_version: DISTRIBUTION_SCHEMA_VERSION,
        release_id,
        manifest,
        target_triple,
        artifact_size: artifact.len() as u64,
        artifact_sha256: digest,
        created_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs(),
    };
    let signed = SignedComponentRelease::sign(payload, key_id.clone(), &key);
    signed.verify(&HashMap::from([(key_id, key.public_key())]))?;
    fs::write(output_path, serde_json::to_vec_pretty(&signed)?)?;
    let public_key = key.public_key();
    let public_key_hex: String = public_key
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    eprintln!(
        "Trusted public key for {}: {}",
        signed.key_id, public_key_hex
    );
    Ok(())
}

fn decode_hex(value: &str) -> Result<Zeroizing<Vec<u8>>, Box<dyn std::error::Error>> {
    if value.len() != 128 {
        return Err("key must be 64 raw bytes or 128 hex characters".into());
    }
    let mut bytes = Zeroizing::new(Vec::with_capacity(64));
    for pair in value.as_bytes().chunks_exact(2) {
        let high = (pair[0] as char)
            .to_digit(16)
            .ok_or("invalid private key hex")?;
        let low = (pair[1] as char)
            .to_digit(16)
            .ok_or("invalid private key hex")?;
        bytes.push(((high << 4) | low) as u8);
    }
    Ok(bytes)
}
