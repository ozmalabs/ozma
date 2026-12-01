use std::fs;
use std::io::Read;
use std::path::Path;

use crate::catalog::{
    default_rust_target, docker_platform_for_arch, find_profile, DeployRole, HardwareSpec,
};

/// Probes the local host root (`/`) using `std::env::consts::{ARCH, OS}`.
pub fn detect_hardware() -> HardwareSpec {
    detect_hardware_with_root(Path::new("/"))
}

/// Probes hardware capabilities under an injectable sysfs/procfs `root` using the
/// compiled host `ARCH` and `OS`.
pub fn detect_hardware_with_root(root: &Path) -> HardwareSpec {
    detect_hardware_with_env(root, std::env::consts::ARCH, std::env::consts::OS)
}

/// Probes hardware capabilities under `root` with explicit `host_arch` and `host_os`
/// overrides (primarily for deterministic cross-platform tests).
pub fn detect_hardware_with_env(root: &Path, host_arch: &str, host_os: &str) -> HardwareSpec {
    let dt_model = read_device_tree_text(root, "proc/device-tree/model");
    let dt_compatible = read_device_tree_text(root, "proc/device-tree/compatible");
    let mem_mb = read_meminfo_mb(root);
    let usb_otg_udc = dir_has_entries(&root.join("sys/class/udc"));
    let bluetooth = dir_has_entries(&root.join("sys/class/bluetooth"));
    let wifi = probe_wifi(&root.join("sys/class/net"));
    let video_capture = probe_video_capture(&root.join("dev"));

    let arch = normalize_arch(host_arch);
    let os = normalize_os(host_os);

    let matched = dt_model
        .as_deref()
        .and_then(|m| match_device_tree_profile(m, &arch))
        .or_else(|| {
            dt_compatible
                .as_deref()
                .and_then(|c| match_device_tree_profile(c, &arch))
        });

    if let Some(mut spec) = matched {
        if let Some(mb) = mem_mb {
            spec.ram_mb = mb;
        }
        spec.wifi |= wifi;
        spec.bluetooth |= bluetooth;
        spec.usb_otg_udc |= usb_otg_udc;
        spec.video_capture |= video_capture;
        return spec;
    }

    let ram_mb = mem_mb.unwrap_or_else(|| default_ram_mb(&arch, &os));
    let has_drm = dir_has_entries(&root.join("sys/class/drm"));
    let desktop_gpu =
        os == "macos" || os == "windows" || (os == "linux" && arch == "x86_64") || has_drm;

    let default_profile = if os == "linux" && (ram_mb <= 1024 || usb_otg_udc || !desktop_gpu) {
        "hardware".to_owned()
    } else {
        "desktop".to_owned()
    };

    let name = dt_model.unwrap_or_else(|| format!("Detected {arch} {os} host"));
    let rust_target = default_rust_target(&arch, &os).to_owned();
    let supported_roles = if ram_mb <= 512 {
        vec![DeployRole::Node]
    } else {
        vec![DeployRole::Node, DeployRole::Controller]
    };
    let docker_platform = docker_platform_for_arch(&arch).to_owned();

    HardwareSpec {
        id: format!("detected-{arch}-{os}"),
        name,
        arch,
        os,
        ram_mb,
        wifi,
        bluetooth,
        usb_otg_udc,
        video_capture,
        desktop_gpu,
        default_profile,
        rust_target,
        supported_roles,
        docker_platform,
        appliance_kind: None,
        flash_method: None,
    }
}

fn match_device_tree_profile(model: &str, normalized_arch: &str) -> Option<HardwareSpec> {
    let lower = model.to_ascii_lowercase();
    let profile_id = if lower.contains("nanokvm") || lower.contains("sg2002") {
        "nanokvm-riscv64"
    } else if lower.contains("pikvm") {
        "pikvm-v4-cm4"
    } else if lower.contains("blikvm") {
        "blikvm-cm4"
    } else if lower.contains("tinypilot") {
        "tinypilot-rpi4"
    } else if lower.contains("gl-rm1") {
        "gl-rm1-comet"
    } else if lower.contains("milkv") || lower.contains("duo s") || lower.contains("sg2000") {
        "milkv-duo-s-512m"
    } else if normalized_arch == "armv7"
        && (lower.contains("raspberry pi 3")
            || lower.contains("raspberry pi zero 2")
            || lower.contains("raspberry pi"))
    {
        "rpi3-armv7"
    } else if lower.contains("compute module 5") {
        "rpi-cm5-arm64"
    } else if lower.contains("compute module 4") {
        "rpi-cm4-arm64"
    } else if lower.contains("raspberry pi 5") {
        "rpi5-arm64"
    } else if lower.contains("raspberry pi 4") {
        "rpi4-arm64"
    } else if lower.contains("raspberry pi 3") {
        "rpi3-arm64"
    } else if lower.contains("raspberry pi zero 2") {
        "rpi-zero2w"
    } else {
        return None;
    };

    find_profile(profile_id)
}

fn read_device_tree_text(root: &Path, rel: &str) -> Option<String> {
    let bytes = read_bounded(root.join(rel), 64 * 1024)?;
    let text = String::from_utf8_lossy(&bytes);
    let trimmed = text.trim_matches(|c: char| c == '\0' || c.is_whitespace());
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn read_meminfo_mb(root: &Path) -> Option<u64> {
    let content = String::from_utf8(read_bounded(root.join("proc/meminfo"), 256 * 1024)?).ok()?;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            let kb: u64 = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse().ok())?;
            if kb > 0 {
                return Some((kb / 1024).max(1));
            }
        }
    }
    None
}

fn read_bounded(path: impl AsRef<Path>, limit: u64) -> Option<Vec<u8>> {
    let mut file = fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

fn dir_has_entries(path: &Path) -> bool {
    fs::read_dir(path)
        .map(|mut entries| entries.next().is_some())
        .unwrap_or(false)
}

fn probe_wifi(net_dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(net_dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with("wlan") || name_str.starts_with("wl") {
            return true;
        }
        if entry.path().join("wireless").is_dir() {
            return true;
        }
    }
    false
}

fn probe_video_capture(dev_dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dev_dir) else {
        return false;
    };
    entries
        .flatten()
        .any(|entry| entry.file_name().to_string_lossy().starts_with("video"))
}

fn normalize_arch(arch: &str) -> String {
    match arch.trim().to_ascii_lowercase().as_str() {
        "x86_64" | "amd64" => "x86_64".to_owned(),
        "aarch64" | "arm64" => "aarch64".to_owned(),
        "armv7l" | "armv7" | "arm" => "armv7".to_owned(),
        "riscv64" | "riscv64gc" => "riscv64".to_owned(),
        other => other.to_owned(),
    }
}

fn normalize_os(os: &str) -> String {
    match os.trim().to_ascii_lowercase().as_str() {
        "linux" => "linux".to_owned(),
        "macos" | "darwin" => "macos".to_owned(),
        "windows" => "windows".to_owned(),
        other => other.to_owned(),
    }
}

fn default_ram_mb(arch: &str, os: &str) -> u64 {
    match (arch, os) {
        ("riscv64", _) | ("armv7", _) => 1024,
        ("aarch64", "linux") => 4096,
        _ => 8192,
    }
}
