use serde_json::{json, Value};
use sha2::{Digest, Sha256};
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

// The generated runtime already exports the whole application-facing API.
// Only the numeric guard constant is shared with the JSON framing adapter.
fn make_runtime_public(src: &str) -> String {
    src.replace("\nconst SAFE_MAX: i64 =", "\npub const SAFE_MAX: i64 =")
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

fn prepare_work_app(cache: &Path) -> Res<(PathBuf, String, String, String)> {
    let work = cache.join("work").join("app");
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
serde_json = "1"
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
    let lock_path = work.join("Cargo.lock");
    let lock_bytes = fs::read(&lock_path)?;
    let lock_text = String::from_utf8(lock_bytes.clone())?;
    let lock_pin = sha256_hex(&lock_bytes);

    let mut serde_version = None;
    let mut serde_checksum = None;
    for block in lock_text.split("[[package]]").skip(1) {
        let name = extract_lock_field(block, "name");
        if name.as_deref() == Some("serde_json") {
            serde_version = extract_lock_field(block, "version");
            serde_checksum = extract_lock_field(block, "checksum");
            break;
        }
    }
    let version =
        serde_version.ok_or_else(|| CliError("serde_json missing from Cargo.lock".into()))?;
    let checksum = serde_checksum.ok_or_else(|| CliError("serde_json checksum missing".into()))?;
    Ok((work, lock_pin, version, checksum))
}

fn verify_runtime_entry(
    dir: &Path,
    runtime_content_pin: &str,
    compiled_source_pin: &str,
    compiler_pin: &str,
) -> Option<String> {
    let meta_bytes = fs::read(dir.join("meta.json")).ok()?;
    let meta: Value = serde_json::from_slice(&meta_bytes).ok()?;
    if meta["runtime_content"].as_str()? != runtime_content_pin
        || meta["compiled_source"].as_str()? != compiled_source_pin
        || meta["compiler"].as_str()? != compiler_pin
        || meta["crate_name"].as_str()? != "runtime_pack"
    {
        return None;
    }
    let source = fs::read(dir.join("runtime.rs")).ok()?;
    if sha256_hex(&source) != compiled_source_pin {
        return None;
    }
    let rlib = dir.join("libruntime_pack.rlib");
    let artifact_pin = sha256_file(&rlib).ok()?;
    if meta["runtime_artifact"].as_str()? != artifact_pin {
        return None;
    }
    Some(artifact_pin)
}

fn verify_app_entry(
    dir: &Path,
    app_content_pin: &str,
    compiled_source_pin: &str,
    (runtime_key, runtime_artifact_pin): (&str, &str),
    compiler_pin: &str,
    cargo_pin: &str,
    dependency_pin: &str,
) -> Option<String> {
    let meta_bytes = fs::read(dir.join("meta.json")).ok()?;
    let meta: Value = serde_json::from_slice(&meta_bytes).ok()?;
    if meta["application_content"].as_str()? != app_content_pin
        || meta["compiled_source"].as_str()? != compiled_source_pin
        || meta["runtime_key"].as_str()? != runtime_key
        || meta["runtime_artifact"].as_str()? != runtime_artifact_pin
        || meta["compiler"].as_str()? != compiler_pin
        || meta["cargo"].as_str()? != cargo_pin
        || meta["dependency"].as_str()? != dependency_pin
    {
        return None;
    }
    let source = fs::read(dir.join("app.rs")).ok()?;
    if sha256_hex(&source) != compiled_source_pin {
        return None;
    }
    let lock = fs::read(dir.join("Cargo.lock")).ok()?;
    if sha256_hex(&lock) != dependency_pin {
        return None;
    }
    let binary = dir.join("derived_worker");
    let artifact_pin = sha256_file(&binary).ok()?;
    if meta["application_artifact"].as_str()? != artifact_pin {
        return None;
    }
    Some(artifact_pin)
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

fn run() -> Res<Value> {
    let mut args = std::env::args_os().skip(1);
    let worker_path = PathBuf::from(args.next().ok_or_else(|| {
        CliError("usage: subpacks <generated-worker.rs> <cache-directory>".into())
    })?);
    let cache_arg = PathBuf::from(args.next().ok_or_else(|| {
        CliError("usage: subpacks <generated-worker.rs> <cache-directory>".into())
    })?);
    if args.next().is_some() {
        return fail("usage: subpacks <generated-worker.rs> <cache-directory>");
    }

    fs::create_dir_all(&cache_arg)?;
    let cache = fs::canonicalize(&cache_arg)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(cache.join(".build.lock"))?;
    lock.lock()?;

    let worker_text = fs::read_to_string(&worker_path)?;
    let marker = "thread_local!";
    let split_at = worker_text
        .find(marker)
        .ok_or_else(|| CliError("worker missing thread_local! application marker".into()))?;
    let raw_runtime = &worker_text[..split_at];
    let raw_app = &worker_text[split_at..];

    let runtime_content_pin = sha256_hex(raw_runtime.as_bytes());
    let runtime_source = make_runtime_public(raw_runtime);
    let compiled_runtime_pin = sha256_hex(runtime_source.as_bytes());

    let rustc_output = run_checked("rustc", &["--version", "--verbose"], None)?;
    let cargo_output = run_checked("cargo", &["--version"], None)?;
    let rustc_version = String::from_utf8(rustc_output.clone())?;
    let cargo_version = String::from_utf8(cargo_output.clone())?;
    let compiler_pin = sha256_hex(&rustc_output);
    let cargo_pin = sha256_hex(&cargo_output);

    let (work_app, dependency_pin, serde_version, serde_checksum) = prepare_work_app(&cache)?;

    let runtime_key = sha256_hex(
        format!(
            "subpacks-runtime-v1\0{}\0{}\0{}\0runtime_pack\0edition2021\0-O",
            runtime_content_pin, compiled_runtime_pin, compiler_pin
        )
        .as_bytes(),
    );
    let runtime_dir = cache.join("runtime").join(&runtime_key);
    let rlib_path = runtime_dir.join("libruntime_pack.rlib");

    let mut rebuilt: Vec<&str> = Vec::new();
    let mut reused: Vec<&str> = Vec::new();

    let runtime_artifact_pin = if let Some(pin) = verify_runtime_entry(
        &runtime_dir,
        &runtime_content_pin,
        &compiled_runtime_pin,
        &compiler_pin,
    ) {
        reused.push("runtime");
        pin
    } else {
        if runtime_dir.exists() {
            fs::remove_dir_all(&runtime_dir)?;
        }
        fs::create_dir_all(&runtime_dir)?;
        write_file(&runtime_dir.join("runtime.rs"), runtime_source.as_bytes())?;
        run_checked(
            "rustc",
            &[
                "--edition=2021",
                "--crate-type=rlib",
                "--crate-name",
                "runtime_pack",
                "-O",
                "runtime.rs",
                "-o",
                "libruntime_pack.rlib",
            ],
            Some(&runtime_dir),
        )?;
        let pin = sha256_file(&rlib_path)?;
        write_json(
            &runtime_dir.join("meta.json"),
            &json!({
                "kind": "runtime",
                "runtime_content": runtime_content_pin,
                "compiled_source": compiled_runtime_pin,
                "compiler": compiler_pin,
                "crate_name": "runtime_pack",
                "runtime_artifact": pin,
            }),
        )?;
        rebuilt.push("runtime");
        pin
    };

    let app_content_pin = sha256_hex(raw_app.as_bytes());
    let mut app_source = String::new();
    app_source.push_str(
        "#![allow(unused_mut,unused_assignments,unused_variables,unreachable_code,dead_code)]\n",
    );
    app_source.push_str("use runtime_pack::*;\n");
    app_source.push_str(&format!(
        "// subpacks pins: runtime={} dependency={} compiler={} cargo={}\n",
        runtime_key, dependency_pin, compiler_pin, cargo_pin
    ));
    app_source.push_str(raw_app);
    let compiled_app_pin = sha256_hex(app_source.as_bytes());

    let app_key = sha256_hex(
        format!(
            "subpacks-application-v1\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0serde_json={}\0{}",
            app_content_pin,
            compiled_app_pin,
            runtime_key,
            runtime_artifact_pin,
            compiler_pin,
            cargo_pin,
            dependency_pin,
            serde_version,
            serde_checksum
        )
        .as_bytes(),
    );
    let app_dir = cache.join("application").join(&app_key);
    let binary_path = app_dir.join("derived_worker");

    let application_artifact_pin = if let Some(pin) = verify_app_entry(
        &app_dir,
        &app_content_pin,
        &compiled_app_pin,
        (&runtime_key, &runtime_artifact_pin),
        &compiler_pin,
        &cargo_pin,
        &dependency_pin,
    ) {
        reused.push("application");
        pin
    } else {
        if app_dir.exists() {
            fs::remove_dir_all(&app_dir)?;
        }
        fs::create_dir_all(&app_dir)?;
        write_file(&work_app.join("src").join("main.rs"), app_source.as_bytes())?;
        let target_binary = work_app
            .join("target")
            .join("release")
            .join("derived_worker");
        if target_binary.exists() {
            fs::remove_file(&target_binary)?;
        }
        let extern_arg = format!("runtime_pack={}", rlib_path.to_string_lossy());
        run_checked(
            "cargo",
            &[
                "rustc",
                "--offline",
                "--locked",
                "--release",
                "--bin",
                "derived_worker",
                "--",
                "--extern",
                &extern_arg,
            ],
            Some(&work_app),
        )?;
        if !target_binary.exists() {
            return fail("cargo did not produce derived_worker");
        }
        copy_executable(&target_binary, &binary_path)?;
        write_file(&app_dir.join("app.rs"), app_source.as_bytes())?;
        write_file(
            &app_dir.join("Cargo.lock"),
            &fs::read(work_app.join("Cargo.lock"))?,
        )?;
        let pin = sha256_file(&binary_path)?;
        write_json(
            &app_dir.join("meta.json"),
            &json!({
                "kind": "application",
                "application_content": app_content_pin,
                "compiled_source": compiled_app_pin,
                "runtime_key": runtime_key,
                "runtime_artifact": runtime_artifact_pin,
                "compiler": compiler_pin,
                "cargo": cargo_pin,
                "dependency": dependency_pin,
                "application_artifact": pin,
            }),
        )?;
        rebuilt.push("application");
        pin
    };

    let binary_absolute = fs::canonicalize(&binary_path)?;
    if !binary_absolute.is_absolute() {
        return fail("cached binary path is not absolute");
    }

    Ok(json!({
        "binary": binary_absolute.to_string_lossy(),
        "rebuilt": rebuilt,
        "reused": reused,
        "pins": {
            "runtime": runtime_content_pin,
            "application": app_content_pin,
            "compiled_runtime_source": compiled_runtime_pin,
            "compiled_application_source": compiled_app_pin,
            "compiler": compiler_pin,
            "cargo": cargo_pin,
            "dependency": dependency_pin,
            "runtime_artifact": runtime_artifact_pin,
            "application_artifact": application_artifact_pin,
            "runtime_key": runtime_key,
            "application_key": app_key,
            "serde_json": serde_version,
            "serde_json_checksum": serde_checksum,
            "rustc_version": rustc_version.trim(),
            "cargo_version": cargo_version.trim(),
        }
    }))
}

fn main() {
    match run() {
        Ok(value) => match serde_json::to_string(&value) {
            Ok(text) => println!("{text}"),
            Err(e) => {
                eprintln!("subpacks: failed to encode JSON: {e}");
                std::process::exit(1);
            }
        },
        Err(e) => {
            eprintln!("subpacks: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("subpacks-test-{}-{}", std::process::id(), id));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_entry(
        dir: &Path,
        meta: Value,
        source_name: &str,
        source: &[u8],
        artifact_name: &str,
        artifact: &[u8],
    ) {
        write_json(&dir.join("meta.json"), &meta).unwrap();
        fs::write(dir.join(source_name), source).unwrap();
        fs::write(dir.join(artifact_name), artifact).unwrap();
    }

    fn runtime_fixture(root: &Path) -> (PathBuf, String, String, String, String) {
        let dir = root.join("runtime-entry");
        fs::create_dir_all(&dir).unwrap();
        let runtime_content_pin = sha256_hex(b"raw runtime");
        let compiled_source_pin = sha256_hex(b"pub const SAFE_MAX: i64 = 1;\n");
        let compiler_pin = sha256_hex(b"rustc");
        let artifact_pin = sha256_hex(b"rlib bytes");
        let meta = json!({
            "kind": "runtime",
            "runtime_content": runtime_content_pin,
            "compiled_source": compiled_source_pin,
            "compiler": compiler_pin,
            "crate_name": "runtime_pack",
            "runtime_artifact": artifact_pin,
        });
        write_entry(
            &dir,
            meta,
            "runtime.rs",
            b"pub const SAFE_MAX: i64 = 1;\n",
            "libruntime_pack.rlib",
            b"rlib bytes",
        );
        (
            dir,
            runtime_content_pin,
            compiled_source_pin,
            compiler_pin,
            artifact_pin,
        )
    }

    fn app_fixture(
        root: &Path,
        runtime_key: &str,
        runtime_artifact_pin: &str,
    ) -> (PathBuf, String, String, String, String, String) {
        let dir = root.join("app-entry");
        fs::create_dir_all(&dir).unwrap();
        let app_content_pin = sha256_hex(b"raw app");
        let compiled_source_pin = sha256_hex(b"fn main() {}\n");
        let compiler_pin = sha256_hex(b"rustc");
        let cargo_pin = sha256_hex(b"cargo");
        let dependency_pin = sha256_hex(b"lock bytes");
        let artifact_pin = sha256_hex(b"binary bytes");
        let meta = json!({
            "kind": "application",
            "application_content": app_content_pin,
            "compiled_source": compiled_source_pin,
            "runtime_key": runtime_key,
            "runtime_artifact": runtime_artifact_pin,
            "compiler": compiler_pin,
            "cargo": cargo_pin,
            "dependency": dependency_pin,
            "application_artifact": artifact_pin,
        });
        write_entry(
            &dir,
            meta,
            "app.rs",
            b"fn main() {}\n",
            "derived_worker",
            b"binary bytes",
        );
        fs::write(dir.join("Cargo.lock"), b"lock bytes").unwrap();
        (
            dir,
            app_content_pin,
            compiled_source_pin,
            compiler_pin,
            cargo_pin,
            dependency_pin,
        )
    }

    #[test]
    fn verify_runtime_accepts_valid_entry() {
        let root = TempDir::new();
        let (dir, content, source, compiler, artifact) = runtime_fixture(&root.0);
        assert_eq!(
            verify_runtime_entry(&dir, &content, &source, &compiler),
            Some(artifact)
        );
    }

    #[test]
    fn verify_runtime_rejects_tampered_source() {
        let root = TempDir::new();
        let (dir, content, source, compiler, _) = runtime_fixture(&root.0);
        fs::write(dir.join("runtime.rs"), b"pub const SAFE_MAX: i64 = 0;\n").unwrap();
        assert_eq!(
            verify_runtime_entry(&dir, &content, &source, &compiler),
            None
        );
    }

    #[test]
    fn verify_runtime_rejects_tampered_artifact() {
        let root = TempDir::new();
        let (dir, content, source, compiler, _) = runtime_fixture(&root.0);
        fs::write(dir.join("libruntime_pack.rlib"), b"tampered rlib").unwrap();
        assert_eq!(
            verify_runtime_entry(&dir, &content, &source, &compiler),
            None
        );
    }

    #[test]
    fn verify_runtime_rejects_missing_meta() {
        let root = TempDir::new();
        let (dir, content, source, compiler, _) = runtime_fixture(&root.0);
        fs::remove_file(dir.join("meta.json")).unwrap();
        assert_eq!(
            verify_runtime_entry(&dir, &content, &source, &compiler),
            None
        );
    }

    #[test]
    fn verify_app_accepts_valid_entry() {
        let root = TempDir::new();
        let (dir, content, source, compiler, cargo, dependency) =
            app_fixture(&root.0, "runtime-key", "runtime-artifact");
        assert_eq!(
            verify_app_entry(
                &dir,
                &content,
                &source,
                ("runtime-key", "runtime-artifact"),
                &compiler,
                &cargo,
                &dependency,
            ),
            Some(sha256_hex(b"binary bytes"))
        );
    }

    #[test]
    fn verify_app_rejects_tampered_source() {
        let root = TempDir::new();
        let (dir, content, source, compiler, cargo, dependency) =
            app_fixture(&root.0, "runtime-key", "runtime-artifact");
        fs::write(dir.join("app.rs"), b"fn main() { tampered(); }\n").unwrap();
        assert_eq!(
            verify_app_entry(
                &dir,
                &content,
                &source,
                ("runtime-key", "runtime-artifact"),
                &compiler,
                &cargo,
                &dependency,
            ),
            None
        );
    }

    #[test]
    fn verify_app_rejects_tampered_lockfile() {
        let root = TempDir::new();
        let (dir, content, source, compiler, cargo, dependency) =
            app_fixture(&root.0, "runtime-key", "runtime-artifact");
        fs::write(dir.join("Cargo.lock"), b"tampered lock bytes").unwrap();
        assert_eq!(
            verify_app_entry(
                &dir,
                &content,
                &source,
                ("runtime-key", "runtime-artifact"),
                &compiler,
                &cargo,
                &dependency,
            ),
            None
        );
    }

    #[test]
    fn verify_app_rejects_tampered_artifact() {
        let root = TempDir::new();
        let (dir, content, source, compiler, cargo, dependency) =
            app_fixture(&root.0, "runtime-key", "runtime-artifact");
        fs::write(dir.join("derived_worker"), b"tampered binary").unwrap();
        assert_eq!(
            verify_app_entry(
                &dir,
                &content,
                &source,
                ("runtime-key", "runtime-artifact"),
                &compiler,
                &cargo,
                &dependency,
            ),
            None
        );
    }

    #[test]
    fn verify_app_rejects_wrong_runtime_artifact() {
        let root = TempDir::new();
        let (dir, content, source, compiler, cargo, dependency) =
            app_fixture(&root.0, "runtime-key", "runtime-artifact");
        assert_eq!(
            verify_app_entry(
                &dir,
                &content,
                &source,
                ("runtime-key", "other-runtime-artifact"),
                &compiler,
                &cargo,
                &dependency,
            ),
            None
        );
    }
}
