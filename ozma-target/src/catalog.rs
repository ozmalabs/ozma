use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Errors returned by `ozma-target` catalog, detection, and planning operations.
#[derive(Debug, Error)]
pub enum TargetError {
    #[error("unknown board profile `{0}`")]
    UnknownBoard(String),
    #[error("failed to read hardware spec from `{path}`: {source}")]
    ReadSpec {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse hardware spec JSON: {0}")]
    ParseSpec(#[from] serde_json::Error),
    #[error("output file `{0}` already exists (pass --force to overwrite)")]
    OutputExists(String),
    #[error("failed to write `{path}`: {source}")]
    WriteOutput {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("unsafe or invalid target block device `{device}`: {reason}")]
    UnsafeTargetDevice { device: String, reason: String },
}

/// Deployment role for a target board or host.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum DeployRole {
    /// Build and run `ozma-node` only.
    #[default]
    Node,
    /// Deploy and run `ozma-controller` only.
    Controller,
    /// Build `ozma-node` and deploy `ozma-controller` on the same host.
    Both,
}

impl DeployRole {
    /// Returns `true` if this role includes building/running `ozma-node`.
    pub fn includes_node(self) -> bool {
        matches!(self, Self::Node | Self::Both)
    }

    /// Returns `true` if this role includes deploying/running `ozma-controller`.
    pub fn includes_controller(self) -> bool {
        matches!(self, Self::Controller | Self::Both)
    }

    /// Canonical lowercase label for display and scripting.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Node => "node",
            Self::Controller => "controller",
            Self::Both => "both",
        }
    }
}

impl std::fmt::Display for DeployRole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Hardware capabilities and target metadata for a single Ozma node board or host.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HardwareSpec {
    pub id: String,
    pub name: String,
    /// CPU architecture (`x86_64`, `aarch64`, `armv7`, `riscv64`).
    pub arch: String,
    /// Operating system (`linux`, `macos`, `windows`).
    pub os: String,
    pub ram_mb: u64,
    pub wifi: bool,
    pub bluetooth: bool,
    pub usb_otg_udc: bool,
    pub video_capture: bool,
    pub desktop_gpu: bool,
    /// Default `ozma-node --profile` value (`hardware`, `vm`, or `desktop`).
    pub default_profile: String,
    /// Default Rust target triple for this board (e.g. `riscv64gc-unknown-linux-gnu`).
    #[serde(default)]
    pub rust_target: String,
    /// Deployment roles well-suited for this board (`node`, `controller`, or both).
    #[serde(default)]
    pub supported_roles: Vec<DeployRole>,
    /// OCI/Docker platform string for controller containers (e.g. `linux/arm64`).
    #[serde(default)]
    pub docker_platform: String,
    /// Optional appliance category (e.g. `kvm-usb` for IP-KVM / USB gadget appliances).
    #[serde(default)]
    pub appliance_kind: Option<String>,
    /// Optional recommended flashing method (e.g. `sd-dd`, `emmc-dd`).
    #[serde(default)]
    pub flash_method: Option<String>,
}

impl HardwareSpec {
    /// Returns `rust_target` if explicitly set, or derives a default triple from `arch` and `os`.
    pub fn effective_rust_target(&self) -> String {
        if !self.rust_target.trim().is_empty() {
            self.rust_target.clone()
        } else {
            default_rust_target(&self.arch, &self.os).to_owned()
        }
    }

    /// Returns `docker_platform` if explicitly set, or derives one from `arch`.
    pub fn effective_docker_platform(&self) -> String {
        if !self.docker_platform.trim().is_empty() {
            self.docker_platform.clone()
        } else {
            docker_platform_for_arch(&self.arch).to_owned()
        }
    }

    /// Returns `supported_roles` if explicitly set, or derives sensible defaults from `ram_mb`.
    pub fn effective_supported_roles(&self) -> Vec<DeployRole> {
        if !self.supported_roles.is_empty() {
            self.supported_roles.clone()
        } else if self.ram_mb <= 512 {
            vec![DeployRole::Node]
        } else {
            vec![DeployRole::Node, DeployRole::Controller]
        }
    }
}

/// Maps `(arch, os)` to the canonical Rust target triple.
pub fn default_rust_target(arch: &str, os: &str) -> &'static str {
    match (arch, os) {
        ("riscv64", "linux") => "riscv64gc-unknown-linux-gnu",
        ("aarch64", "linux") => "aarch64-unknown-linux-gnu",
        ("armv7", "linux") | ("arm", "linux") => "armv7-unknown-linux-gnueabihf",
        ("x86_64", "linux") => "x86_64-unknown-linux-gnu",
        ("aarch64", "macos") => "aarch64-apple-darwin",
        ("x86_64", "macos") => "x86_64-apple-darwin",
        ("x86_64", "windows") => "x86_64-pc-windows-msvc",
        ("aarch64", "windows") => "aarch64-pc-windows-msvc",
        _ => "x86_64-unknown-linux-gnu",
    }
}

/// Maps a normalized CPU architecture to an OCI/Docker `--platform` string.
pub fn docker_platform_for_arch(arch: &str) -> &'static str {
    match arch.trim().to_ascii_lowercase().as_str() {
        "x86_64" | "amd64" => "linux/amd64",
        "aarch64" | "arm64" => "linux/arm64",
        "armv7" | "armv7l" | "arm" => "linux/arm/v7",
        "riscv64" | "riscv64gc" => "linux/riscv64",
        _ => "linux/amd64",
    }
}

/// Returns the built-in catalog of supported hardware boards and generic targets.
pub fn builtin_profiles() -> Vec<HardwareSpec> {
    vec![
        HardwareSpec {
            id: "milkv-duo-s-512m".to_owned(),
            name: "AEF1 Milk-V Duo S 512M-WIFI (SG2000 RISC-V64)".to_owned(),
            arch: "riscv64".to_owned(),
            os: "linux".to_owned(),
            ram_mb: 512,
            wifi: true,
            bluetooth: true,
            usb_otg_udc: true,
            video_capture: false,
            desktop_gpu: false,
            default_profile: "hardware".to_owned(),
            rust_target: "riscv64gc-unknown-linux-gnu".to_owned(),
            supported_roles: vec![DeployRole::Node],
            docker_platform: "linux/riscv64".to_owned(),
            appliance_kind: None,
            flash_method: None,
        },
        HardwareSpec {
            id: "nanokvm-riscv64".to_owned(),
            name: "Sipeed NanoKVM / NanoKVM-PCIe (SG2002 RISC-V64)".to_owned(),
            arch: "riscv64".to_owned(),
            os: "linux".to_owned(),
            ram_mb: 256,
            wifi: false,
            bluetooth: false,
            usb_otg_udc: true,
            video_capture: true,
            desktop_gpu: false,
            default_profile: "hardware".to_owned(),
            rust_target: "riscv64gc-unknown-linux-gnu".to_owned(),
            supported_roles: vec![DeployRole::Node],
            docker_platform: "linux/riscv64".to_owned(),
            appliance_kind: Some("kvm-usb".to_owned()),
            flash_method: Some("sd-dd".to_owned()),
        },
        HardwareSpec {
            id: "pikvm-v4-cm4".to_owned(),
            name: "PiKVM v3/v4 (Raspberry Pi CM4 ARM64)".to_owned(),
            arch: "aarch64".to_owned(),
            os: "linux".to_owned(),
            ram_mb: 2048,
            wifi: true,
            bluetooth: true,
            usb_otg_udc: true,
            video_capture: true,
            desktop_gpu: false,
            default_profile: "hardware".to_owned(),
            rust_target: "aarch64-unknown-linux-gnu".to_owned(),
            supported_roles: vec![DeployRole::Node, DeployRole::Controller],
            docker_platform: "linux/arm64".to_owned(),
            appliance_kind: Some("kvm-usb".to_owned()),
            flash_method: Some("sd-dd".to_owned()),
        },
        HardwareSpec {
            id: "blikvm-cm4".to_owned(),
            name: "BliKVM CM4/v4 (ARM64)".to_owned(),
            arch: "aarch64".to_owned(),
            os: "linux".to_owned(),
            ram_mb: 2048,
            wifi: false,
            bluetooth: false,
            usb_otg_udc: true,
            video_capture: true,
            desktop_gpu: false,
            default_profile: "hardware".to_owned(),
            rust_target: "aarch64-unknown-linux-gnu".to_owned(),
            supported_roles: vec![DeployRole::Node, DeployRole::Controller],
            docker_platform: "linux/arm64".to_owned(),
            appliance_kind: Some("kvm-usb".to_owned()),
            flash_method: Some("sd-dd".to_owned()),
        },
        HardwareSpec {
            id: "tinypilot-rpi4".to_owned(),
            name: "TinyPilot Voyager / Raspberry Pi 4 (ARM64)".to_owned(),
            arch: "aarch64".to_owned(),
            os: "linux".to_owned(),
            ram_mb: 2048,
            wifi: true,
            bluetooth: false,
            usb_otg_udc: true,
            video_capture: true,
            desktop_gpu: false,
            default_profile: "hardware".to_owned(),
            rust_target: "aarch64-unknown-linux-gnu".to_owned(),
            supported_roles: vec![DeployRole::Node, DeployRole::Controller],
            docker_platform: "linux/arm64".to_owned(),
            appliance_kind: Some("kvm-usb".to_owned()),
            flash_method: Some("sd-dd".to_owned()),
        },
        HardwareSpec {
            id: "gl-rm1-comet".to_owned(),
            name: "GL.iNet Comet GL-RM1 (ARM64)".to_owned(),
            arch: "aarch64".to_owned(),
            os: "linux".to_owned(),
            ram_mb: 1024,
            wifi: false,
            bluetooth: false,
            usb_otg_udc: true,
            video_capture: true,
            desktop_gpu: false,
            default_profile: "hardware".to_owned(),
            rust_target: "aarch64-unknown-linux-gnu".to_owned(),
            supported_roles: vec![DeployRole::Node, DeployRole::Controller],
            docker_platform: "linux/arm64".to_owned(),
            appliance_kind: Some("kvm-usb".to_owned()),
            flash_method: Some("emmc-dd".to_owned()),
        },
        HardwareSpec {
            id: "rpi-zero2w".to_owned(),
            name: "Raspberry Pi Zero 2 W (ARM64)".to_owned(),
            arch: "aarch64".to_owned(),
            os: "linux".to_owned(),
            ram_mb: 512,
            wifi: true,
            bluetooth: true,
            usb_otg_udc: true,
            video_capture: false,
            desktop_gpu: false,
            default_profile: "hardware".to_owned(),
            rust_target: "aarch64-unknown-linux-gnu".to_owned(),
            supported_roles: vec![DeployRole::Node],
            docker_platform: "linux/arm64".to_owned(),
            appliance_kind: None,
            flash_method: None,
        },
        HardwareSpec {
            id: "rpi3-arm64".to_owned(),
            name: "Raspberry Pi 3 Model B/B+ (ARM64)".to_owned(),
            arch: "aarch64".to_owned(),
            os: "linux".to_owned(),
            ram_mb: 1024,
            wifi: true,
            bluetooth: true,
            usb_otg_udc: false,
            video_capture: false,
            desktop_gpu: false,
            default_profile: "hardware".to_owned(),
            rust_target: "aarch64-unknown-linux-gnu".to_owned(),
            supported_roles: vec![DeployRole::Node, DeployRole::Controller],
            docker_platform: "linux/arm64".to_owned(),
            appliance_kind: None,
            flash_method: None,
        },
        HardwareSpec {
            id: "rpi3-armv7".to_owned(),
            name: "Raspberry Pi 3 / Zero 2 W 32-bit Pi OS (ARMv7)".to_owned(),
            arch: "armv7".to_owned(),
            os: "linux".to_owned(),
            ram_mb: 1024,
            wifi: true,
            bluetooth: true,
            usb_otg_udc: false,
            video_capture: false,
            desktop_gpu: false,
            default_profile: "hardware".to_owned(),
            rust_target: "armv7-unknown-linux-gnueabihf".to_owned(),
            supported_roles: vec![DeployRole::Node],
            docker_platform: "linux/arm/v7".to_owned(),
            appliance_kind: None,
            flash_method: None,
        },
        HardwareSpec {
            id: "rpi4-arm64".to_owned(),
            name: "Raspberry Pi 4 Model B (ARM64)".to_owned(),
            arch: "aarch64".to_owned(),
            os: "linux".to_owned(),
            ram_mb: 4096,
            wifi: true,
            bluetooth: true,
            usb_otg_udc: true,
            video_capture: false,
            desktop_gpu: true,
            default_profile: "hardware".to_owned(),
            rust_target: "aarch64-unknown-linux-gnu".to_owned(),
            supported_roles: vec![DeployRole::Node, DeployRole::Controller],
            docker_platform: "linux/arm64".to_owned(),
            appliance_kind: None,
            flash_method: None,
        },
        HardwareSpec {
            id: "rpi5-arm64".to_owned(),
            name: "Raspberry Pi 5 (ARM64)".to_owned(),
            arch: "aarch64".to_owned(),
            os: "linux".to_owned(),
            ram_mb: 8192,
            wifi: true,
            bluetooth: true,
            usb_otg_udc: true,
            video_capture: false,
            desktop_gpu: true,
            default_profile: "hardware".to_owned(),
            rust_target: "aarch64-unknown-linux-gnu".to_owned(),
            supported_roles: vec![DeployRole::Node, DeployRole::Controller],
            docker_platform: "linux/arm64".to_owned(),
            appliance_kind: None,
            flash_method: None,
        },
        HardwareSpec {
            id: "rpi-cm4-arm64".to_owned(),
            name: "Raspberry Pi Compute Module 4 (ARM64)".to_owned(),
            arch: "aarch64".to_owned(),
            os: "linux".to_owned(),
            ram_mb: 4096,
            wifi: true,
            bluetooth: true,
            usb_otg_udc: true,
            video_capture: false,
            desktop_gpu: true,
            default_profile: "hardware".to_owned(),
            rust_target: "aarch64-unknown-linux-gnu".to_owned(),
            supported_roles: vec![DeployRole::Node, DeployRole::Controller],
            docker_platform: "linux/arm64".to_owned(),
            appliance_kind: None,
            flash_method: None,
        },
        HardwareSpec {
            id: "rpi-cm5-arm64".to_owned(),
            name: "Raspberry Pi Compute Module 5 (ARM64)".to_owned(),
            arch: "aarch64".to_owned(),
            os: "linux".to_owned(),
            ram_mb: 8192,
            wifi: true,
            bluetooth: true,
            usb_otg_udc: true,
            video_capture: false,
            desktop_gpu: true,
            default_profile: "hardware".to_owned(),
            rust_target: "aarch64-unknown-linux-gnu".to_owned(),
            supported_roles: vec![DeployRole::Node, DeployRole::Controller],
            docker_platform: "linux/arm64".to_owned(),
            appliance_kind: None,
            flash_method: None,
        },
        HardwareSpec {
            id: "x86_64-linux-gnu".to_owned(),
            name: "Generic x86_64 Linux".to_owned(),
            arch: "x86_64".to_owned(),
            os: "linux".to_owned(),
            ram_mb: 8192,
            wifi: false,
            bluetooth: false,
            usb_otg_udc: false,
            video_capture: false,
            desktop_gpu: true,
            default_profile: "desktop".to_owned(),
            rust_target: "x86_64-unknown-linux-gnu".to_owned(),
            supported_roles: vec![DeployRole::Node, DeployRole::Controller],
            docker_platform: "linux/amd64".to_owned(),
            appliance_kind: None,
            flash_method: None,
        },
        HardwareSpec {
            id: "aarch64-linux-gnu".to_owned(),
            name: "Generic ARM64 Linux".to_owned(),
            arch: "aarch64".to_owned(),
            os: "linux".to_owned(),
            ram_mb: 4096,
            wifi: false,
            bluetooth: false,
            usb_otg_udc: false,
            video_capture: false,
            desktop_gpu: false,
            default_profile: "hardware".to_owned(),
            rust_target: "aarch64-unknown-linux-gnu".to_owned(),
            supported_roles: vec![DeployRole::Node, DeployRole::Controller],
            docker_platform: "linux/arm64".to_owned(),
            appliance_kind: None,
            flash_method: None,
        },
        HardwareSpec {
            id: "macos-arm64".to_owned(),
            name: "Apple Silicon macOS (ARM64)".to_owned(),
            arch: "aarch64".to_owned(),
            os: "macos".to_owned(),
            ram_mb: 16384,
            wifi: true,
            bluetooth: true,
            usb_otg_udc: false,
            video_capture: true,
            desktop_gpu: true,
            default_profile: "desktop".to_owned(),
            rust_target: "aarch64-apple-darwin".to_owned(),
            supported_roles: vec![DeployRole::Node, DeployRole::Controller],
            docker_platform: "linux/arm64".to_owned(),
            appliance_kind: None,
            flash_method: None,
        },
        HardwareSpec {
            id: "windows-x86_64".to_owned(),
            name: "Generic Windows x86_64".to_owned(),
            arch: "x86_64".to_owned(),
            os: "windows".to_owned(),
            ram_mb: 16384,
            wifi: true,
            bluetooth: true,
            usb_otg_udc: false,
            video_capture: true,
            desktop_gpu: true,
            default_profile: "desktop".to_owned(),
            rust_target: "x86_64-pc-windows-msvc".to_owned(),
            supported_roles: vec![DeployRole::Node, DeployRole::Controller],
            docker_platform: "linux/amd64".to_owned(),
            appliance_kind: None,
            flash_method: None,
        },
    ]
}

/// Looks up a built-in hardware profile by its `id` (case-insensitive).
pub fn find_profile(id: &str) -> Option<HardwareSpec> {
    let needle = id.trim();
    builtin_profiles()
        .into_iter()
        .find(|spec| spec.id.eq_ignore_ascii_case(needle))
}
