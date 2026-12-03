#![forbid(unsafe_code)]

//! Hardware-aware Rust build target and `ozma-node` profile selector.

pub mod catalog;
pub mod detect;
pub mod module_manifest;
pub mod plan;

use std::fs;
use std::io::{self, Read};
use std::path::Path;

pub use catalog::{
    builtin_profiles, default_rust_target, docker_platform_for_arch, find_profile, DeployRole,
    HardwareSpec, TargetError,
};
pub use detect::{detect_hardware, detect_hardware_with_env, detect_hardware_with_root};
pub use module_manifest::{
    kernel_module_manifest, KernelModuleManifest, ModuleDisposition, ModuleEntry, ModuleScope,
};
pub use plan::{
    plan_build, plan_build_with_host, plan_flash, BuildOverrides, BuildPlan, FlashPlan,
};

/// Loads a [`HardwareSpec`] from a JSON file on disk.
pub fn load_spec_file(path: &Path) -> Result<HardwareSpec, TargetError> {
    const MAX_SPEC_BYTES: u64 = 1024 * 1024;
    let mut file = fs::File::open(path).map_err(|source| TargetError::ReadSpec {
        path: path.display().to_string(),
        source,
    })?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take(MAX_SPEC_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|source| TargetError::ReadSpec {
            path: path.display().to_string(),
            source,
        })?;
    if bytes.len() as u64 > MAX_SPEC_BYTES {
        return Err(TargetError::ReadSpec {
            path: path.display().to_string(),
            source: io::Error::new(io::ErrorKind::InvalidData, "hardware spec exceeds 1 MiB"),
        });
    }
    let raw = String::from_utf8(bytes).map_err(|error| TargetError::ReadSpec {
        path: path.display().to_string(),
        source: io::Error::new(io::ErrorKind::InvalidData, error),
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
            "rpi-zero2w",
            "rpi3-arm64",
            "rpi3-armv7",
            "rpi4-arm64",
            "rpi5-arm64",
            "rpi-cm4-arm64",
            "rpi-cm5-arm64",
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
    fn load_spec_file_rejects_oversized_input() {
        let root = TestRoot::new("oversized-spec");
        root.write_file("hardware.json", &vec![b'{'; 1024 * 1024 + 1]);

        let error = load_spec_file(&root.path.join("hardware.json")).expect_err("oversized spec");
        assert!(error.to_string().contains("exceeds 1 MiB"));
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
            ..Default::default()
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

    #[test]
    fn detect_raspberry_pi_family_and_armv7_variants() {
        let zero2w = TestRoot::new("rpi-zero2w");
        zero2w.write_file("proc/device-tree/model", b"Raspberry Pi Zero 2 W Rev 1.0\0");
        let spec_zero2w = detect_hardware_with_env(&zero2w.path, "aarch64", "linux");
        assert_eq!(spec_zero2w.id, "rpi-zero2w");
        assert_eq!(spec_zero2w.ram_mb, 512);
        assert!(spec_zero2w.usb_otg_udc);
        assert_eq!(
            spec_zero2w.effective_rust_target(),
            "aarch64-unknown-linux-gnu"
        );
        assert_eq!(spec_zero2w.effective_docker_platform(), "linux/arm64");

        let pi3_64 = TestRoot::new("rpi3-arm64");
        pi3_64.write_file(
            "proc/device-tree/model",
            b"Raspberry Pi 3 Model B Plus Rev 1.3\0",
        );
        let spec_pi3_64 = detect_hardware_with_env(&pi3_64.path, "aarch64", "linux");
        assert_eq!(spec_pi3_64.id, "rpi3-arm64");
        assert_eq!(spec_pi3_64.ram_mb, 1024);
        assert_eq!(
            spec_pi3_64.effective_rust_target(),
            "aarch64-unknown-linux-gnu"
        );

        let pi3_32 = TestRoot::new("rpi3-armv7");
        pi3_32.write_file(
            "proc/device-tree/model",
            b"Raspberry Pi 3 Model B Rev 1.2\0",
        );
        let spec_pi3_32 = detect_hardware_with_env(&pi3_32.path, "armv7l", "linux");
        assert_eq!(spec_pi3_32.id, "rpi3-armv7");
        assert_eq!(spec_pi3_32.arch, "armv7");
        assert_eq!(
            spec_pi3_32.effective_rust_target(),
            "armv7-unknown-linux-gnueabihf"
        );
        assert_eq!(spec_pi3_32.effective_docker_platform(), "linux/arm/v7");

        let generic_arm = TestRoot::new("generic-arm");
        let spec_generic_arm = detect_hardware_with_env(&generic_arm.path, "arm", "linux");
        assert_eq!(spec_generic_arm.arch, "armv7");
        assert_eq!(
            spec_generic_arm.effective_rust_target(),
            "armv7-unknown-linux-gnueabihf"
        );

        let pi4 = TestRoot::new("rpi4");
        pi4.write_file(
            "proc/device-tree/model",
            b"Raspberry Pi 4 Model B Rev 1.4\0",
        );
        let spec_pi4 = detect_hardware_with_env(&pi4.path, "aarch64", "linux");
        assert_eq!(spec_pi4.id, "rpi4-arm64");
        assert_eq!(spec_pi4.ram_mb, 4096);
        assert!(spec_pi4.usb_otg_udc);

        let cm4 = TestRoot::new("rpi-cm4");
        cm4.write_file(
            "proc/device-tree/model",
            b"Raspberry Pi Compute Module 4 Rev 1.1\0",
        );
        let spec_cm4 = detect_hardware_with_env(&cm4.path, "aarch64", "linux");
        assert_eq!(spec_cm4.id, "rpi-cm4-arm64");
        assert_eq!(spec_cm4.ram_mb, 4096);

        let cm5 = TestRoot::new("rpi-cm5");
        cm5.write_file(
            "proc/device-tree/model",
            b"Raspberry Pi Compute Module 5 Rev 1.0\0",
        );
        let spec_cm5 = detect_hardware_with_env(&cm5.path, "aarch64", "linux");
        assert_eq!(spec_cm5.id, "rpi-cm5-arm64");
        assert_eq!(spec_cm5.ram_mb, 8192);
    }

    #[test]
    fn plan_build_zero2w_and_armv7_use_no_default_features() {
        for id in ["rpi-zero2w", "rpi3-armv7"] {
            let spec = find_profile(id).expect("rpi profile");
            let plan = plan_build_with_host(
                &spec,
                &BuildOverrides::default(),
                "x86_64-unknown-linux-gnu",
            );
            assert!(plan.constrained_ram, "{id} should be constrained_ram");
            assert!(
                plan.no_default_features,
                "{id} should enable --no-default-features"
            );
            assert!(plan
                .cargo_args
                .contains(&"--no-default-features".to_owned()));
            assert!(plan.controller_commands.is_empty());
        }
    }

    #[test]
    fn plan_build_role_controller_and_both() {
        let rpi4 = find_profile("rpi4-arm64").expect("rpi4");

        let ctrl_plan = plan_build_with_host(
            &rpi4,
            &BuildOverrides {
                role: DeployRole::Controller,
                ..Default::default()
            },
            "x86_64-unknown-linux-gnu",
        );
        assert_eq!(ctrl_plan.role, DeployRole::Controller);
        assert_eq!(ctrl_plan.docker_platform, "linux/arm64");
        assert!(ctrl_plan.cargo_args.is_empty());
        assert!(ctrl_plan.node_args.is_empty());
        assert!(!ctrl_plan.controller_commands.is_empty());
        assert!(ctrl_plan
            .controller_commands
            .iter()
            .any(|c| c.contains("docker pull --platform linux/arm64")));
        assert!(ctrl_plan
            .controller_commands
            .iter()
            .any(|c| c.contains("python3 -m pip install ./controller")));

        let ctrl_shell = ctrl_plan.to_shell_script();
        assert!(ctrl_shell.contains("docker pull --platform linux/arm64"));
        assert!(!ctrl_shell.contains("cargo build"));
        assert!(!ctrl_shell.contains("cross build"));

        let both_plan = plan_build_with_host(
            &rpi4,
            &BuildOverrides {
                role: DeployRole::Both,
                ..Default::default()
            },
            "x86_64-unknown-linux-gnu",
        );
        assert_eq!(both_plan.role, DeployRole::Both);
        assert!(!both_plan.cargo_args.is_empty());
        assert!(!both_plan.node_args.is_empty());
        assert!(!both_plan.controller_commands.is_empty());

        let both_summary = both_plan.to_summary();
        assert!(both_summary.contains("Role:        both"));
        assert!(both_summary.contains("Build cmd:"));
        assert!(both_summary.contains("Controller:"));

        let both_shell = both_plan.to_shell_script();
        assert!(both_shell.contains("cross build -p ozma-node --target aarch64-unknown-linux-gnu"));
        assert!(both_shell.contains("docker pull --platform linux/arm64"));
    }

    #[test]
    fn legacy_hardware_json_deserializes_with_defaults() {
        let legacy = r#"{
            "id": "custom-board",
            "name": "Custom Board",
            "arch": "aarch64",
            "os": "linux",
            "ram_mb": 2048,
            "wifi": true,
            "bluetooth": false,
            "usb_otg_udc": false,
            "video_capture": false,
            "desktop_gpu": false,
            "default_profile": "hardware"
        }"#;
        let spec: HardwareSpec = serde_json::from_str(legacy).expect("parse legacy hardware.json");
        assert_eq!(spec.effective_rust_target(), "aarch64-unknown-linux-gnu");
        assert_eq!(spec.effective_docker_platform(), "linux/arm64");
        assert_eq!(
            spec.effective_supported_roles(),
            vec![DeployRole::Node, DeployRole::Controller]
        );
        assert_eq!(spec.appliance_kind, None);
        assert_eq!(spec.flash_method, None);
    }

    #[test]
    fn builtin_catalog_contains_kvm_usb_appliances() {
        let nano = find_profile("nanokvm-riscv64").expect("nanokvm-riscv64");
        assert_eq!(nano.arch, "riscv64");
        assert_eq!(nano.effective_rust_target(), "riscv64gc-unknown-linux-gnu");
        assert_eq!(nano.ram_mb, 256);
        assert!(nano.usb_otg_udc);
        assert!(nano.video_capture);
        assert_eq!(nano.default_profile, "hardware");
        assert_eq!(nano.appliance_kind.as_deref(), Some("kvm-usb"));
        assert!(nano.flash_method.is_some());

        let nano_plan = plan_build_with_host(
            &nano,
            &BuildOverrides::default(),
            "x86_64-unknown-linux-gnu",
        );
        assert!(nano_plan.no_default_features);
        assert!(nano_plan
            .cargo_args
            .contains(&"--no-default-features".to_owned()));

        let pikvm = find_profile("pikvm-v4-cm4").expect("pikvm-v4-cm4");
        assert_eq!(pikvm.effective_rust_target(), "aarch64-unknown-linux-gnu");
        assert_eq!(pikvm.ram_mb, 2048);
        assert!(pikvm.wifi);
        assert!(pikvm.bluetooth);
        assert!(pikvm.usb_otg_udc);
        assert!(pikvm.video_capture);
        assert_eq!(pikvm.default_profile, "hardware");
        assert_eq!(pikvm.appliance_kind.as_deref(), Some("kvm-usb"));

        let blikvm = find_profile("blikvm-cm4").expect("blikvm-cm4");
        assert_eq!(blikvm.effective_rust_target(), "aarch64-unknown-linux-gnu");
        assert_eq!(blikvm.ram_mb, 2048);
        assert!(blikvm.usb_otg_udc);
        assert!(blikvm.video_capture);
        assert_eq!(blikvm.appliance_kind.as_deref(), Some("kvm-usb"));

        let tinypilot = find_profile("tinypilot-rpi4").expect("tinypilot-rpi4");
        assert_eq!(
            tinypilot.effective_rust_target(),
            "aarch64-unknown-linux-gnu"
        );
        assert_eq!(tinypilot.ram_mb, 2048);
        assert!(tinypilot.wifi);
        assert!(tinypilot.usb_otg_udc);
        assert!(tinypilot.video_capture);
        assert_eq!(tinypilot.appliance_kind.as_deref(), Some("kvm-usb"));

        let comet = find_profile("gl-rm1-comet").expect("gl-rm1-comet");
        assert_eq!(comet.effective_rust_target(), "aarch64-unknown-linux-gnu");
        assert_eq!(comet.ram_mb, 1024);
        assert!(comet.usb_otg_udc);
        assert!(comet.video_capture);
        assert_eq!(comet.appliance_kind.as_deref(), Some("kvm-usb"));
    }

    #[test]
    fn detect_kvm_usb_appliances_from_device_tree_hints() {
        let cases = [
            (
                "nanokvm-model",
                "proc/device-tree/model",
                b"Sipeed NanoKVM-PCIe\0".as_slice(),
                "riscv64",
                "nanokvm-riscv64",
            ),
            (
                "sg2002-compat",
                "proc/device-tree/compatible",
                b"sophgo,sg2002\0".as_slice(),
                "riscv64",
                "nanokvm-riscv64",
            ),
            (
                "pikvm-model",
                "proc/device-tree/model",
                b"PiKVM v4 Plus (Raspberry Pi Compute Module 4)\0".as_slice(),
                "aarch64",
                "pikvm-v4-cm4",
            ),
            (
                "blikvm-model",
                "proc/device-tree/model",
                b"BliKVM CM4 v4\0".as_slice(),
                "aarch64",
                "blikvm-cm4",
            ),
            (
                "tinypilot-model",
                "proc/device-tree/model",
                b"TinyPilot Voyager 2a (Raspberry Pi 4)\0".as_slice(),
                "aarch64",
                "tinypilot-rpi4",
            ),
            (
                "gl-rm1-model",
                "proc/device-tree/model",
                b"GL.iNet GL-RM1 Comet\0".as_slice(),
                "aarch64",
                "gl-rm1-comet",
            ),
        ];

        for (label, dt_rel, dt_bytes, arch, expected_id) in cases {
            let root = TestRoot::new(label);
            root.write_file(dt_rel, dt_bytes);
            let spec = detect_hardware_with_env(&root.path, arch, "linux");
            assert_eq!(spec.id, expected_id, "case {label}");
            assert_eq!(spec.appliance_kind.as_deref(), Some("kvm-usb"));
        }
    }

    #[test]
    fn plan_flash_generates_safe_commands_and_outputs() {
        let nano = find_profile("nanokvm-riscv64").expect("nanokvm-riscv64");
        let plan = plan_flash(
            &nano,
            "/dev/mmcblk0",
            Some(Path::new("out/nanokvm-ozma.img")),
        )
        .expect("plan_flash nanokvm");

        assert_eq!(plan.board_id, "nanokvm-riscv64");
        assert_eq!(plan.target_device, "/dev/mmcblk0");
        assert_eq!(plan.image_path, "out/nanokvm-ozma.img");
        assert!(plan
            .image_build_cmd
            .contains("dev/scripts/build-node-image.sh --arch riscv64"));
        assert!(plan
            .notes
            .iter()
            .any(|n| n.contains("dev/scripts/build-riscv-image.sh")));
        assert!(plan
            .cross_build_cmd
            .contains("--target riscv64gc-unknown-linux-gnu"));
        assert!(plan.cross_build_cmd.contains("--no-default-features"));
        assert!(plan.flash_cmd.contains(
            "dd if=out/nanokvm-ozma.img of=/dev/mmcblk0 bs=4M status=progress conv=fsync"
        ));
        assert!(plan.flash_cmd.contains("sync"));

        let json = plan.to_json_pretty().expect("flash json");
        let decoded: FlashPlan = serde_json::from_str(&json).expect("round-trip flash json");
        assert_eq!(decoded, plan);

        let summary = plan.to_summary();
        assert!(summary.contains("nanokvm-riscv64"));
        assert!(summary.contains("/dev/mmcblk0"));

        let script = plan.to_shell_script();
        assert!(script.starts_with("#!/usr/bin/env bash"));
        assert!(script.contains("dd if=out/nanokvm-ozma.img of=/dev/mmcblk0"));

        let pikvm = find_profile("pikvm-v4-cm4").expect("pikvm");
        let pikvm_plan = plan_flash(&pikvm, "/dev/sdb", None).expect("plan_flash pikvm");
        assert_eq!(pikvm_plan.image_path, "images/ozma-node-aarch64.img");
        assert!(pikvm_plan
            .image_build_cmd
            .contains("dev/scripts/build-node-image.sh --arch aarch64"));
        assert!(!pikvm_plan.cross_build_cmd.contains("--no-default-features"));
    }

    #[test]
    fn plan_flash_rejects_unsafe_or_empty_devices() {
        let pikvm = find_profile("pikvm-v4-cm4").expect("pikvm");
        for bad in [
            "",
            "   ",
            "/",
            "/dev",
            "/dev/",
            "sdb",
            "/tmp/fake-dev",
            "/dev/sda",
            "/dev/sda1",
            "/dev/vda",
            "/dev/xvda1",
            "/dev/nvme0n1",
            "/dev/nvme0n1p1",
            "/dev/null",
            "/dev/zero",
            "/dev/../sda",
            "/dev/sdb; rm -rf /",
        ] {
            let err = plan_flash(&pikvm, bad, None).unwrap_err();
            assert!(
                matches!(err, TargetError::UnsafeTargetDevice { .. }),
                "expected UnsafeTargetDevice for `{bad}`, got {err:?}"
            );
        }
    }
}
