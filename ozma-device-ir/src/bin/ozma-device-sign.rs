// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Attach an Ed25519 signature envelope to a compiled device IR artifact.

use ozma_device_ir::{decode_artifact, sign_artifact, signing_public_key, MAX_ARTIFACT_BYTES};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

const USAGE: &str = "Usage: ozma-device-sign <artifact.json|-> --key-id <ID> \\
    (--signing-key <32-byte-seed-hex> | --signing-key-file <path>) \\
    [-o|--output <artifact.json|->] [--signed-at <unix-seconds>]\n\n\
Signs the artifact identity fields (version, ABI, device id, spec digest and key\n\
id) with Ed25519 and writes the signed artifact atomically. The output defaults\n\
to the input path (in place); '-' writes to stdout. The private key is never\n\
printed. --signing-key-file must not be group/world accessible.";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ozma-device-sign: {error}");
            ExitCode::FAILURE
        }
    }
}

struct Options {
    input: String,
    output: Option<PathBuf>,
    key_id: String,
    key: KeyArgument,
    signed_at: Option<u64>,
}

enum KeyArgument {
    Hex(String),
    File(PathBuf),
}

fn run() -> Result<(), String> {
    let options = parse_args()?;
    let source = read_input(&options.input)?;
    let mut artifact =
        decode_artifact(&source).map_err(|error| format!("invalid device artifact: {error}"))?;
    let seed = match &options.key {
        KeyArgument::Hex(value) => parse_signing_key(value)?,
        KeyArgument::File(path) => parse_signing_key(&read_key_file(path)?)?,
    };
    let signed_at = options.signed_at.or_else(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|d| d.as_secs())
    });
    sign_artifact(&mut artifact, &options.key_id, &seed, signed_at)
        .map_err(|error| format!("could not sign artifact: {error}"))?;
    let bytes = serde_json::to_vec(&artifact).map_err(|error| error.to_string())?;
    if bytes.len() > MAX_ARTIFACT_BYTES {
        return Err(format!(
            "signed artifact exceeds {MAX_ARTIFACT_BYTES} bytes"
        ));
    }

    let output = options.output.unwrap_or_else(|| {
        if options.input == "-" {
            PathBuf::from("-")
        } else {
            PathBuf::from(&options.input)
        }
    });
    if output.as_os_str() == "-" {
        io::stdout()
            .lock()
            .write_all(&bytes)
            .map_err(|error| format!("could not write signed artifact to stdout: {error}"))
    } else {
        write_atomic(&output, &bytes)
            .map_err(|error| format!("could not write {}: {error}", output.display()))
    }
}

fn parse_args() -> Result<Options, String> {
    let mut args = std::env::args().skip(1);
    let Some(first) = args.next() else {
        return Err(USAGE.into());
    };
    if first == "-h" || first == "--help" {
        println!("{USAGE}");
        std::process::exit(0);
    }

    let mut input = Some(first);
    let mut output = None;
    let mut key_id = None;
    let mut key_hex = None;
    let mut key_file = None;
    let mut signed_at = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            "-o" | "--output" => {
                let path = args
                    .next()
                    .ok_or_else(|| "-o/--output requires a path".to_owned())?;
                if output.replace(PathBuf::from(path)).is_some() {
                    return Err("output path was specified more than once".into());
                }
            }
            "--key-id" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--key-id requires an identifier".to_owned())?;
                if key_id.replace(value).is_some() {
                    return Err("--key-id was specified more than once".into());
                }
            }
            "--signing-key" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--signing-key requires hex key material".to_owned())?;
                if key_hex.replace(value).is_some() {
                    return Err("--signing-key was specified more than once".into());
                }
            }
            "--signing-key-file" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--signing-key-file requires a path".to_owned())?;
                if key_file.replace(PathBuf::from(value)).is_some() {
                    return Err("--signing-key-file was specified more than once".into());
                }
            }
            "--signed-at" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--signed-at requires Unix seconds".to_owned())?;
                let parsed = value
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --signed-at value {value:?}"))?;
                if signed_at.replace(parsed).is_some() {
                    return Err("--signed-at was specified more than once".into());
                }
            }
            value if value.starts_with('-') && value != "-" => {
                return Err(format!("unknown option {value:?}\n\n{USAGE}"));
            }
            value => {
                if input.is_some() {
                    return Err(format!(
                        "unexpected positional argument {value:?}\n\n{USAGE}"
                    ));
                }
                input = Some(value.to_owned());
            }
        }
    }

    let input = input.expect("input is initialized from the first argument");
    let key_id = key_id.ok_or("--key-id is required")?;
    let key = match (key_hex, key_file) {
        (Some(_), Some(_)) => {
            return Err("--signing-key and --signing-key-file are mutually exclusive".into())
        }
        (Some(value), None) => KeyArgument::Hex(value),
        (None, Some(path)) => KeyArgument::File(path),
        (None, None) => return Err("one of --signing-key or --signing-key-file is required".into()),
    };
    Ok(Options {
        input,
        output,
        key_id,
        key,
        signed_at,
    })
}

fn read_input(input: &str) -> Result<Vec<u8>, String> {
    if input == "-" {
        return read_bounded(io::stdin().lock())
            .map_err(|error| format!("could not read stdin: {error}"));
    }
    let file = std::fs::File::open(input)
        .map_err(|error| format!("could not open input {input}: {error}"))?;
    read_bounded(file).map_err(|error| format!("could not read input {input}: {error}"))
}

fn read_key_file(path: &Path) -> Result<String, String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path)
            .map_err(|error| format!("could not inspect key file {}: {error}", path.display()))?
            .permissions()
            .mode();
        if mode & 0o077 != 0 {
            return Err(format!(
                "key file {} must not be group/world accessible (mode is {:o})",
                path.display(),
                mode & 0o777
            ));
        }
    }
    let file = std::fs::File::open(path)
        .map_err(|error| format!("could not open key file {}: {error}", path.display()))?;
    let bytes = read_bounded(file)
        .map_err(|error| format!("could not read key file {}: {error}", path.display()))?;
    String::from_utf8(bytes).map_err(|_| format!("key file {} is not UTF-8 hex", path.display()))
}

fn read_bounded(mut reader: impl Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .by_ref()
        .take(MAX_ARTIFACT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_ARTIFACT_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("input exceeds the {MAX_ARTIFACT_BYTES} byte limit"),
        ));
    }
    Ok(bytes)
}

/// Accept a 32-byte seed (64 hex characters) or a 64-byte secret key
/// (128 hex characters, seed followed by the matching public half).
fn parse_signing_key(encoded: &str) -> Result<[u8; 32], String> {
    let encoded = encoded.trim();
    match encoded.len() {
        64 => decode_hex(encoded)
            .map(|bytes| {
                let mut seed = [0u8; 32];
                seed.copy_from_slice(&bytes[..32]);
                seed
            })
            .ok_or_else(|| "signing key is not valid hex".to_owned()),
        128 => {
            let bytes =
                decode_hex(encoded).ok_or_else(|| "signing key is not valid hex".to_owned())?;
            let mut seed = [0u8; 32];
            seed.copy_from_slice(&bytes[..32]);
            if bytes[32..] != signing_public_key(&seed) {
                return Err("64-byte signing key public half does not match its seed".into());
            }
            Ok(seed)
        }
        _ => Err(
            "signing key must be a 32-byte seed (64 hex chars) or a 64-byte secret key (128 hex chars)"
                .into(),
        ),
    }
}

fn decode_hex(encoded: &str) -> Option<Vec<u8>> {
    if encoded.len() != 64 && encoded.len() != 128 {
        return None;
    }
    let mut bytes = Vec::with_capacity(encoded.len() / 2);
    let raw = encoded.as_bytes();
    for pair in (0..raw.len()).step_by(2) {
        let high = hex_nibble(raw[pair])?;
        let low = hex_nibble(raw[pair + 1])?;
        bytes.push((high << 4) | low);
    }
    Some(bytes)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = path.file_name().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "output path has no file name")
    })?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let mut temp_name = std::ffi::OsString::from(".");
    temp_name.push(file_name);
    temp_name.push(format!(".tmp-{}-{nonce}", std::process::id()));
    let temp = parent.join(temp_name);

    let write = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)
    })();
    if write.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    write
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_seed_and_rejects_bad_key_material() {
        let seed = [3u8; 32];
        let public = signing_public_key(&seed);
        let mut secret = Vec::from(seed);
        secret.extend_from_slice(&public);
        assert_eq!(parse_signing_key(&hex(&secret)).unwrap(), seed);
        assert_eq!(parse_signing_key(&hex(&seed)).unwrap(), seed);
        assert!(parse_signing_key("abcd").is_err());
        assert!(parse_signing_key(&"zz".repeat(64)).is_err());
        secret[32] ^= 1;
        assert!(parse_signing_key(&hex(&secret)).is_err());
    }

    #[test]
    fn writes_output_atomically() {
        let path = std::env::temp_dir().join(format!(
            "ozma-device-sign-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        write_atomic(&path, b"signed").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"signed");
        std::fs::remove_file(path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn key_file_requires_private_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let path = std::env::temp_dir().join(format!(
            "ozma-device-sign-key-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(&path, hex(&[3u8; 32])).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let error = read_key_file(&path).unwrap_err();
        assert!(error.contains("group/world accessible"), "{error}");

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(read_key_file(&path).unwrap(), hex(&[3u8; 32]));
        std::fs::remove_file(path).unwrap();
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }
}
