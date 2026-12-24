// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Verifies pinned SDK copy, media declarations and I5 vector digests.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const SDK_COMMIT: &str = "ac4f7cd7e59e2b2618de3bbd8f42f87f1bab5144";

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn script_path() -> PathBuf {
    manifest_dir().join("tests/verify_provenance.py")
}

fn run_script_with_env(script: &Path, env: Option<&OsStr>) -> Output {
    let mut command = Command::new("python3");
    command.arg(script);
    match env {
        Some(value) => {
            command.env("OZMA_SDK_COHERENCE", value);
        }
        None => {
            command.env_remove("OZMA_SDK_COHERENCE");
        }
    }
    command
        .output()
        .expect("execute verify_provenance.py with python3")
}

fn assert_success(output: &Output, label: &str) {
    assert!(
        output.status.success(),
        "{label} failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let base = if Path::new("/tmp/opencode").is_dir() {
            PathBuf::from("/tmp/opencode")
        } else {
            std::env::temp_dir()
        };
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let path = base.join(format!(
            "ozma-qual-provenance-{label}-{}-{nanos}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir_all(&path).expect("create temporary test directory");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn copy_file(source: &Path, destination: &Path) {
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent).expect("create copy destination parent");
    }
    fs::copy(source, destination).unwrap_or_else(|error| {
        panic!(
            "copy {} -> {}: {error}",
            source.display(),
            destination.display()
        )
    });
}

fn copy_dir(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).expect("create copied directory");
    for entry in fs::read_dir(source).expect("read copied directory") {
        let entry = entry.expect("read copied directory entry");
        let target = destination.join(entry.file_name());
        if entry.file_type().expect("entry file type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            copy_file(&entry.path(), &target);
        }
    }
}

/// Build a disposable standalone checkout containing only the local pinned
/// qualification and parent inputs, with no sibling SDK checkout.
fn build_minimal_repo(temp: &TempDir) -> PathBuf {
    let qualification = manifest_dir();
    let parent = qualification.parent().expect("qualification parent");
    let repo = parent.parent().expect("repository checkout");

    let tree_repo = temp.path().join("repo");
    let tree_parent = tree_repo.join("ozma-media-intent");
    let tree_qualification = tree_parent.join("qualification");

    copy_file(
        &qualification.join("tests/verify_provenance.py"),
        &tree_qualification.join("tests/verify_provenance.py"),
    );
    copy_dir(
        &qualification.join("sdk"),
        &tree_qualification.join("sdk"),
    );
    copy_file(
        &qualification.join("src/lib.rs"),
        &tree_qualification.join("src/lib.rs"),
    );
    copy_file(
        &qualification.join("Cargo.toml"),
        &tree_qualification.join("Cargo.toml"),
    );
    copy_file(
        &parent.join("Cargo.lock"),
        &tree_parent.join("Cargo.lock"),
    );
    copy_dir(&parent.join("spec"), &tree_parent.join("spec"));
    let vectors = Path::new("docs/media-migration/i5-readiness-vectors.json");
    copy_file(&repo.join(vectors), &tree_repo.join(vectors));

    tree_qualification.join("tests/verify_provenance.py")
}

fn sdk_commit_available(checkout: &Path) -> bool {
    checkout.is_dir()
        && Command::new("git")
            .arg("-C")
            .arg(checkout)
            .args(["cat-file", "-e", &format!("{SDK_COMMIT}^{{commit}}")])
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
}

fn find_sdk_source() -> Option<PathBuf> {
    if let Some(raw) = std::env::var_os("OZMA_SDK_COHERENCE") {
        if !raw.is_empty() {
            let checkout = PathBuf::from(raw);
            if sdk_commit_available(&checkout) {
                return Some(checkout);
            }
        }
    }
    let qualification = manifest_dir();
    let sibling = qualification
        .parent()?
        .parent()?
        .parent()?
        .join("ozma-sdk-coherence");
    sdk_commit_available(&sibling).then_some(sibling)
}

fn run_git_checked(checkout: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(checkout)
        .args(args)
        .output()
        .expect("execute git");
    assert!(
        output.status.success(),
        "git -C {} {:?} failed\nstdout:\n{}\nstderr:\n{}",
        checkout.display(),
        args,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Create a checkout whose HEAD is detached and which has no `main` branch,
/// containing only the pinned SDK commit fetched from `source`.
fn create_detached_checkout(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).expect("create detached checkout directory");
    run_git_checked(destination, &["init", "-q"]);
    let source_text = source.to_string_lossy().into_owned();
    run_git_checked(
        destination,
        &[
            "fetch",
            "--no-tags",
            "--depth=1",
            &source_text,
            SDK_COMMIT,
        ],
    );
    run_git_checked(destination, &["checkout", "--detach", "FETCH_HEAD"]);

    let symbolic = Command::new("git")
        .arg("-C")
        .arg(destination)
        .args(["symbolic-ref", "-q", "HEAD"])
        .output()
        .expect("read detached HEAD symbolic ref");
    assert!(
        !symbolic.status.success(),
        "temporary SDK checkout unexpectedly has a symbolic HEAD"
    );
    let main = Command::new("git")
        .arg("-C")
        .arg(destination)
        .args(["rev-parse", "--verify", "main"])
        .output()
        .expect("check for main branch");
    assert!(
        !main.status.success(),
        "temporary detached SDK checkout unexpectedly has a main branch"
    );
}

#[test]
fn pinned_sdk_media_and_i5_inputs_match_provenance() {
    let output = Command::new("python3")
        .arg(script_path())
        .output()
        .expect("execute verify_provenance.py with python3");
    assert_success(&output, "provenance check");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("provenance ok"), "{stdout}");
}

#[test]
fn provenance_offline_without_sdk_checkout_verifies_all_pins() {
    let temp = TempDir::new("offline");
    let script = build_minimal_repo(&temp);
    assert!(!temp.path().join("ozma-sdk-coherence").exists());

    let output = run_script_with_env(&script, None);
    assert_success(&output, "offline provenance check");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("verified offline"), "{stdout}");
    assert!(stdout.contains("all pinned media declarations"), "{stdout}");
}

#[test]
fn provenance_explicit_missing_or_invalid_checkout_fails_closed() {
    let temp = TempDir::new("explicit-missing");
    let missing = temp.path().join("missing-sdk");
    let output = run_script_with_env(&script_path(), Some(missing.as_os_str()));
    assert!(
        !output.status.success(),
        "missing explicit checkout unexpectedly passed: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("OZMA_SDK_COHERENCE"), "{stderr}");
    assert!(stderr.contains("does not exist"), "{stderr}");

    let output = run_script_with_env(&script_path(), Some(OsStr::new("")));
    assert!(!output.status.success(), "empty explicit checkout passed");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("empty"), "{stderr}");

    let not_git = temp.path().join("not-a-checkout");
    fs::create_dir_all(&not_git).expect("create non-git directory");
    let output = run_script_with_env(&script_path(), Some(not_git.as_os_str()));
    assert!(!output.status.success(), "non-git explicit checkout passed");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("not a git checkout"), "{stderr}");
}

#[test]
fn provenance_explicit_detached_checkout_without_main_passes() {
    let Some(source) = find_sdk_source() else {
        eprintln!("no local SDK checkout with pinned commit; detached explicit test skipped");
        return;
    };
    let temp = TempDir::new("detached-explicit");
    let detached = temp.path().join("sdk-detached");
    create_detached_checkout(&source, &detached);

    let output = run_script_with_env(&script_path(), Some(detached.as_os_str()));
    assert_success(&output, "detached explicit provenance check");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("git show matches local copy"), "{stdout}");
}

#[test]
fn provenance_auto_detects_existing_detached_sibling_when_env_absent() {
    let Some(source) = find_sdk_source() else {
        eprintln!("no local SDK checkout with pinned commit; auto-sibling test skipped");
        return;
    };
    let temp = TempDir::new("auto-sibling");
    let script = build_minimal_repo(&temp);
    let sibling = temp.path().join("ozma-sdk-coherence");
    create_detached_checkout(&source, &sibling);

    let output = run_script_with_env(&script, None);
    assert_success(&output, "auto-detected detached sibling provenance check");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("auto-detected sibling"), "{stdout}");
    assert!(stdout.contains("git show matches local copy"), "{stdout}");
}
