#![forbid(unsafe_code)]

//! Hardware-aware Rust build target and `ozma-node` profile selector.

pub mod catalog;
pub mod detect;
pub mod plan;

use std::fs;
use std::path::Path;

pub use catalog::{builtin_profiles, default_rust_target, find_profile, HardwareSpec, TargetError};
pub use detect::{detect_hardware, detect_hardware_with_env, detect_hardware_with_root};
pub use plan::{plan_build, plan_build_with_host, BuildOverrides, BuildPlan};

/// Loads a [`HardwareSpec`] from a JSON file on disk.
pub fn load_spec_file(path: &Path) -> Result<HardwareSpec, TargetError> {
    let raw = fs::read_to_string(path).map_err(|source| TargetError::ReadSpec {
        path: path.display().to_string(),
        source,
    })?;
    let spec: HardwareSpec = serde_json::from_str(&raw)?;
    Ok(spec)
}

/// Writes a customizable `hardware.json` template for `spec` to `path`.
pub fn write_spec_template(
    path: &Path,
    spec: &HardwareSpec,
    force: bool,
) -> Result<(), TargetError> {
    if path.exists() && !force {
        return Err(TargetError::OutputExists(path.display().to_string()));
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|source| TargetError::WriteOutput {
            path: path.display().to_string(),
            source,
        })?;
    }
    let json = serde_json::to_string_pretty(spec)?;
    fs::write(path, format!("{json}\n")).map_err(|source| TargetError::WriteOutput {
        path: path.display().to_string(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TestRoot {
        path: PathBuf,
    }

    impl TestRoot {
        fn new(label: &str) -> Self {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "ozma-target-test-{}-{}-{}",
                label,
                std::process::id(),
                seq
            ));
            fs::create_dir_all(&path).expect("create test root");
            Self { path }
        }

        fn write_file(&self, rel: &str, bytes: &[u8]) {
            let full = self.path.join(rel);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).expect("create parent dirs");
            }
            fs::write(full, bytes).expect("write synthetic file");
        }

        fn mkdir(&self, rel: &str) {
            fs::create_dir_all(self.path.join(rel)).expect("create synthetic dir");
        }
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn builtin_catalog_contains_required_boards() {
        let profiles = builtin_profiles();
        let ids: Vec<&str> = profiles.iter().map(|p| p.id.as_str()).collect();
        for required in [
            "milkv-duo-s-512m",
            "rpi5-arm64",
            "x86_64-linux-gnu",
            "aarch64-linux-gnu",
            "macos-arm64",
            "windows-x86_64",
        ] {
            assert!(ids.contains(&required), "missing profile {required}");
        }

        let milkv = find_profile("milkv-duo-s-512m").expect("milkv profile");
        assert_eq!(milkv.name, "AEF1 Milk-V Duo S 512M-WIFI (SG2000 RISC-V64)");
        assert_eq!(milkv.arch, "riscv64");
        assert_eq!(milkv.os, "linux");
        assert_eq!(milkv.ram_mb, 512);
        assert!(milkv.wifi);
        assert!(milkv.bluetooth);
        assert!(milkv.usb_otg_udc);
        assert!(!milkv.video_capture);
        assert!(!milkv.desktop_gpu);
        assert_eq!(milkv.default_profile, "hardware");
        assert_eq!(milkv.effective_rust_target(), "riscv64gc-unknown-linux-gnu");
    }

    #[test]
    fn detect_milkv_duo_s_from_synthetic_sysfs() {
        let root = TestRoot::new("milkv");
        root.write_file("proc/device-tree/model", b"Milk-V Duo S\0");
        root.write_file(
            "proc/meminfo",
            b"MemTotal:         502400 kB\nMemFree: 120000 kB\n",
        );
        root.mkdir("sys/class/udc/19000000.dwc3");
        root.mkdir("sys/class/bluetooth/hci0");
        root.mkdir("sys/class/net/wlan0");

        let spec = detect_hardware_with_root(&root.path);
        assert_eq!(spec.id, "milkv-duo-s-512m");
        assert_eq!(spec.arch, "riscv64");
        assert_eq!(spec.os, "linux");
        assert!(spec.ram_mb <= 512);
        assert!(spec.wifi);
        assert!(spec.bluetooth);
        assert!(spec.usb_otg_udc);
        assert!(!spec.video_capture);
        assert_eq!(spec.default_profile, "hardware");
    }

    #[test]
    fn detect_milkv_by_sg2000_alias() {
        let root = TestRoot::new("sg2000");
        root.write_file("proc/device-tree/model", b"Sophgo SG2000 EVB\0");

        let spec = detect_hardware_with_root(&root.path);
        assert_eq!(spec.id, "milkv-duo-s-512m");
        assert_eq!(spec.ram_mb, 512);
    }

    #[test]
    fn detect_rpi5_from_synthetic_sysfs() {
        let root = TestRoot::new("rpi5");
        root.write_file(
            "proc/device-tree/model",
            b"Raspberry Pi 5 Model B Rev 1.0\0",
        );
        root.write_file("proc/meminfo", b"MemTotal:       8388608 kB\n");
        root.write_file("dev/video0", b"");

        let spec = detect_hardware_with_root(&root.path);
        assert_eq!(spec.id, "rpi5-arm64");
        assert_eq!(spec.arch, "aarch64");
        assert_eq!(spec.ram_mb, 8192);
        assert!(spec.video_capture);
        assert_eq!(spec.effective_rust_target(), "aarch64-unknown-linux-gnu");
    }

    #[test]
    fn detect_generic_synthesizes_profile_from_env_and_peripherals() {
        let root = TestRoot::new("generic");
        root.write_file("proc/meminfo", b"MemTotal:       2097152 kB\n");
        root.mkdir("sys/class/net/eth0/wireless");
        root.write_file("dev/video0", b"");

        let spec = detect_hardware_with_env(&root.path, "aarch64", "linux");
        assert_eq!(spec.id, "detected-aarch64-linux");
        assert_eq!(spec.arch, "aarch64");
        assert_eq!(spec.os, "linux");
        assert_eq!(spec.ram_mb, 2048);
        assert!(spec.wifi);
        assert!(!spec.bluetooth);
        assert!(!spec.usb_otg_udc);
        assert!(spec.video_capture);
        assert_eq!(spec.default_profile, "hardware");
        assert_eq!(spec.effective_rust_target(), "aarch64-unknown-linux-gnu");
    }

    #[test]
    fn plan_build_milkv_constrained_ram_and_cross() {
        let milkv = find_profile("milkv-duo-s-512m").expect("milkv");
        let plan = plan_build_with_host(
            &milkv,
            &BuildOverrides::default(),
            "x86_64-unknown-linux-gnu",
        );

        assert_eq!(plan.rust_target, "riscv64gc-unknown-linux-gnu");
        assert!(plan.use_cross);
        assert_eq!(plan.cargo_bin, "cross");
        assert!(plan.constrained_ram);
        assert!(plan.no_default_features);
        assert!(plan
            .cargo_args
            .contains(&"--no-default-features".to_owned()));
        assert!(plan.cargo_args.contains(&"--release".to_owned()));
        assert_eq!(plan.node_profile, "hardware");
        assert_eq!(
            plan.node_args,
            vec!["--profile", "hardware", "--bluetooth", "--usb-gadget"]
        );
    }

    #[test]
    fn plan_build_custom_overrides_musl_and_webtransport() {
        let milkv = find_profile("milkv-duo-s-512m").expect("milkv");
        let overrides = BuildOverrides {
            rust_target: Some("riscv64gc-unknown-linux-musl".to_owned()),
            use_cross: Some(false),
            release: false,
            no_default_features: None,
            features: vec!["webtransport".to_owned(), "stub-gadget".to_owned()],
            extra_cargo_args: vec!["--locked".to_owned()],
            node_profile: Some("desktop".to_owned()),
            extra_node_args: vec!["--port".to_owned(), "8080".to_owned()],
        };

        let plan = plan_build_with_host(&milkv, &overrides, "x86_64-unknown-linux-gnu");
        assert_eq!(plan.rust_target, "riscv64gc-unknown-linux-musl");
        assert!(!plan.use_cross);
        assert_eq!(plan.cargo_bin, "cargo");
        assert!(!plan.no_default_features);
        assert!(!plan.cargo_args.contains(&"--release".to_owned()));
        assert!(!plan
            .cargo_args
            .contains(&"--no-default-features".to_owned()));
        assert!(plan
            .cargo_args
            .windows(2)
            .any(|w| w == ["--features", "webtransport,stub-gadget"]));
        assert!(plan.cargo_args.contains(&"--locked".to_owned()));
        assert_eq!(plan.node_profile, "desktop");
        assert_eq!(
            plan.node_args,
            vec![
                "--profile",
                "desktop",
                "--bluetooth",
                "--usb-gadget",
                "--port",
                "8080"
            ]
        );
    }

    #[test]
    fn plan_outputs_json_summary_and_shell() {
        let milkv = find_profile("milkv-duo-s-512m").expect("milkv");
        let plan = plan_build_with_host(
            &milkv,
            &BuildOverrides::default(),
            "x86_64-unknown-linux-gnu",
        );

        let json = plan.to_json_pretty().expect("json");
        let decoded: BuildPlan = serde_json::from_str(&json).expect("round-trip");
        assert_eq!(decoded, plan);

        let summary = plan.to_summary();
        assert!(summary.contains("milkv-duo-s-512m"));
        assert!(summary.contains("riscv64gc-unknown-linux-gnu"));
        assert!(summary.contains("--no-default-features"));

        let script = plan.to_shell_script();
        assert!(script.starts_with("#!/usr/bin/env bash"));
        assert!(script.contains("cross build -p ozma-node --target riscv64gc-unknown-linux-gnu"));
        assert!(script.contains("ozma-node --profile hardware --bluetooth --usb-gadget"));
    }

    #[test]
    fn write_and_load_hardware_spec_template() {
        let root = TestRoot::new("init");
        let file = root.path.join("hardware.json");
        let milkv = find_profile("milkv-duo-s-512m").expect("milkv");

        write_spec_template(&file, &milkv, false).expect("write template");
        let err = write_spec_template(&file, &milkv, false).unwrap_err();
        assert!(matches!(err, TargetError::OutputExists(_)));

        let loaded = load_spec_file(&file).expect("load template");
        assert_eq!(loaded, milkv);
    }
}
