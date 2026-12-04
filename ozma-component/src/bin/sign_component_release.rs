//! Sign a component release using the exact Rust manifest serializer used by
//! node-side signature verification.

use std::{env, fs, path::PathBuf, process};
use zeroize::Zeroizing;

use ozma_component::distribution::DISTRIBUTION_SCHEMA_VERSION;
use ozma_component::signing::{ml_dsa_65_public_key, SignatureAlgorithm, SigningTrustStore};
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
        println!("Usage: ozma-sign-component --manifest JSON --artifact PATH --target-triple TRIPLE --release-id ID --key-id ID --key PATH --output JSON [--algorithm ed25519|ml-dsa-65-v1]");
        return Ok(());
    }
    if !supplied.len().is_multiple_of(2) {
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
    let algorithm = match options.get("--algorithm").map(String::as_str) {
        None | Some("ed25519") => SignatureAlgorithm::Ed25519,
        Some("ml-dsa-65-v1") => SignatureAlgorithm::MlDsa65V1,
        Some(other) => return Err(format!("unsupported signature algorithm '{other}'").into()),
    };

    let manifest: ComponentManifest = serde_json::from_slice(&fs::read(manifest_path)?)?;
    let artifact = fs::read(artifact_path)?;
    if artifact.is_empty() || artifact.len() as u64 > MAX_ARTIFACT_BYTES {
        return Err(format!("artifact must be between 1 and {MAX_ARTIFACT_BYTES} bytes").into());
    }
    let key_bytes = Zeroizing::new(fs::read(key_path)?);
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
        signature_algorithm: None,
    };
    let signed = match algorithm {
        SignatureAlgorithm::Ed25519 => {
            let private = if key_bytes.len() == 64 {
                key_bytes.to_vec()
            } else {
                let encoded = std::str::from_utf8(&key_bytes)?.trim();
                decode_hex(encoded)?
            };
            let key = IdentityKeyPair::from_private_bytes(&private)?;
            let signed = SignedComponentRelease::sign(payload, key_id.clone(), &key);
            let mut trust = SigningTrustStore::new();
            trust.insert_ed25519(key_id.clone(), key.public_key())?;
            signed.verify(&trust)?;
            (signed, encode_hex(&key.public_key()))
        }
        SignatureAlgorithm::MlDsa65V1 => {
            let seed = if key_bytes.len() == 32 {
                key_bytes.to_vec()
            } else {
                let encoded = std::str::from_utf8(&key_bytes)?.trim();
                decode_hex(encoded)?
            };
            let seed: [u8; 32] = seed
                .as_slice()
                .try_into()
                .map_err(|_| "ML-DSA-65 key must be a 32-byte seed")?;
            let signed = SignedComponentRelease::sign_ml_dsa65(payload, key_id.clone(), &seed)?;
            let public_key = ml_dsa_65_public_key(&seed)?;
            let mut trust = SigningTrustStore::new();
            trust.insert(
                key_id.clone(),
                SignatureAlgorithm::MlDsa65V1,
                public_key.clone(),
            )?;
            signed.verify(&trust)?;
            (signed, encode_hex(&public_key))
        }
    };
    let (signed, public_key_hex) = signed;
    fs::write(output_path, serde_json::to_vec_pretty(&signed)?)?;
    eprintln!(
        "Trusted public key for {}: {}",
        signed.key_id, public_key_hex
    );
    Ok(())
}

fn encode_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn decode_hex(value: &str) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    if !value.len().is_multiple_of(2) || value.is_empty() {
        return Err("key hex must contain complete bytes".into());
    }
    let mut bytes = Vec::with_capacity(value.len() / 2);
    for pair in value.as_bytes().as_chunks::<2>().0 {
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
