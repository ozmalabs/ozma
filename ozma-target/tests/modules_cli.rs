//! Offline checks against compiled-in data only. No target detection or system inspection.
use ozma_target::{builtin_profiles, kernel_module_manifest, KernelModuleManifest};
use std::process::Command;

fn inventory(id: &str) -> KernelModuleManifest {
    let output = Command::new(env!("CARGO_BIN_EXE_ozma-target"))
        .args(["modules", "--board", id])
        .env_clear()
        .output()
        .unwrap();
    assert!(output.status.success(), "{id}: {:?}", output.stderr);
    assert!(output.stderr.is_empty());
    let parsed: KernelModuleManifest = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        output.stdout,
        format!("{}\n", serde_json::to_string_pretty(&parsed).unwrap()).as_bytes()
    );
    parsed
}

#[test]
fn every_builtin_inventory_matches_the_library() {
    let profiles = builtin_profiles();
    assert!(!profiles.is_empty());
    for spec in profiles {
        assert_eq!(inventory(&spec.id), kernel_module_manifest(&spec));
    }
}

#[test]
fn pinned_examples_preserve_scope_and_identity() {
    let nano = inventory("NANOKVM-RISCV64");
    assert_eq!(nano.target_id, "nanokvm-riscv64");
    assert_eq!(nano.profile, "hardware");
    assert_eq!(
        nano.modules
            .iter()
            .map(|m| m.name.as_str())
            .collect::<Vec<_>>(),
        ["uinput", "libcomposite", "USB gadget stack"]
    );
    let pi = inventory("rpi3-arm64");
    assert_eq!(pi.modules.len(), 1);
    assert_eq!(pi.modules[0].name, "uinput");
    for id in ["macos-arm64", "windows-x86_64"] {
        let report = inventory(id);
        assert!(report.modules.is_empty());
        assert!(report
            .unknown_scopes
            .iter()
            .any(|s| s.contains("non-Linux")));
    }
}

#[test]
fn missing_unknown_and_non_catalog_inputs_fail_without_inventory() {
    for args in [
        &[][..],
        &["--board"],
        &["--board", "synthetic-unknown-board"],
        &["--board", "rpi3-arm64", "--board", "nanokvm-riscv64"],
        &["--board", "rpi3-arm64", "--root", "synthetic"],
        &["--board", "rpi3-arm64", "--spec", "synthetic.json"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_ozma-target"))
            .arg("modules")
            .args(args)
            .env_clear()
            .output()
            .unwrap();
        assert!(!output.status.success(), "{args:?}");
        assert!(output.stdout.is_empty());
        let error = String::from_utf8(output.stderr).unwrap();
        if args.contains(&"synthetic-unknown-board") {
            assert!(error.contains("unknown board profile `synthetic-unknown-board`"));
        } else {
            assert_eq!(output.status.code(), Some(2));
        }
    }
}
