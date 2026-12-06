//! Print the trusted public-key entry for a component release/catalog key.

use std::{env, fs, process};
use zeroize::Zeroizing;

use ozma_crypto::IdentityKeyPair;

fn main() {
    if let Err(error) = run() {
        eprintln!("component_public_key: {error}");
        process::exit(2);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let supplied: Vec<String> = env::args().skip(1).collect();
    if supplied.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("Usage: component_public_key --key PRIVATE_KEY --key-id KEY_ID");
        return Ok(());
    }
    if supplied.len() != 4 {
        return Err("expected --key PRIVATE_KEY --key-id KEY_ID".into());
    }
    let mut args = supplied.into_iter();
    let first = args.next().expect("four args checked");
    let key_path = args.next().expect("four args checked");
    let second = args.next().expect("four args checked");
    let key_id = args.next().expect("four args checked");
    if first != "--key" || second != "--key-id" {
        return Err("expected --key PRIVATE_KEY --key-id KEY_ID".into());
    }
    if key_id.is_empty()
        || key_id.len() > 128
        || !key_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err("key id must contain only ASCII letters, digits, '.', '_' or '-'".into());
    }

    let key_bytes = Zeroizing::new(fs::read(key_path)?);
    let key_bytes = if key_bytes.len() == 64 {
        key_bytes
    } else {
        decode_hex(std::str::from_utf8(&key_bytes)?.trim())?
    };
    let key = IdentityKeyPair::from_private_bytes(&key_bytes)?;
    let public_hex: String = key
        .public_key()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    println!("{key_id}={public_hex}");
    Ok(())
}

#[allow(clippy::chunks_exact_to_as_chunks)]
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
