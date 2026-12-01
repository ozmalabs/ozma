//! Discover VMs on a Proxmox VE host via QMP sockets and config files.

use std::io::{self, Read};
use std::path::Path;

use anyhow::Result;
use tracing::{debug, info};

use crate::vm_info::VMInfo;

const MAX_PROXMOX_CONFIG_BYTES: usize = 256 * 1024;

/// Returns `true` when running on a Proxmox VE host.
pub fn is_proxmox() -> bool {
    Path::new("/var/run/qemu-server").exists()
}

/// Discover all running VMs by scanning `/var/run/qemu-server/*.qmp`.
pub fn discover() -> Result<Vec<VMInfo>> {
    let qmp_dir = Path::new("/var/run/qemu-server");
    if !qmp_dir.exists() {
        return Ok(Vec::new());
    }

    let mut entries: Vec<_> = std::fs::read_dir(qmp_dir)?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().map(|x| x == "qmp").unwrap_or(false))
        .collect();
    entries.sort_by_key(|e| e.path());

    let mut vms = Vec::new();

    for entry in entries {
        let path = entry.path();
        let vmid = match path.file_stem().and_then(|s| s.to_str()) {
            Some(s) => s.to_owned(),
            None => continue,
        };

        let conf_path = format!("/etc/pve/qemu-server/{vmid}.conf");
        let mut name = vmid.clone();
        let mut vnc_port: u16 = 0;
        let mut guest_os = String::new();
        let mut has_gpu_passthrough = false;
        let mut pci_devices = Vec::new();

        if let Ok(conf) = read_config(&conf_path) {
            for line in conf.lines() {
                if let Some(rest) = line.strip_prefix("name:") {
                    name = rest.trim().to_owned();
                }
                if let Some(rest) = line.strip_prefix("ostype:") {
                    let ostype = rest.trim();
                    if ostype.starts_with("win") {
                        guest_os = "windows".into();
                    } else if ostype.starts_with('l') {
                        guest_os = "linux".into();
                    }
                }
                if line.starts_with("hostpci") {
                    if line.contains("x-vga=1") {
                        has_gpu_passthrough = true;
                    }
                    if let Some(device) = line.split_once(':').map(|(_, value)| value.trim()) {
                        let device = device.split(',').next().unwrap_or("").trim();
                        if let Some(bdf) = normalize_pci_bdf(device) {
                            pci_devices.push(bdf);
                        }
                    }
                }
            }
            if let Ok(id) = vmid.parse::<u16>() {
                vnc_port = 5900 + id;
            }
        }

        let mut vm = VMInfo::new(&name);
        vm.vm_id = vmid;
        vm.qmp_path = path.to_string_lossy().into_owned();
        vm.vnc_port = vnc_port;
        vm.has_guest_agent = true; // Proxmox always installs qemu-ga
        vm.guest_os = guest_os;
        vm.has_gpu_passthrough = has_gpu_passthrough;
        vm.pci_devices = pci_devices;

        debug!("Proxmox: found VM {} (qmp={})", vm.name, vm.qmp_path);
        vms.push(vm);
    }

    info!("Proxmox: discovered {} VMs", vms.len());
    Ok(vms)
}

fn read_config(path: &str) -> io::Result<String> {
    let file = std::fs::File::open(path)?;
    read_bounded_text(file)
}

fn read_bounded_text(mut reader: impl Read) -> io::Result<String> {
    let mut bytes = Vec::new();
    reader
        .by_ref()
        .take((MAX_PROXMOX_CONFIG_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_PROXMOX_CONFIG_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Proxmox configuration exceeds the 256 KiB limit",
        ));
    }
    String::from_utf8(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn normalize_pci_bdf(value: &str) -> Option<String> {
    let value = if value.matches(':').count() == 1 {
        format!("0000:{value}")
    } else {
        value.to_owned()
    };
    let (domain, rest) = value.split_once(':')?;
    let (bus, rest) = rest.split_once(':')?;
    let (slot, function) = rest.split_once('.')?;
    let domain = u16::from_str_radix(domain, 16).ok()?;
    let bus = u8::from_str_radix(bus, 16).ok()?;
    let slot = u8::from_str_radix(slot, 16).ok()?;
    let function = u8::from_str_radix(function, 16).ok()?;
    (slot <= 0x1f && function <= 7)
        .then(|| format!("{domain:04x}:{bus:02x}:{slot:02x}.{function:x}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn proxmox_config_reader_rejects_oversized_input() {
        let input = vec![b'x'; MAX_PROXMOX_CONFIG_BYTES + 1];
        let error = read_bounded_text(Cursor::new(input)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn proxmox_config_reader_accepts_valid_config() {
        let config = read_bounded_text(Cursor::new(b"name: test\nostype: l26\n".to_vec())).unwrap();
        assert!(config.contains("name: test"));
    }
}
