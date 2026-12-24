use copilot_preview::{COPILOT_TARGET, POLICY_ENV, POLICY_VALUE};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn launcher() -> Command {
    Command::new(env!("CARGO_BIN_EXE_copilot-preview"))
}

fn disposable_home(tag: &str) -> std::path::PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "copilot-preview-{tag}-{}-{nonce}",
        std::process::id()
    ));
    fs::create_dir_all(&path).unwrap();
    path
}

#[test]
fn version_passes_through_unmodified_binary() {
    let home = disposable_home("version");
    let output = launcher()
        .arg("--version")
        .env_clear()
        .env("HOME", &home)
        .env("TMPDIR", &home)
        .env("PATH", "/usr/bin:/bin")
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(text.contains("1.0.129"), "unexpected version output: {text}");
    fs::remove_dir_all(home).ok();
}

#[test]
fn explicit_target_ignores_fake_copilot_on_path() {
    let home = disposable_home("path");
    let fake_bin = home.join("bin");
    fs::create_dir_all(&fake_bin).unwrap();
    let fake = fake_bin.join("copilot");
    fs::write(
        &fake,
        "#!/bin/sh\necho PATH_HIJACK\nexit 99\n",
    )
    .unwrap();
    let mut permissions = fs::metadata(&fake).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&fake, permissions).unwrap();

    let output = launcher()
        .arg("--version")
        .env_clear()
        .env("HOME", &home)
        .env("TMPDIR", &home)
        .env("PATH", &fake_bin)
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!text.contains("PATH_HIJACK"));
    assert!(text.contains("1.0.129"), "unexpected version output: {text}");
    fs::remove_dir_all(home).ok();
}

#[test]
fn opt_in_policy_still_execs_unmodified_binary() {
    let home = disposable_home("policy");
    let output = launcher()
        .arg("--version")
        .env_clear()
        .env("HOME", &home)
        .env("TMPDIR", &home)
        .env("PATH", "/usr/bin:/bin")
        .env(POLICY_ENV, POLICY_VALUE)
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(text.contains("1.0.129"), "unexpected version output: {text}");
    fs::remove_dir_all(home).ok();
}

#[test]
fn pinned_target_exists_and_is_executable() {
    let metadata = fs::metadata(COPILOT_TARGET).unwrap();
    assert!(metadata.is_file());
    assert!(metadata.permissions().mode() & 0o111 != 0);
}
