//! Discover VMs via `virsh` subprocess (no native libvirt binding required).
//!
//! Uses `virsh list --name` to enumerate running domains, then
//! `virsh dumpxml <name>` to extract QMP socket, VNC port, guest-agent
//! channel, GPU passthrough, and OS hints.

use std::path::Path;
use std::process::Stdio;

use anyhow::{Context, Result};
use tokio::io::AsyncReadExt;
use tracing::{debug, info, warn};

use crate::vm_info::VMInfo;

/// Run `virsh <args>` and return stdout as a String.
async fn virsh(args: &[&str]) -> Result<String> {
    const MAX_VIRSH_STDOUT: usize = 4 * 1024 * 1024;
    const MAX_VIRSH_STDERR: usize = 64 * 1024;
    let mut child = tokio::process::Command::new("virsh")
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("virsh not found")?;
    let stdout = child.stdout.take().context("virsh stdout unavailable")?;
    let stderr = child.stderr.take().context("virsh stderr unavailable")?;
    let (stdout_result, stderr_result, status) = tokio::join!(
        async {
            let mut bytes = Vec::new();
            stdout
                .take((MAX_VIRSH_STDOUT + 1) as u64)
                .read_to_end(&mut bytes)
                .await?;
            Ok::<_, std::io::Error>(bytes)
        },
        async {
            let mut bytes = Vec::new();
            stderr
                .take((MAX_VIRSH_STDERR + 1) as u64)
                .read_to_end(&mut bytes)
                .await?;
            Ok::<_, std::io::Error>(bytes)
        },
        child.wait()
    );
    let stdout = stdout_result?;
    let stderr = stderr_result?;
    let status = status?;
    if status.success() && stdout.len() <= MAX_VIRSH_STDOUT {
        Ok(String::from_utf8_lossy(&stdout).into_owned())
    } else {
        let detail = if stdout.len() > MAX_VIRSH_STDOUT {
            format!("stdout exceeded {MAX_VIRSH_STDOUT} bytes")
        } else {
            String::from_utf8_lossy(&stderr).trim().to_owned()
        };
        anyhow::bail!("virsh {} failed: {}", args.join(" "), detail)
    }
}

/// Discover all active VMs via `virsh list --name` + `virsh dumpxml`.
pub async fn discover() -> Result<Vec<VMInfo>> {
    let names_raw = virsh(&["list", "--name"]).await?;
    let names: Vec<&str> = names_raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();

    if names.is_empty() {
        return Ok(Vec::new());
    }

    let mut vms = Vec::new();
    for name in names {
        match parse_domain(name).await {
            Ok(vm) => {
                debug!("libvirt: found VM {}", vm.name);
                vms.push(vm);
            }
            Err(e) => {
                warn!("libvirt: failed to parse domain {}: {}", name, e);
            }
        }
    }

    info!("libvirt: discovered {} VMs", vms.len());
    Ok(vms)
}

async fn parse_domain(name: &str) -> Result<VMInfo> {
    let xml = virsh(&["dumpxml", name]).await?;
    let mut vm = VMInfo::new(name);
    vm.libvirt_domain = Some(name.to_owned());

    // Keep host addresses from the hostdev source block; guest-side addresses
    // describe the virtual slot and must not be registered as host hardware.
    let mut in_pci_hostdev = false;
    let mut in_source = false;
    for line in xml.lines() {
        let line = line.trim();
        if line.starts_with("<hostdev") {
            in_pci_hostdev = line.contains("type='pci'") || line.contains("type=\"pci\"");
            in_source = false;
        } else if in_pci_hostdev && line.starts_with("<source") {
            in_source = true;
        } else if in_pci_hostdev && line.starts_with("</source") {
            in_source = false;
        } else if in_pci_hostdev && line.starts_with("</hostdev") {
            in_pci_hostdev = false;
            in_source = false;
        } else if in_pci_hostdev && in_source && line.starts_with("<address") {
            if let Some(bdf) = pci_bdf_from_xml_address(line) {
                vm.pci_devices.push(bdf);
            }
        }
    }

    // ── QMP socket ────────────────────────────────────────────────────────
    // Provisioned XML uses: <qemu:arg value='socket,id=ozma-mon,path=...'/>
    // with sibling ozma-input/ozma-display chardevs. Parse those first; fall
    // back to older/hand-written qmp chardevs.
    if let Some(path) = chardev_path(&xml, "ozma-mon") {
        vm.qmp_path = path;
    }
    if let Some(path) = chardev_path(&xml, "ozma-input") {
        vm.qmp_input_path = Some(path);
    }
    if vm.qmp_path.is_empty() {
        for line in xml.lines() {
            let line = line.trim();
            if line.contains("qemu:arg") && line.contains("socket") && line.contains("qmp") {
                if let Some(value) = extract_attr(line, "value") {
                    if let Some(p) = value.split("path=").nth(1) {
                        let sock = p.split(',').next().unwrap_or("").trim_matches('\'');
                        if !sock.is_empty() {
                            vm.qmp_path = sock.to_owned();
                        }
                    }
                }
            }
        }
    }

    // Fallback: common libvirt monitor socket paths
    if vm.qmp_path.is_empty() {
        for candidate in [
            format!("/var/lib/libvirt/qemu/domain-{name}/monitor.sock"),
            format!("/tmp/qemu-{name}.qmp"),
            format!("/var/run/libvirt/qemu/{name}.monitor"),
        ] {
            if Path::new(&candidate).exists() {
                vm.qmp_path = candidate;
                break;
            }
        }
    }

    // ── VNC port ──────────────────────────────────────────────────────────
    // <graphics type='vnc' port='5910' .../>
    for line in xml.lines() {
        let line = line.trim();
        if line.contains("type='vnc'") || line.contains("type=\"vnc\"") {
            if let Some(port_str) = extract_attr(line, "port") {
                if let Ok(p) = port_str.parse::<i32>() {
                    if p > 0 {
                        vm.vnc_port = p as u16;
                    }
                }
            }
        }
    }

    // ── Guest agent channel ───────────────────────────────────────────────
    // <target name='org.qemu.guest_agent.0'/>
    if xml.contains("org.qemu.guest_agent.0") {
        vm.has_guest_agent = true;
    }

    // ── GPU passthrough ───────────────────────────────────────────────────
    // <hostdev type='pci'> with <driver name='vfio'/>
    if xml.contains("name='vfio'") || xml.contains("name=\"vfio\"") {
        vm.has_gpu_passthrough = true;
    }
    if !vm.has_gpu_passthrough {
        vm.has_gpu_passthrough = check_vfio_sysfs(&xml);
    }

    // ── Guest OS ──────────────────────────────────────────────────────────
    // <libosinfo:os id='http://microsoft.com/win/10'/>
    for line in xml.lines() {
        let line = line.trim();
        if line.contains("libosinfo") && line.contains("id=") {
            if let Some(id) = extract_attr(line, "id") {
                let id_lc = id.to_lowercase();
                if id_lc.contains("win") {
                    vm.guest_os = "windows".into();
                } else if id_lc.contains("linux")
                    || id_lc.contains("ubuntu")
                    || id_lc.contains("fedora")
                    || id_lc.contains("debian")
                    || id_lc.contains("rhel")
                {
                    vm.guest_os = "linux".into();
                }
            }
        }
    }

    Ok(vm)
}

fn pci_bdf_from_xml_address(line: &str) -> Option<String> {
    let domain = extract_attr(line, "domain")?;
    let bus = extract_attr(line, "bus")?;
    let slot = extract_attr(line, "slot")?;
    let function = extract_attr(line, "function")?;
    let (domain, bus, slot, function) = (
        u16::from_str_radix(domain.trim_start_matches("0x"), 16).ok()?,
        u8::from_str_radix(bus.trim_start_matches("0x"), 16).ok()?,
        u8::from_str_radix(slot.trim_start_matches("0x"), 16).ok()?,
        u8::from_str_radix(function.trim_start_matches("0x"), 16).ok()?,
    );
    (slot <= 0x1f && function <= 7)
        .then(|| format!("{domain:04x}:{bus:02x}:{slot:02x}.{function:x}"))
}

/// Extract the socket path from a `<qemu:arg value='socket,id=<id>,path=...'/>`
/// line. Returns `None` when the chardev is absent.
fn chardev_path(xml: &str, id: &str) -> Option<String> {
    let needle = format!("id={id},");
    for line in xml.lines() {
        let line = line.trim();
        if !line.contains("qemu:arg") || !line.contains("socket,") {
            continue;
        }
        let Some(value) = extract_attr(line, "value") else {
            continue;
        };
        if !value.contains(&needle) {
            continue;
        }
        let Some(path) = value.split("path=").nth(1) else {
            continue;
        };
        let path = path
            .split(',')
            .next()
            .unwrap_or("")
            .trim_matches('\'')
            .trim_matches('"');
        if !path.is_empty() {
            return Some(path.to_owned());
        }
    }
    None
}

/// Extract `key='value'` or `key="value"` from an XML line.
fn extract_attr<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let sq = format!("{key}='");
    let dq = format!("{key}=\"");
    if let Some(start) = line.find(&sq) {
        let rest = &line[start + sq.len()..];
        rest.find('\'').map(|end| &rest[..end])
    } else if let Some(start) = line.find(&dq) {
        let rest = &line[start + dq.len()..];
        rest.find('"').map(|end| &rest[..end])
    } else {
        None
    }
}

/// Check `/sys/bus/pci/devices/<addr>/driver` symlinks for vfio-pci.
fn check_vfio_sysfs(xml: &str) -> bool {
    for line in xml.lines() {
        let line = line.trim();
        if !line.starts_with("<address") {
            continue;
        }
        let domain = extract_attr(line, "domain")
            .unwrap_or("0x0000")
            .trim_start_matches("0x");
        let bus = extract_attr(line, "bus")
            .unwrap_or("0x00")
            .trim_start_matches("0x");
        let slot = extract_attr(line, "slot")
            .unwrap_or("0x00")
            .trim_start_matches("0x");
        let func = extract_attr(line, "function")
            .unwrap_or("0x0")
            .trim_start_matches("0x");

        let pci = format!(
            "{:04}:{:02}:{:02}.{}",
            u32::from_str_radix(domain, 16).unwrap_or(0),
            u32::from_str_radix(bus, 16).unwrap_or(0),
            u32::from_str_radix(slot, 16).unwrap_or(0),
            u32::from_str_radix(func, 16).unwrap_or(0),
        );

        let driver_link = format!("/sys/bus/pci/devices/{pci}/driver");
        if let Ok(target) = std::fs::read_link(&driver_link) {
            if target.to_string_lossy().contains("vfio") {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROVISIONED: &str = r#"<domain type='kvm' xmlns:qemu='http://libvirt.org/schemas/domain/qemu/1.0'>
  <devices/>
  <qemu:commandline>
    <qemu:arg value='-chardev'/>
    <qemu:arg value='socket,id=ozma-mon,path=/run/ozma/qmp/vm-a.sock,server=on,wait=off'/>
    <qemu:arg value='-mon'/>
    <qemu:arg value='chardev=ozma-mon,mode=control'/>
    <qemu:arg value='-chardev'/>
    <qemu:arg value='socket,id=ozma-input,path=/run/ozma/qmp/vm-a-input.sock,server=on,wait=off'/>
    <qemu:arg value='-mon'/>
    <qemu:arg value='chardev=ozma-input,mode=control'/>
    <qemu:arg value='-chardev'/>
    <qemu:arg value='socket,id=ozma-display,path=/run/ozma/qmp/vm-a-display.sock,server=on,wait=off'/>
  </qemu:commandline>
</domain>"#;

    #[test]
    fn parses_ozma_control_and_input_chardevs() {
        assert_eq!(
            chardev_path(PROVISIONED, "ozma-mon").as_deref(),
            Some("/run/ozma/qmp/vm-a.sock")
        );
        assert_eq!(
            chardev_path(PROVISIONED, "ozma-input").as_deref(),
            Some("/run/ozma/qmp/vm-a-input.sock")
        );
        assert_eq!(
            chardev_path(PROVISIONED, "ozma-display").as_deref(),
            Some("/run/ozma/qmp/vm-a-display.sock")
        );
    }

    #[test]
    fn missing_chardev_is_none() {
        assert!(chardev_path("<domain/>", "ozma-mon").is_none());
    }
}
