use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::catalog::{default_rust_target, DeployRole, HardwareSpec, TargetError};

fn default_true() -> bool {
    true
}

/// Optional user overrides applied on top of a [`HardwareSpec`] when planning a build.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BuildOverrides {
    /// Deployment role (`node`, `controller`, or `both`).
    #[serde(default)]
    pub role: DeployRole,
    /// Override the Cargo `--target` triple (e.g. `riscv64gc-unknown-linux-musl`).
    #[serde(default)]
    pub rust_target: Option<String>,
    /// Force `cross` (`Some(true)`) or `cargo` (`Some(false)`). `None` auto-detects cross-compilation.
    #[serde(default)]
    pub use_cross: Option<bool>,
    /// Build in `--release` mode (defaults to `true`).
    #[serde(default = "default_true")]
    pub release: bool,
    /// Force `--no-default-features` (`Some(true)`), keep defaults (`Some(false)`), or auto-tune (`None`).
    #[serde(default)]
    pub no_default_features: Option<bool>,
    /// Additional Cargo `--features` to enable for `ozma-node`.
    #[serde(default)]
    pub features: Vec<String>,
    /// Extra arguments appended to the Cargo/`cross` build invocation.
    #[serde(default)]
    pub extra_cargo_args: Vec<String>,
    /// Override `ozma-node --profile` (`hardware`, `vm`, or `desktop`).
    #[serde(default)]
    pub node_profile: Option<String>,
    /// Extra arguments appended to the `ozma-node` runtime invocation.
    #[serde(default)]
    pub extra_node_args: Vec<String>,
}

impl Default for BuildOverrides {
    fn default() -> Self {
        Self {
            role: DeployRole::Node,
            rust_target: None,
            use_cross: None,
            release: true,
            no_default_features: None,
            features: Vec::new(),
            extra_cargo_args: Vec::new(),
            node_profile: None,
            extra_node_args: Vec::new(),
        }
    }
}

/// Resolved Cargo build invocation, `ozma-node` runtime flags, and controller commands.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BuildPlan {
    pub board_id: String,
    pub board_name: String,
    #[serde(default)]
    pub role: DeployRole,
    pub rust_target: String,
    #[serde(default)]
    pub docker_platform: String,
    pub cargo_bin: String,
    pub use_cross: bool,
    pub release: bool,
    pub no_default_features: bool,
    pub features: Vec<String>,
    pub cargo_args: Vec<String>,
    pub node_profile: String,
    pub node_args: Vec<String>,
    #[serde(default)]
    pub controller_commands: Vec<String>,
    pub constrained_ram: bool,
    pub notes: Vec<String>,
}

/// Plans an `ozma-node` build and runtime configuration for `spec` using the current host target.
pub fn plan_build(spec: &HardwareSpec, overrides: &BuildOverrides) -> BuildPlan {
    let host_target = default_rust_target(std::env::consts::ARCH, std::env::consts::OS);
    plan_build_with_host(spec, overrides, host_target)
}

/// Plans an `ozma-node` and/or `ozma-controller` deployment using an explicit `host_target` triple.
pub fn plan_build_with_host(
    spec: &HardwareSpec,
    overrides: &BuildOverrides,
    host_target: &str,
) -> BuildPlan {
    let role = overrides.role;
    let rust_target = overrides
        .rust_target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| spec.effective_rust_target());
    let docker_platform = spec.effective_docker_platform();

    let constrained_ram = spec.ram_mb <= 1024;
    let mut notes = Vec::new();

    let (use_cross, cargo_bin, no_default_features, cargo_args, node_profile, node_args) = if role
        .includes_node()
    {
        let is_cross = rust_target != host_target;
        let use_cross = overrides.use_cross.unwrap_or(is_cross);
        let cargo_bin = if use_cross { "cross" } else { "cargo" }.to_owned();

        let webtransport_requested = overrides
            .features
            .iter()
            .any(|f| f.trim() == "webtransport");

        let no_default_features = match overrides.no_default_features {
            Some(explicit) => explicit,
            None => {
                if constrained_ram && !webtransport_requested {
                    notes.push(format!(
                            "RAM <= 1024 MB ({} MB): disabling default `webtransport` feature via --no-default-features",
                            spec.ram_mb
                        ));
                    true
                } else {
                    false
                }
            }
        };

        if use_cross {
            notes.push(format!(
                "Target `{rust_target}` differs from host `{host_target}`: using `cross`"
            ));
        }

        let mut cargo_args = vec![
            "build".to_owned(),
            "-p".to_owned(),
            "ozma-node".to_owned(),
            "--target".to_owned(),
            rust_target.clone(),
        ];
        if overrides.release {
            cargo_args.push("--release".to_owned());
        }
        if no_default_features {
            cargo_args.push("--no-default-features".to_owned());
        }
        if !overrides.features.is_empty() {
            cargo_args.push("--features".to_owned());
            cargo_args.push(overrides.features.join(","));
        }
        cargo_args.extend(overrides.extra_cargo_args.iter().cloned());

        let node_profile = overrides
            .node_profile
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| spec.default_profile.clone());

        let mut node_args = vec!["--profile".to_owned(), node_profile.clone()];
        if spec.bluetooth && !overrides.extra_node_args.iter().any(|a| a == "--bluetooth") {
            node_args.push("--bluetooth".to_owned());
        }
        if spec.usb_otg_udc
            && !overrides
                .extra_node_args
                .iter()
                .any(|a| a == "--usb-gadget")
        {
            node_args.push("--usb-gadget".to_owned());
        }
        node_args.extend(overrides.extra_node_args.iter().cloned());

        (
            use_cross,
            cargo_bin,
            no_default_features,
            cargo_args,
            node_profile,
            node_args,
        )
    } else {
        (
            false,
            "cargo".to_owned(),
            false,
            Vec::new(),
            spec.default_profile.clone(),
            Vec::new(),
        )
    };

    let controller_commands = if role.includes_controller() {
        if !spec
            .effective_supported_roles()
            .contains(&DeployRole::Controller)
        {
            notes.push(format!(
                "Board `{}` primary role is node ({} MB RAM): running controller may require swap or an external host",
                spec.id, spec.ram_mb
            ));
        }
        vec![
            format!("docker pull --platform {docker_platform} ghcr.io/ozmalabs/ozma-controller:latest"),
            format!("docker run -d --name ozma-controller --restart unless-stopped --platform {docker_platform} -p 8000:8000 ghcr.io/ozmalabs/ozma-controller:latest"),
            "python3 -m pip install ./controller".to_owned(),
            "uvicorn controller.api:app --host 0.0.0.0 --port 8000".to_owned(),
        ]
    } else {
        Vec::new()
    };

    BuildPlan {
        board_id: spec.id.clone(),
        board_name: spec.name.clone(),
        role,
        rust_target,
        docker_platform,
        cargo_bin,
        use_cross,
        release: overrides.release,
        no_default_features,
        features: overrides.features.clone(),
        cargo_args,
        node_profile,
        node_args,
        controller_commands,
        constrained_ram,
        notes,
    }
}

impl BuildPlan {
    /// Serializes the build plan as pretty-printed JSON.
    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    /// Formats a human-readable summary of the build plan.
    pub fn to_summary(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "Board:       {} ({})\n",
            self.board_name, self.board_id
        ));
        out.push_str(&format!("Role:        {}\n", self.role));
        out.push_str(&format!("Target:      {}\n", self.rust_target));
        out.push_str(&format!("Platform:    {}\n", self.docker_platform));
        out.push_str(&format!("Constrained: {}\n", self.constrained_ram));
        if !self.cargo_args.is_empty() {
            out.push_str(&format!("Toolchain:   {}\n", self.cargo_bin));
            out.push_str(&format!(
                "Build cmd:   {} {}\n",
                self.cargo_bin,
                join_shell_args(&self.cargo_args)
            ));
        }
        if !self.node_args.is_empty() {
            out.push_str(&format!(
                "Node cmd:    ozma-node {}\n",
                join_shell_args(&self.node_args)
            ));
        }
        if !self.controller_commands.is_empty() {
            out.push_str("Controller:\n");
            for cmd in &self.controller_commands {
                out.push_str(&format!("  {cmd}\n"));
            }
        }
        if !self.notes.is_empty() {
            out.push_str("Notes:\n");
            for note in &self.notes {
                out.push_str(&format!("  - {note}\n"));
            }
        }
        out
    }

    /// Formats an executable POSIX/bash script that builds `ozma-node` and/or deploys `ozma-controller`.
    pub fn to_shell_script(&self) -> String {
        let mut out = String::new();
        out.push_str("#!/usr/bin/env bash\n");
        out.push_str("set -euo pipefail\n\n");
        out.push_str(&format!(
            "# Board: {} ({})\n",
            self.board_name, self.board_id
        ));
        out.push_str(&format!("# Role: {}\n", self.role));
        out.push_str(&format!("# Target: {}\n", self.rust_target));
        out.push_str(&format!("# Platform: {}\n", self.docker_platform));
        for note in &self.notes {
            out.push_str(&format!("# Note: {note}\n"));
        }
        out.push('\n');

        if self.role.includes_node() && !self.cargo_args.is_empty() {
            let profile_dir = if self.release { "release" } else { "debug" };
            let bin_path = format!("target/{}/{}/ozma-node", self.rust_target, profile_dir);
            let build_cmd = format!("{} {}", self.cargo_bin, join_shell_args(&self.cargo_args));
            let node_cmd = format!("ozma-node {}", join_shell_args(&self.node_args));

            out.push_str(&format!("{build_cmd}\n\n"));
            out.push_str(&format!(
                "echo \"Built {bin_path}\"\necho \"Run on target: {node_cmd}\"\n"
            ));
        }

        if self.role.includes_controller() && !self.controller_commands.is_empty() {
            if self.role.includes_node() {
                out.push('\n');
            }
            out.push_str(&format!(
                "# Controller deployment ({})\n",
                self.docker_platform
            ));
            for (idx, cmd) in self.controller_commands.iter().enumerate() {
                if idx < 2 {
                    out.push_str(&format!("{cmd}\n"));
                } else {
                    out.push_str(&format!("# Source install alternative: {cmd}\n"));
                }
            }
        }

        out
    }
}

/// Safe dry-run flashing plan for deploying an Ozma node image onto a KVM/USB appliance or SBC.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FlashPlan {
    pub board_id: String,
    pub board_name: String,
    pub arch: String,
    pub rust_target: String,
    #[serde(default)]
    pub appliance_kind: Option<String>,
    #[serde(default)]
    pub flash_method: Option<String>,
    pub target_device: String,
    pub image_path: String,
    pub image_build_cmd: String,
    pub cross_build_cmd: String,
    pub overlay_cmd: String,
    pub flash_cmd: String,
    pub notes: Vec<String>,
}

/// Plans image generation, `ozma-node` binary overlay, and safe `dd` flashing for `spec`.
///
/// Always returns a dry-run plan and never writes to any block device.
pub fn plan_flash(
    spec: &HardwareSpec,
    target_device: &str,
    image_out: Option<&Path>,
) -> Result<FlashPlan, TargetError> {
    let device = validate_target_device(target_device)?;
    let rust_target = spec.effective_rust_target();
    let build_plan = plan_build(spec, &BuildOverrides::default());

    let image_path = image_out
        .map(|p| p.display().to_string())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("images/ozma-node-{}.img", spec.arch));

    let image_build_cmd = format!(
        "sudo bash dev/scripts/build-node-image.sh --arch {}",
        shell_quote(&spec.arch)
    );
    let cross_build_cmd = format!(
        "{} {}",
        build_plan.cargo_bin,
        join_shell_args(&build_plan.cargo_args)
    );
    let binary_path = format!("target/{rust_target}/release/ozma-node");
    let overlay_cmd = format!(
        "sudo install -Dm755 {} /mnt/ozma-root/usr/local/bin/ozma-node",
        shell_quote(&binary_path)
    );
    let flash_cmd = format!(
        "sudo dd if={} of={} bs=4M status=progress conv=fsync && sync",
        shell_quote(&image_path),
        shell_quote(&device)
    );

    let mut notes = build_plan.notes;
    if spec.arch == "riscv64" {
        notes.push(
            "For RISC-V QEMU qcow2 rootfs builds instead of raw SD/eMMC images, use `sudo bash dev/scripts/build-riscv-image.sh`."
                .to_owned(),
        );
    }
    if let Some(kind) = &spec.appliance_kind {
        notes.push(format!(
            "Appliance kind `{kind}` (usb_otg_udc={}, video_capture={}): verify target device `{device}` with `lsblk` before running `dd`.",
            spec.usb_otg_udc, spec.video_capture
        ));
    } else {
        notes.push(format!(
            "Verify target block device `{device}` with `lsblk` before running `dd`."
        ));
    }

    Ok(FlashPlan {
        board_id: spec.id.clone(),
        board_name: spec.name.clone(),
        arch: spec.arch.clone(),
        rust_target,
        appliance_kind: spec.appliance_kind.clone(),
        flash_method: spec.flash_method.clone(),
        target_device: device,
        image_path,
        image_build_cmd,
        cross_build_cmd,
        overlay_cmd,
        flash_cmd,
        notes,
    })
}

fn validate_target_device(raw: &str) -> Result<String, TargetError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(TargetError::UnsafeTargetDevice {
            device: raw.to_owned(),
            reason: "target device path cannot be empty".to_owned(),
        });
    }
    if !trimmed.starts_with("/dev/") || trimmed == "/dev/" {
        return Err(TargetError::UnsafeTargetDevice {
            device: trimmed.to_owned(),
            reason: "target device must be an explicit block device under /dev/".to_owned(),
        });
    }
    if trimmed.contains("..")
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/_.-".contains(c))
    {
        return Err(TargetError::UnsafeTargetDevice {
            device: trimmed.to_owned(),
            reason: "target device path contains unsafe characters or traversal".to_owned(),
        });
    }

    let rel = trimmed.trim_start_matches("/dev/").trim_end_matches('/');
    if rel.is_empty() {
        return Err(TargetError::UnsafeTargetDevice {
            device: trimmed.to_owned(),
            reason: "target device must name a specific device under /dev/".to_owned(),
        });
    }

    let non_block_names = [
        "null", "zero", "full", "random", "urandom", "stdin", "stdout", "stderr", "kmsg", "mem",
        "port",
    ];
    if non_block_names.contains(&rel)
        || rel.starts_with("tty")
        || rel.starts_with("pts/")
        || rel.starts_with("shm/")
        || rel.starts_with("fd/")
    {
        return Err(TargetError::UnsafeTargetDevice {
            device: trimmed.to_owned(),
            reason: "target path is a character/pseudo device, not a flashable block device"
                .to_owned(),
        });
    }

    if is_primary_system_disk(rel) {
        return Err(TargetError::UnsafeTargetDevice {
            device: trimmed.to_owned(),
            reason: "refusing primary system disk device (use a removable SD/USB/eMMC device such as /dev/sdb or /dev/mmcblk0)".to_owned(),
        });
    }

    Ok(trimmed.to_owned())
}

fn is_primary_system_disk(rel: &str) -> bool {
    for prefix in ["sda", "vda", "xvda", "hda"] {
        if let Some(rest) = rel.strip_prefix(prefix) {
            if rest.is_empty() || rest.chars().all(|c| c.is_ascii_digit()) {
                return true;
            }
        }
    }
    if rel == "nvme0n1"
        || rel
            .strip_prefix("nvme0n1p")
            .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()))
    {
        return true;
    }
    false
}

impl FlashPlan {
    /// Serializes the flash plan as pretty-printed JSON.
    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    /// Formats a human-readable dry-run summary of the flash plan.
    pub fn to_summary(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "Board:       {} ({})\n",
            self.board_name, self.board_id
        ));
        if let Some(kind) = &self.appliance_kind {
            out.push_str(&format!("Appliance:   {kind}\n"));
        }
        if let Some(method) = &self.flash_method {
            out.push_str(&format!("Method:      {method}\n"));
        }
        out.push_str(&format!("Target:      {}\n", self.rust_target));
        out.push_str(&format!("Device:      {}\n", self.target_device));
        out.push_str(&format!("Image:       {}\n", self.image_path));
        out.push_str(&format!("Image build: {}\n", self.image_build_cmd));
        out.push_str(&format!("Cross build: {}\n", self.cross_build_cmd));
        out.push_str(&format!("Overlay:     {}\n", self.overlay_cmd));
        out.push_str(&format!("Flash cmd:   {}\n", self.flash_cmd));
        if !self.notes.is_empty() {
            out.push_str("Notes:\n");
            for note in &self.notes {
                out.push_str(&format!("  - {note}\n"));
            }
        }
        out
    }

    /// Formats a bash script for building, overlaying, and flashing the image (dry-run review).
    pub fn to_shell_script(&self) -> String {
        let mut out = String::new();
        out.push_str("#!/usr/bin/env bash\n");
        out.push_str("set -euo pipefail\n\n");
        out.push_str(&format!(
            "# Board: {} ({})\n",
            self.board_name, self.board_id
        ));
        out.push_str(&format!("# Target device: {}\n", self.target_device));
        out.push_str(&format!("# Image output: {}\n", self.image_path));
        for note in &self.notes {
            out.push_str(&format!("# Note: {note}\n"));
        }
        out.push('\n');
        out.push_str(&format!("{}\n", self.cross_build_cmd));
        out.push_str(&format!("{}\n", self.image_build_cmd));
        out.push_str(&format!(
            "# Mount root partition of {} at /mnt/ozma-root, then:\n",
            self.image_path
        ));
        out.push_str(&format!("# {}\n", self.overlay_cmd));
        out.push_str(&format!("{}\n", self.flash_cmd));
        out
    }
}

fn join_shell_args(args: &[String]) -> String {
    args.iter()
        .map(|arg| shell_quote(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

fn shell_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./=,:".contains(c))
    {
        arg.to_owned()
    } else {
        format!("'{}'", arg.replace('\'', "'\"'\"'"))
    }
}
