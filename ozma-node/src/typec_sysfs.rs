// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded, read-only Linux Type-C status from the kernel sysfs ABI.
//!
//! This is an OS integration adapter, not a hardware driver. It exposes only
//! two fixed kernel attributes and partner presence; callers cannot supply a
//! relative file path and this adapter never probes I²C or writes sysfs.

use std::path::{Path, PathBuf};

use ozma_device_ir::{
    Bus, BusAction, BusBinding, CompiledArtifact, DeviceInstance, DeviceIo, TypecField, Value,
};
use serde::Serialize;

const DEFAULT_ROOT: &str = "/sys/class/typec";
const MAX_ATTRIBUTE_BYTES: usize = 256;
const ALLOWED_ATTRIBUTES: [&str; 2] = ["power_role", "data_role"];

#[derive(Clone, Debug)]
pub struct TypecSysfs {
    root: PathBuf,
    port: String,
    artifact: CompiledArtifact,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct TypecState {
    pub available: bool,
    pub connected: bool,
    pub port: Option<String>,
    pub role: String,
    pub data_role: Option<String>,
    /// Linux Type-C class sysfs does not report the negotiated contract here.
    pub negotiated_voltage: Option<f64>,
    pub negotiated_current: Option<f64>,
    /// Source capabilities are intentionally not mislabeled as negotiated.
    pub max_voltage: Option<f64>,
    pub max_current: Option<f64>,
    /// No physical voltage/current meter is sampled by this adapter.
    pub actual_voltage: Option<f64>,
    pub actual_current: Option<f64>,
    pub actual_power: Option<f64>,
    pub cable_5a: Option<bool>,
    pub device_type: String,
    pub telemetry_source: &'static str,
    pub error: Option<String>,
}

impl TypecState {
    pub fn unconfigured() -> Self {
        Self::unavailable(None, Some("Type-C sysfs is not configured".into()))
    }

    fn unavailable(port: Option<String>, error: Option<String>) -> Self {
        Self {
            available: false,
            connected: false,
            port,
            role: "none".into(),
            data_role: None,
            negotiated_voltage: None,
            negotiated_current: None,
            max_voltage: None,
            max_current: None,
            actual_voltage: None,
            actual_current: None,
            actual_power: None,
            cable_5a: None,
            device_type: "unknown".into(),
            telemetry_source: "linux_typec_sysfs",
            error,
        }
    }
}

impl TypecSysfs {
    pub fn new(root: impl Into<PathBuf>, port: impl Into<String>) -> Result<Self, String> {
        let root = root.into();
        let port = port.into();
        validate_root(&root)?;
        validate_port_name(&port)?;
        let artifact = crate::device_registry::embedded_catalog()
            .map_err(|error| format!("load embedded Type-C device artifact: {error}"))?
            .into_iter()
            .find(|artifact| artifact.device_id == "linux-typec-port")
            .ok_or_else(|| "embedded linux-typec-port artifact is missing".to_owned())?;
        Ok(Self {
            root,
            port,
            artifact,
        })
    }

    pub fn system(port: impl Into<String>) -> Result<Self, String> {
        Self::new(DEFAULT_ROOT, port)
    }

    pub fn port(&self) -> &str {
        &self.port
    }

    pub fn read_state(&self) -> TypecState {
        #[cfg(not(target_os = "linux"))]
        return TypecState::unavailable(
            Some(self.port.clone()),
            Some("Linux Type-C sysfs is supported only on Linux".into()),
        );

        #[cfg(target_os = "linux")]
        {
            let port_path = self.root.join(&self.port);
            if !port_path.is_dir() {
                return TypecState::unavailable(
                    Some(self.port.clone()),
                    Some("configured Type-C port is unavailable".into()),
                );
            }
            let mut instance = match DeviceInstance::new(&self.artifact.spec) {
                Ok(instance) => instance,
                Err(error) => {
                    return TypecState::unavailable(
                        Some(self.port.clone()),
                        Some(error.to_string()),
                    );
                }
            };
            let mut io = TypecDeviceIo {
                root: &self.root,
                port: &self.port,
            };
            if let Err(error) = instance
                .initialize(&mut io)
                .and_then(|_| instance.sample(&mut io))
            {
                return TypecState::unavailable(Some(self.port.clone()), Some(error.to_string()));
            }
            let values = instance.values();
            let connected = matches!(values.get("connected"), Some(Value::Boolean(true)));
            let role = match values.get("power_role") {
                Some(Value::Integer(1)) => "source",
                Some(Value::Integer(2)) => "sink",
                _ => "none",
            }
            .to_owned();
            let data_role = match values.get("data_role") {
                Some(Value::Integer(1)) => Some("host".to_owned()),
                Some(Value::Integer(2)) => Some("device".to_owned()),
                _ => None,
            };
            TypecState {
                available: true,
                connected,
                port: Some(self.port.clone()),
                role,
                data_role,
                negotiated_voltage: None,
                negotiated_current: None,
                max_voltage: None,
                max_current: None,
                actual_voltage: None,
                actual_current: None,
                actual_power: None,
                cable_5a: None,
                device_type: "unknown".into(),
                telemetry_source: "linux_typec_sysfs",
                error: None,
            }
        }
    }
}

struct TypecDeviceIo<'a> {
    root: &'a Path,
    port: &'a str,
}

impl DeviceIo for TypecDeviceIo<'_> {
    fn perform(
        &mut self,
        binding: &BusBinding,
        action: BusAction,
    ) -> Result<Option<Value>, String> {
        if !matches!(binding.bus, Bus::Typec {}) {
            return Err("Type-C IR adapter received a non-Type-C binding".into());
        }
        let BusAction::TypecRead { field } = action else {
            return Err("Type-C IR adapter supports read-only typed fields".into());
        };
        let port_path = self.root.join(self.port);
        if !port_path.is_dir() {
            return Err("configured Type-C port is unavailable".into());
        }
        let connected = partner_present(&port_path, self.port);
        let value = match field {
            TypecField::Connected => Value::Boolean(connected),
            TypecField::PowerRole => Value::Integer(if connected {
                self.read_attribute("power_role", &port_path)
                    .as_deref()
                    .and_then(normalize_power_role)
                    .map(power_role_code)
                    .unwrap_or(0)
            } else {
                0
            }),
            TypecField::DataRole => Value::Integer(if connected {
                self.read_attribute("data_role", &port_path)
                    .as_deref()
                    .and_then(normalize_data_role)
                    .map(data_role_code)
                    .unwrap_or(0)
            } else {
                0
            }),
        };
        Ok(Some(value))
    }

    fn delay_ms(&mut self, _milliseconds: u32) -> Result<(), String> {
        Ok(())
    }
}

impl TypecDeviceIo<'_> {
    fn read_attribute(&self, attribute: &str, port_path: &Path) -> Option<String> {
        if !ALLOWED_ATTRIBUTES.contains(&attribute) {
            return None;
        }
        let path = port_path.join(attribute);
        if std::fs::symlink_metadata(&path)
            .ok()?
            .file_type()
            .is_symlink()
        {
            return None;
        }
        let file = std::fs::File::open(path).ok()?;
        let mut bytes = Vec::with_capacity(MAX_ATTRIBUTE_BYTES + 1);
        use std::io::Read;
        file.take((MAX_ATTRIBUTE_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() > MAX_ATTRIBUTE_BYTES {
            return None;
        }
        let value = std::str::from_utf8(&bytes).ok()?.trim();
        (!value.is_empty() && value.len() <= MAX_ATTRIBUTE_BYTES).then(|| value.to_owned())
    }
}

fn partner_present(port_path: &Path, port: &str) -> bool {
    let partner = port_path.join(format!("{port}-partner"));
    // Kernel class links are commonly symlinks. Presence is the only fact
    // consumed; the link target is never opened or traversed by this check.
    std::fs::symlink_metadata(partner).is_ok()
}

fn power_role_code(role: &str) -> i64 {
    match role {
        "source" => 1,
        "sink" => 2,
        _ => 0,
    }
}

fn data_role_code(role: &str) -> i64 {
    match role {
        "host" => 1,
        "device" => 2,
        _ => 0,
    }
}

fn validate_root(root: &Path) -> Result<(), String> {
    if !root.is_absolute()
        || root.components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
    {
        return Err("Type-C sysfs root must be an absolute path without . or .. components".into());
    }
    Ok(())
}

fn validate_port_name(port: &str) -> Result<(), String> {
    let digits = port.strip_prefix("port").unwrap_or_default();
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("Type-C port must have the form portN, where N contains only digits".into());
    }
    Ok(())
}

fn normalize_power_role(value: &str) -> Option<&'static str> {
    match value.trim() {
        "source" => Some("source"),
        "sink" => Some("sink"),
        _ => None,
    }
}

fn normalize_data_role(value: &str) -> Option<&'static str> {
    match value.trim() {
        "host" => Some("host"),
        "device" => Some("device"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn fixture() -> (tempfile::TempDir, TypecSysfs, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("typec");
        let port = root.join("port0");
        fs::create_dir_all(&port).unwrap();
        fs::create_dir(port.join("port0-partner")).unwrap();
        fs::write(port.join("power_role"), "source\n").unwrap();
        fs::write(port.join("data_role"), "host\n").unwrap();
        let sysfs = TypecSysfs::new(&root, "port0").unwrap();
        (temp, sysfs, port)
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn reads_fixed_typec_attributes_and_leaves_unavailable_telemetry_unknown() {
        let (_temp, sysfs, _port) = fixture();
        let state = sysfs.read_state();
        assert!(state.available);
        assert!(state.connected);
        assert_eq!(state.role, "source");
        assert_eq!(state.data_role.as_deref(), Some("host"));
        assert_eq!(state.negotiated_voltage, None);
        assert_eq!(state.max_voltage, None);
        assert_eq!(state.actual_power, None);
        assert_eq!(state.cable_5a, None);
        assert_eq!(state.device_type, "unknown");
    }

    #[test]
    #[cfg(all(target_os = "linux", unix))]
    fn partner_class_symlink_counts_as_present() {
        use std::os::unix::fs::symlink;
        let (_temp, sysfs, port) = fixture();
        fs::remove_dir(port.join("port0-partner")).unwrap();
        fs::create_dir(port.join("partner-target")).unwrap();
        symlink(port.join("partner-target"), port.join("port0-partner")).unwrap();
        let state = sysfs.read_state();
        assert!(state.connected);
        assert_eq!(state.role, "source");
        assert_eq!(state.data_role.as_deref(), Some("host"));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn disconnect_clears_connection_scoped_roles() {
        let (_temp, sysfs, port) = fixture();
        fs::remove_dir(port.join("port0-partner")).unwrap();
        let state = sysfs.read_state();
        assert!(state.available);
        assert!(!state.connected);
        assert_eq!(state.role, "none");
        assert_eq!(state.data_role, None);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn unknown_role_text_maps_to_zero_codes() {
        let (_temp, sysfs, port) = fixture();
        fs::write(port.join("power_role"), "future-role\n").unwrap();
        fs::write(port.join("data_role"), "future-role\n").unwrap();
        let state = sysfs.read_state();
        assert!(state.connected);
        assert_eq!(state.role, "none");
        assert_eq!(state.data_role, None);
    }

    #[test]
    fn rejects_unbounded_port_names_and_root_traversal() {
        let temp = tempfile::tempdir().unwrap();
        assert!(TypecSysfs::new(temp.path().join("typec"), "port0/../../etc").is_err());
        assert!(TypecSysfs::new("/sys/class/typec/../usb", "port0").is_err());
        assert!(TypecSysfs::new("relative", "port0").is_err());
    }

    #[cfg(all(target_os = "linux", unix))]
    #[test]
    fn refuses_symlinked_fixed_attribute() {
        use std::os::unix::fs::symlink;
        let (_temp, sysfs, port) = fixture();
        fs::remove_file(port.join("power_role")).unwrap();
        symlink("/etc/passwd", port.join("power_role")).unwrap();
        assert_eq!(sysfs.read_state().role, "none");
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn missing_port_is_unavailable_not_a_disconnected_measurement() {
        let temp = tempfile::tempdir().unwrap();
        let sysfs = TypecSysfs::new(temp.path().join("typec"), "port1").unwrap();
        let state = sysfs.read_state();
        assert!(!state.available);
        assert!(!state.connected);
        assert!(state.error.is_some());
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn oversized_attributes_are_ignored_without_truncated_parsing() {
        let (_temp, sysfs, port) = fixture();
        fs::write(port.join("power_role"), "x".repeat(MAX_ATTRIBUTE_BYTES + 1)).unwrap();
        assert_eq!(sysfs.read_state().role, "none");
    }
}
