use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

#[derive(Debug)]
struct CliError(String);

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Error for CliError {}

type Res<T> = Result<T, Box<dyn Error>>;

fn fail<T>(msg: impl Into<String>) -> Res<T> {
    Err(Box::new(CliError(msg.into())))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    format!("{:x}", h.finalize())
}

fn sha256_file(path: &Path) -> Res<String> {
    Ok(sha256_hex(&fs::read(path)?))
}

fn run_checked(program: &str, args: &[&str], cwd: Option<&Path>) -> Res<Vec<u8>> {
    let mut cmd = Command::new(program);
    cmd.env_remove("CARGO_TARGET_DIR");
    cmd.args(args);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let output = cmd
        .output()
        .map_err(|e| CliError(format!("failed to launch {program}: {e}")))?;
    if !output.status.success() {
        return fail(format!(
            "{program} {} failed with {}:\n{}",
            args.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(output.stdout)
}

fn write_file(path: &Path, data: &[u8]) -> Res<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, data)?;
    Ok(())
}

fn write_json(path: &Path, value: &Value) -> Res<()> {
    let mut text = serde_json::to_string_pretty(value)?;
    text.push('\n');
    write_file(path, text.as_bytes())
}

fn copy_executable(from: &Path, to: &Path) -> Res<()> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(from, to)?;
    #[cfg(unix)]
    {
        let mode = fs::metadata(from)?.permissions().mode();
        fs::set_permissions(to, fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}

fn valid_crate_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

struct KernelSource {
    stem: String,
    source: Vec<u8>,
    source_pin: String,
}

fn discover_kernels(source_dir: &Path) -> Res<Vec<KernelSource>> {
    let mut kernels = Vec::new();
    for entry in fs::read_dir(source_dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = match path.file_name().and_then(|n| n.to_str()) {
            Some(name) => name,
            None => continue,
        };
        if !name.starts_with("kernel_") || !name.ends_with(".rs") {
            continue;
        }
        let stem = &name[..name.len() - 3];
        if !valid_crate_name(stem) {
            return fail(format!("invalid kernel crate name: {stem}"));
        }
        let source = fs::read(&path)?;
        let digest = stem.strip_prefix("kernel_").unwrap();
        if digest.len() == 64 && digest != sha256_hex(&source) {
            return fail(format!("component source identity changed: {stem}"));
        }
        let source_pin = sha256_hex(&source);
        kernels.push(KernelSource {
            stem: stem.to_owned(),
            source,
            source_pin,
        });
    }
    kernels.sort_by(|a, b| a.stem.cmp(&b.stem));
    for pair in kernels.windows(2) {
        if pair[0].stem == pair[1].stem {
            return fail(format!("duplicate kernel crate: {}", pair[0].stem));
        }
    }
    Ok(kernels)
}

fn extract_lock_field(block: &str, field: &str) -> Option<String> {
    let prefix = format!("{field} = \"");
    for line in block.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix(&prefix) {
            if let Some(value) = rest.strip_suffix('"') {
                return Some(value.to_owned());
            }
        }
    }
    None
}

fn lock_package(lock_text: &str, package: &str) -> Option<(String, String)> {
    for block in lock_text.split("[[package]]").skip(1) {
        if extract_lock_field(block, "name").as_deref() == Some(package) {
            let version = extract_lock_field(block, "version")?;
            let checksum = extract_lock_field(block, "checksum")?;
            return Some((version, checksum));
        }
    }
    None
}

struct WorkApp {
    root: PathBuf,
    lock_bytes: Vec<u8>,
    lock_pin: String,
    manifest_pin: String,
    serde_version: String,
    serde_checksum: String,
    serde_json_version: String,
    serde_json_checksum: String,
}

fn prepare_work_app(cache: &Path) -> Res<WorkApp> {
    let work = cache.join("functions").join("work").join("app");
    fs::create_dir_all(work.join("src"))?;
    let manifest = r#"[package]
name = "derived_worker"
version = "0.1.0"
edition = "2021"
publish = false

[workspace]

[[bin]]
name = "derived_worker"
path = "src/main.rs"

[dependencies]
serde_json = { version = "1", features = ["raw_value"] }
serde = "1"
"#;
    let manifest_path = work.join("Cargo.toml");
    if fs::read_to_string(&manifest_path).ok().as_deref() != Some(manifest) {
        write_file(&manifest_path, manifest.as_bytes())?;
    }
    let main_path = work.join("src").join("main.rs");
    if !main_path.exists() {
        write_file(&main_path, b"fn main() {}\n")?;
    }
    run_checked("cargo", &["generate-lockfile", "--offline"], Some(&work))?;
    let lock_bytes = fs::read(work.join("Cargo.lock"))?;
    let lock_text = String::from_utf8(lock_bytes.clone())?;
    let lock_pin = sha256_hex(&lock_bytes);
    let manifest_pin = sha256_hex(manifest.as_bytes());

    let (serde_json_version, serde_json_checksum) = lock_package(&lock_text, "serde_json")
        .ok_or_else(|| CliError("serde_json missing from Cargo.lock".into()))?;
    let (serde_version, serde_checksum) = lock_package(&lock_text, "serde")
        .ok_or_else(|| CliError("serde missing from Cargo.lock".into()))?;

    Ok(WorkApp {
        root: work,
        lock_bytes,
        lock_pin,
        manifest_pin,
        serde_version,
        serde_checksum,
        serde_json_version,
        serde_json_checksum,
    })
}

fn verify_kernel_entry(
    dir: &Path,
    expected: &Value,
    stem: &str,
    source_pin: &str,
) -> Option<String> {
    let meta_bytes = fs::read(dir.join("meta.json")).ok()?;
    let meta: Value = serde_json::from_slice(&meta_bytes).ok()?;
    let meta_obj = meta.as_object()?;
    for (key, value) in expected.as_object()? {
        if meta_obj.get(key) != Some(value) {
            return None;
        }
    }
    let source = fs::read(dir.join(format!("{stem}.rs"))).ok()?;
    if sha256_hex(&source) != source_pin {
        return None;
    }
    let artifact = fs::read(dir.join(format!("lib{stem}.rlib"))).ok()?;
    let artifact_pin = sha256_hex(&artifact);
    if meta["artifact"].as_str()? != artifact_pin {
        return None;
    }
    Some(artifact_pin)
}

fn build_kernel(dir: &Path, stem: &str, source: &[u8], expected: &Value) -> Res<String> {
    if dir.exists() {
        fs::remove_dir_all(dir)?;
    }
    fs::create_dir_all(dir)?;
    let source_name = format!("{stem}.rs");
    let artifact_name = format!("lib{stem}.rlib");
    write_file(&dir.join(&source_name), source)?;
    run_checked(
        "rustc",
        &[
            "--edition=2021",
            "--crate-type=rlib",
            "--crate-name",
            stem,
            "-O",
            &source_name,
            "-o",
            &artifact_name,
        ],
        Some(dir),
    )?;
    let artifact_pin = sha256_file(&dir.join(&artifact_name))?;
    let mut meta = expected.clone();
    meta["artifact"] = json!(artifact_pin);
    write_json(&dir.join("meta.json"), &meta)?;
    Ok(artifact_pin)
}

fn verify_main_entry(
    dir: &Path,
    expected: &Value,
    raw_main: &[u8],
    compiled_main: &[u8],
    lock_bytes: &[u8],
) -> Option<String> {
    let meta_bytes = fs::read(dir.join("meta.json")).ok()?;
    let meta: Value = serde_json::from_slice(&meta_bytes).ok()?;
    let meta_obj = meta.as_object()?;
    for (key, value) in expected.as_object()? {
        if meta_obj.get(key) != Some(value) {
            return None;
        }
    }
    if fs::read(dir.join("main.rs")).ok()? != raw_main {
        return None;
    }
    if fs::read(dir.join("compiled_main.rs")).ok()? != compiled_main {
        return None;
    }
    if fs::read(dir.join("Cargo.lock")).ok()? != lock_bytes {
        return None;
    }
    let binary = dir.join("derived_worker");
    let artifact_pin = sha256_file(&binary).ok()?;
    if meta["artifact"].as_str()? != artifact_pin {
        return None;
    }
    Some(artifact_pin)
}

fn run_with(source_arg: &Path, cache_arg: &Path) -> Res<Value> {
    if !source_arg.is_dir() {
        return fail(format!(
            "source directory does not exist: {}",
            source_arg.display()
        ));
    }
    fs::create_dir_all(cache_arg)?;
    let cache = fs::canonicalize(cache_arg)?;
    let lock_file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(cache.join(".build.lock"))?;
    lock_file.lock()?;

    let raw_main = fs::read(source_arg.join("main.rs"))
        .map_err(|e| CliError(format!("failed to read main.rs: {e}")))?;
    let raw_main_pin = sha256_hex(&raw_main);
    let kernels = discover_kernels(source_arg)?;
    let manifest = source_arg.join("components.json");
    if manifest.try_exists()? || kernels.iter().any(|k| k.stem.len() == 71) {
        let catalog: Value = serde_json::from_slice(&fs::read(manifest)?)?;
        let mut sources = BTreeMap::from([("main", raw_main_pin.as_str())]);
        for k in &kernels {
            sources.insert(&k.stem, &k.source_pin);
        }
        if catalog["schema"] != "ozma.shared/1" || catalog["sources"] != json!(sources) {
            return fail("incomplete or changed generated component set");
        }
    }

    let rustc_output = run_checked("rustc", &["--version", "--verbose"], None)?;
    let cargo_output = run_checked("cargo", &["--version"], None)?;
    let rustc_version = String::from_utf8(rustc_output.clone())?;
    let cargo_version = String::from_utf8(cargo_output.clone())?;
    let compiler_pin = sha256_hex(&rustc_output);
    let cargo_pin = sha256_hex(&cargo_output);
    let rustc_version_trimmed = rustc_version.trim().to_owned();

    let work = prepare_work_app(&cache)?;

    let mut rebuilt: Vec<String> = Vec::new();
    let mut reused: Vec<String> = Vec::new();
    let mut kernel_pins: BTreeMap<String, String> = BTreeMap::new();
    let mut kernel_paths: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut any_kernel_rebuilt = false;

    for kernel in &kernels {
        let key = sha256_hex(
            format!(
                "functions-kernel-v1\0{}\0{}\0{}\0edition2021\0rlib\0-O",
                kernel.stem, kernel.source_pin, compiler_pin
            )
            .as_bytes(),
        );
        let dir = cache
            .join("functions")
            .join("kernels")
            .join(&kernel.stem)
            .join(&key);
        let expected = json!({
            "kind": "kernel",
            "stem": kernel.stem,
            "crate_name": kernel.stem,
            "source_pin": kernel.source_pin,
            "compiler": compiler_pin,
            "rustc_version": rustc_version_trimmed,
            "key": key,
        });
        let artifact_pin = if let Some(pin) =
            verify_kernel_entry(&dir, &expected, &kernel.stem, &kernel.source_pin)
        {
            reused.push(kernel.stem.clone());
            pin
        } else {
            let pin = build_kernel(&dir, &kernel.stem, &kernel.source, &expected)?;
            rebuilt.push(kernel.stem.clone());
            any_kernel_rebuilt = true;
            pin
        };
        kernel_pins.insert(kernel.stem.clone(), artifact_pin);
        kernel_paths.insert(
            kernel.stem.clone(),
            dir.join(format!("lib{}.rlib", kernel.stem)),
        );
    }

    let kernel_desc = kernel_pins
        .iter()
        .map(|(stem, pin)| format!("{stem}={pin}"))
        .collect::<Vec<_>>()
        .join(",");
    let header = format!(
        "// functions pins: compiler={} cargo={} dependency={} manifest={} serde={} serde_json={} kernels={}\n",
        compiler_pin,
        cargo_pin,
        work.lock_pin,
        work.manifest_pin,
        work.serde_version,
        work.serde_json_version,
        kernel_desc
    );
    let mut compiled_main = header.into_bytes();
    compiled_main.extend_from_slice(&raw_main);
    let compiled_main_pin = sha256_hex(&compiled_main);

    let mut kernel_key_parts = Vec::new();
    for (stem, pin) in &kernel_pins {
        kernel_key_parts.push(format!("{stem}={pin}"));
    }
    let main_key = sha256_hex(
        format!(
            "functions-main-v1\0{}\0{}\0{}\0{}\0{}\0{}\0serde={}:{}\0serde_json={}:{}\0{}",
            raw_main_pin,
            compiled_main_pin,
            compiler_pin,
            cargo_pin,
            work.lock_pin,
            work.manifest_pin,
            work.serde_version,
            work.serde_checksum,
            work.serde_json_version,
            work.serde_json_checksum,
            kernel_key_parts.join(",")
        )
        .as_bytes(),
    );
    let main_dir = cache.join("functions").join("main").join(&main_key);
    let binary_path = main_dir.join("derived_worker");
    let expected_main = json!({
        "kind": "main",
        "main_source": raw_main_pin,
        "compiled_source": compiled_main_pin,
        "compiler": compiler_pin,
        "cargo": cargo_pin,
        "dependency": work.lock_pin,
        "manifest": work.manifest_pin,
        "serde_version": work.serde_version,
        "serde_checksum": work.serde_checksum,
        "serde_json_version": work.serde_json_version,
        "serde_json_checksum": work.serde_json_checksum,
        "kernels": kernel_pins,
        "key": main_key,
        "rustc_version": rustc_version_trimmed,
        "cargo_version": cargo_version.trim(),
    });

    let main_artifact_pin = if !any_kernel_rebuilt {
        if let Some(pin) = verify_main_entry(
            &main_dir,
            &expected_main,
            &raw_main,
            &compiled_main,
            &work.lock_bytes,
        ) {
            reused.push("main".to_owned());
            pin
        } else {
            let pin = build_main(
                &main_dir,
                &work,
                &compiled_main,
                &raw_main,
                &expected_main,
                &kernel_paths,
            )?;
            rebuilt.push("main".to_owned());
            pin
        }
    } else {
        let pin = build_main(
            &main_dir,
            &work,
            &compiled_main,
            &raw_main,
            &expected_main,
            &kernel_paths,
        )?;
        rebuilt.push("main".to_owned());
        pin
    };

    let binary_absolute = fs::canonicalize(&binary_path)?;
    if !binary_absolute.is_absolute() {
        return fail("cached binary path is not absolute");
    }

    let mut pins = serde_json::Map::new();
    for (stem, pin) in kernel_pins {
        pins.insert(stem, Value::String(pin));
    }
    pins.insert("main".to_owned(), Value::String(main_artifact_pin));

    Ok(json!({
        "binary": binary_absolute.to_string_lossy(),
        "rebuilt": rebuilt,
        "reused": reused,
        "pins": pins,
    }))
}

fn build_main(
    main_dir: &Path,
    work: &WorkApp,
    compiled_main: &[u8],
    raw_main: &[u8],
    expected: &Value,
    kernel_paths: &BTreeMap<String, PathBuf>,
) -> Res<String> {
    if main_dir.exists() {
        fs::remove_dir_all(main_dir)?;
    }
    fs::create_dir_all(main_dir)?;
    let work_main = work.root.join("src").join("main.rs");
    write_file(&work_main, compiled_main)?;
    let target_binary = work
        .root
        .join("target")
        .join("release")
        .join("derived_worker");
    if target_binary.exists() {
        fs::remove_file(&target_binary)?;
    }
    let mut cargo_args: Vec<String> = vec![
        "rustc".to_owned(),
        "--offline".to_owned(),
        "--locked".to_owned(),
        "--release".to_owned(),
        "--bin".to_owned(),
        "derived_worker".to_owned(),
        "--".to_owned(),
    ];
    for (stem, path) in kernel_paths {
        cargo_args.push("--extern".to_owned());
        cargo_args.push(format!("{stem}={}", path.to_string_lossy()));
    }
    let cargo_refs: Vec<&str> = cargo_args.iter().map(String::as_str).collect();
    run_checked("cargo", &cargo_refs, Some(&work.root))?;
    if !target_binary.exists() {
        return fail("cargo did not produce derived_worker");
    }
    let binary_path = main_dir.join("derived_worker");
    copy_executable(&target_binary, &binary_path)?;
    write_file(&main_dir.join("main.rs"), raw_main)?;
    write_file(&main_dir.join("compiled_main.rs"), compiled_main)?;
    write_file(&main_dir.join("Cargo.lock"), &work.lock_bytes)?;
    let artifact_pin = sha256_file(&binary_path)?;
    let mut meta = expected.clone();
    meta["artifact"] = json!(artifact_pin);
    write_json(&main_dir.join("meta.json"), &meta)?;
    Ok(artifact_pin)
}

fn run() -> Res<Value> {
    let mut args = std::env::args_os().skip(1);
    let source =
        PathBuf::from(args.next().ok_or_else(|| {
            CliError("usage: functions <source-directory> <cache-directory>".into())
        })?);
    let cache =
        PathBuf::from(args.next().ok_or_else(|| {
            CliError("usage: functions <source-directory> <cache-directory>".into())
        })?);
    if args.next().is_some() {
        return fail("usage: functions <source-directory> <cache-directory>");
    }
    run_with(&source, &cache)
}

fn main() {
    match run() {
        Ok(value) => match serde_json::to_string(&value) {
            Ok(text) => println!("{text}"),
            Err(e) => {
                eprintln!("functions: failed to encode JSON: {e}");
                std::process::exit(1);
            }
        },
        Err(e) => {
            eprintln!("functions: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_valid_crate_names() {
        assert!(valid_crate_name("kernel_alpha"));
        assert!(valid_crate_name("_kernel1"));
        assert!(!valid_crate_name("kernel-a"));
        assert!(!valid_crate_name("1kernel"));
        assert!(!valid_crate_name(""));
    }

    #[test]
    fn lock_package_extracts_version_and_checksum() {
        let lock = r#"[[package]]
name = "serde"
version = "1.0.1"
checksum = "abc"

[[package]]
name = "serde_json"
version = "1.0.2"
checksum = "def"
"#;
        assert_eq!(
            lock_package(lock, "serde"),
            Some(("1.0.1".into(), "abc".into()))
        );
        assert_eq!(
            lock_package(lock, "serde_json"),
            Some(("1.0.2".into(), "def".into()))
        );
        assert_eq!(lock_package(lock, "missing"), None);
    }
}
