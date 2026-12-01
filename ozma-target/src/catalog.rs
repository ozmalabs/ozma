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
}

/// Hardware capabilities and target metadata for a single Ozma node board or host.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HardwareSpec {
    pub id: String,
    pub name: String,
    /// CPU architecture (`x86_64`, `aarch64`, `riscv64`).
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
}

/// Maps `(arch, os)` to the canonical Rust target triple.
pub fn default_rust_target(arch: &str, os: &str) -> &'static str {
    match (arch, os) {
        ("riscv64", "linux") => "riscv64gc-unknown-linux-gnu",
        ("aarch64", "linux") => "aarch64-unknown-linux-gnu",
        ("x86_64", "linux") => "x86_64-unknown-linux-gnu",
        ("aarch64", "macos") => "aarch64-apple-darwin",
        ("x86_64", "macos") => "x86_64-apple-darwin",
        ("x86_64", "windows") => "x86_64-pc-windows-msvc",
        ("aarch64", "windows") => "aarch64-pc-windows-msvc",
        _ => "x86_64-unknown-linux-gnu",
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
        },
        HardwareSpec {
            id: "rpi5-arm64".to_owned(),
            name: "Raspberry Pi 5 (ARM64)".to_owned(),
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
