// SPDX-License-Identifier: AGPL-3.0-only
//! Registration input: the direct-registration body (`api.DirectRegisterRequest`
//! and the field conversions in `register_node`) and the discovery
//! `nodeRegistration` record (`nodes.upsert`).
//!
//! The body is the one `ozma-node` sends (`registration.rs`
//! `registration_payload_with_csr`, TXT values from `main.rs`
//! `build_txt_with_mesh`): every TXT value is a string. Parsing follows
//! Pydantic's lax mode for the Python field types, so a body Python accepts is
//! accepted here and a body Python rejects with 422 is rejected with 422.
//! Unknown keys are ignored, as in Pydantic.
//!
//! D7: `display_outputs`, `camera_streams` and `pci_devices` carry JSON in a
//! string. Python `json.loads` them unguarded (500 on bad input). Here they
//! must parse and have the documented shape, else 400 with a typed code.

use serde::Deserialize;
use serde_json::{Map, Value};

use super::clock::monotonic_seconds;
use super::info::{NodeInfo, MACHINE_CLASSES};
use super::protocol::{negotiate_protocol, PROTOCOL_MAJOR, PROTOCOL_MINOR};

/// One Pydantic-style validation issue (422 body item).
#[derive(Debug, Clone, PartialEq)]
pub struct ValidationIssue {
    pub loc: Vec<String>,
    pub msg: String,
    pub kind: &'static str,
}

impl ValidationIssue {
    fn new(field: &str, msg: impl Into<String>, kind: &'static str) -> Self {
        ValidationIssue {
            loc: vec!["body".into(), field.into()],
            msg: msg.into(),
            kind,
        }
    }

    pub fn to_json(&self) -> Value {
        serde_json::json!({"loc": self.loc, "msg": self.msg, "type": self.kind})
    }
}

/// Why a registration body was refused.
#[derive(Debug, Clone, PartialEq)]
pub enum RequestError {
    /// 422: the body does not fit the request model.
    Validation(Vec<ValidationIssue>),
    /// 400 with `{"detail": {"code", "message"}}` (D7 field content).
    Field { code: &'static str, message: String },
    /// 400 `unsupported_protocol`.
    UnsupportedProtocol { major: i64, minor: i64 },
}

/// `DirectRegisterRequest` after type validation.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RegisterRequest {
    pub id: String,
    pub host: String,
    pub port: i64,
    pub proto: String,
    pub protocol: Option<Map<String, Value>>,
    pub role: String,
    pub hw: String,
    pub fw: String,
    pub cap: String,
    pub stream_port: String,
    pub stream_path: String,
    pub vnc_host: String,
    pub vnc_port: String,
    pub api_port: String,
    pub api_token: String,
    pub audio_type: String,
    pub audio_sink: String,
    pub audio_vban_port: String,
    pub mic_vban_port: String,
    pub capture_device: String,
    pub machine_class: String,
    pub display_outputs: String,
    pub camera_streams: String,
    pub frigate_host: String,
    pub frigate_port: String,
    pub vm_guest_ip: String,
    pub pci_devices: String,
    pub seat_id: String,
    pub mesh_transports: Vec<String>,
    pub mesh_quic_port: String,
    pub mesh_quic_fingerprint: String,
    pub mesh_ca_csr: String,
    pub mesh_node_id: String,
    pub mesh_enrollment_token: String,
}

/// Pydantic lax `int`: an integer, an integral float or a decimal string.
fn lax_int(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().filter(|f| f.fract() == 0.0 && f.abs() < 9.0e15).map(|f| f as i64)),
        Value::Bool(b) => Some(i64::from(*b)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// `str.isdigit()` restricted to ASCII, then `int()`.
fn digits(s: &str) -> Option<i64> {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
        s.parse::<i64>().ok()
    } else {
        None
    }
}

fn opt_str(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_string())
}

/// `mesh_ca.validate_node_id`: one lowercase DNS label.
fn valid_mesh_node_id(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 63
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
        && b[0] != b'-'
        && b[b.len() - 1] != b'-'
}

impl RegisterRequest {
    /// Validate a JSON body against the request model.
    pub fn from_json(body: &Value) -> Result<Self, RequestError> {
        let Some(obj) = body.as_object() else {
            return Err(RequestError::Validation(vec![ValidationIssue {
                loc: vec!["body".into()],
                msg: "Input should be a valid dictionary or object to extract fields from".into(),
                kind: "model_attributes_type",
            }]));
        };
        let mut issues = Vec::new();
        let mut text = |field: &str, default: Option<&str>| -> String {
            match obj.get(field) {
                None => match default {
                    Some(d) => d.to_string(),
                    None => {
                        issues.push(ValidationIssue::new(field, "Field required", "missing"));
                        String::new()
                    }
                },
                Some(Value::String(s)) => s.clone(),
                Some(_) => {
                    issues.push(ValidationIssue::new(field, "Input should be a valid string", "string_type"));
                    String::new()
                }
            }
        };
        let mut r = RegisterRequest {
            id: text("id", None),
            host: text("host", None),
            proto: text("proto", Some("1")),
            role: text("role", Some("compute")),
            hw: text("hw", Some("unknown")),
            fw: text("fw", Some("unknown")),
            cap: text("cap", Some("")),
            stream_port: text("stream_port", Some("")),
            stream_path: text("stream_path", Some("")),
            vnc_host: text("vnc_host", Some("")),
            vnc_port: text("vnc_port", Some("")),
            api_port: text("api_port", Some("")),
            api_token: text("api_token", Some("")),
            audio_type: text("audio_type", Some("")),
            audio_sink: text("audio_sink", Some("")),
            audio_vban_port: text("audio_vban_port", Some("")),
            mic_vban_port: text("mic_vban_port", Some("")),
            capture_device: text("capture_device", Some("")),
            machine_class: text("machine_class", Some("workstation")),
            display_outputs: text("display_outputs", Some("")),
            camera_streams: text("camera_streams", Some("")),
            frigate_host: text("frigate_host", Some("")),
            frigate_port: text("frigate_port", Some("")),
            vm_guest_ip: text("vm_guest_ip", Some("")),
            pci_devices: text("pci_devices", Some("")),
            seat_id: text("seat_id", Some("")),
            mesh_quic_port: text("mesh_quic_port", Some("")),
            mesh_quic_fingerprint: text("mesh_quic_fingerprint", Some("")),
            mesh_ca_csr: text("mesh_ca_csr", Some("")),
            mesh_node_id: text("mesh_node_id", Some("")),
            mesh_enrollment_token: text("mesh_enrollment_token", Some("")),
            ..Default::default()
        };
        r.port = match obj.get("port") {
            None => 7331,
            Some(v) => lax_int(v).unwrap_or_else(|| {
                issues.push(ValidationIssue::new("port", "Input should be a valid integer", "int_parsing"));
                0
            }),
        };
        r.protocol = match obj.get("protocol") {
            None | Some(Value::Null) => None,
            Some(Value::Object(m)) => {
                if m.values().all(|v| lax_int(v).is_some()) {
                    Some(m.clone())
                } else {
                    issues.push(ValidationIssue::new("protocol", "Input should be a valid integer", "int_parsing"));
                    None
                }
            }
            Some(_) => {
                issues.push(ValidationIssue::new("protocol", "Input should be a valid dictionary", "dict_type"));
                None
            }
        };
        r.mesh_transports = match obj.get("mesh_transports") {
            None => vec!["wg".into()],
            Some(Value::Array(items)) if items.iter().all(Value::is_string) => {
                items.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()
            }
            Some(_) => {
                issues.push(ValidationIssue::new("mesh_transports", "Input should be a valid list of strings", "list_type"));
                Vec::new()
            }
        };
        // Contract `nodeId`: 1 to 256 characters (Python accepts any string).
        if issues.is_empty() && (r.id.is_empty() || r.id.chars().count() > 256) {
            issues.push(ValidationIssue::new("id", "node id must be 1 to 256 characters", "string_length"));
        }
        let mesh_node_id = r.mesh_node_id.trim().to_string();
        if !mesh_node_id.is_empty() && !valid_mesh_node_id(&mesh_node_id) {
            issues.push(ValidationIssue::new(
                "mesh_node_id",
                "Value error, mesh node id must be a lowercase DNS label: 1-63 chars, letters digits and hyphens, no leading/trailing hyphen",
                "value_error",
            ));
        }
        r.mesh_node_id = mesh_node_id;
        if issues.is_empty() {
            Ok(r)
        } else {
            Err(RequestError::Validation(issues))
        }
    }

    /// The requested protocol pair (`protocol`, else legacy `proto` as major.0).
    pub fn requested_protocol(&self) -> (i64, i64) {
        match &self.protocol {
            Some(p) => (
                p.get("major").and_then(lax_int).unwrap_or(PROTOCOL_MAJOR),
                p.get("minor").and_then(lax_int).unwrap_or(0),
            ),
            None => (digits(&self.proto).unwrap_or(PROTOCOL_MAJOR), 0),
        }
    }

    /// Convert to a node, as `register_node` builds its `NodeInfo`.
    pub fn to_registration(&self) -> Result<NodeRegistration, RequestError> {
        let (major, minor) = self.requested_protocol();
        let (proto_major, proto_minor) =
            negotiate_protocol(major, minor).ok_or(RequestError::UnsupportedProtocol { major, minor })?;
        let display_outputs = json_objects(&self.display_outputs, "invalid_display_outputs", "display_outputs")?;
        let camera_streams = json_objects(&self.camera_streams, "invalid_camera_streams", "camera_streams")?;
        let pci_devices = json_strings(&self.pci_devices)?;

        let mut transports: Vec<String> = Vec::new();
        for entry in &self.mesh_transports {
            let value = entry.trim().to_lowercase();
            if !value.is_empty() && !transports.contains(&value) {
                transports.push(value);
            }
        }
        if transports.is_empty() {
            transports.push("wg".into());
        }
        let mesh_quic_port = digits(&self.mesh_quic_port).filter(|p| (1..=65535).contains(p));
        let fingerprint = self.mesh_quic_fingerprint.trim().to_lowercase();
        let mesh_quic_fingerprint = (fingerprint.len() == 64
            && fingerprint.bytes().all(|b| b.is_ascii_hexdigit()))
        .then_some(fingerprint);
        let stream_port = digits(&self.stream_port);

        let mut node = NodeInfo::new(self.id.clone(), self.host.clone());
        node.port = self.port;
        node.role = self.role.clone();
        node.hw = self.hw.clone();
        node.fw_version = self.fw.clone();
        node.proto_version = proto_major;
        node.proto_major = Some(proto_major);
        node.proto_minor = Some(proto_minor);
        node.capabilities = self
            .cap
            .split(',')
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(str::to_string)
            .collect();
        node.last_seen = monotonic_seconds();
        node.vnc_host = opt_str(&self.vnc_host);
        node.vnc_port = digits(&self.vnc_port);
        node.stream_port = stream_port;
        node.stream_path = opt_str(&self.stream_path);
        node.api_port = digits(&self.api_port).or(stream_port);
        node.audio_type = opt_str(&self.audio_type);
        node.audio_sink = opt_str(&self.audio_sink);
        node.audio_vban_port = digits(&self.audio_vban_port);
        node.mic_vban_port = digits(&self.mic_vban_port);
        node.capture_device = opt_str(&self.capture_device);
        node.machine_class = if MACHINE_CLASSES.contains(&self.machine_class.as_str()) {
            self.machine_class.clone()
        } else {
            "workstation".into()
        };
        node.display_outputs = display_outputs;
        node.camera_streams = camera_streams;
        node.frigate_host = opt_str(&self.frigate_host);
        node.frigate_port = digits(&self.frigate_port);
        node.direct_registered = true;
        node.registration_source = "direct".into();
        node.vm_guest_ip = opt_str(&self.vm_guest_ip);
        node.pci_devices = pci_devices;
        node.seat_id = self.seat_id.trim().to_string();
        node.mesh_transports = transports;
        node.mesh_quic_port = mesh_quic_port;
        node.mesh_quic_fingerprint = mesh_quic_fingerprint;
        Ok(NodeRegistration {
            node,
            api_token: self.api_token.trim().to_string(),
        })
    }
}

fn parse_json_list(raw: &str, code: &'static str, field: &str) -> Result<Vec<Value>, RequestError> {
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Array(items)) => Ok(items),
        _ => Err(RequestError::Field {
            code,
            message: format!("{field} must be a JSON-encoded array"),
        }),
    }
}

fn json_objects(raw: &str, code: &'static str, field: &str) -> Result<Vec<Map<String, Value>>, RequestError> {
    let items = parse_json_list(raw, code, field)?;
    items
        .into_iter()
        .map(|v| match v {
            Value::Object(m) => Ok(m),
            _ => Err(RequestError::Field {
                code,
                message: format!("{field} entries must be JSON objects"),
            }),
        })
        .collect()
}

fn json_strings(raw: &str) -> Result<Vec<String>, RequestError> {
    let items = parse_json_list(raw, "invalid_pci_devices", "pci_devices")?;
    items
        .into_iter()
        .map(|v| match v {
            Value::String(s) => Ok(s),
            _ => Err(RequestError::Field {
                code: "invalid_pci_devices",
                message: "pci_devices entries must be strings".into(),
            }),
        })
        .collect()
}

/// A validated node from direct registration or discovery, with the token
/// the caller supplied (direct registration only).
#[derive(Debug, Clone, PartialEq)]
pub struct NodeRegistration {
    pub node: NodeInfo,
    pub api_token: String,
}

/// The contract `nodeRegistration` record (`nodes.upsert`): node fields a
/// discovery source may set. Controller-owned fields (owner, sharing, seat
/// config, tokens) are not part of it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContractRegistration {
    id: String,
    host: String,
    port: i64,
    role: String,
    hw: String,
    fw_version: String,
    proto_version: i64,
    proto_major: Option<i64>,
    proto_minor: Option<i64>,
    #[serde(default)]
    capabilities: Vec<String>,
    machine_class: Option<String>,
    #[serde(default)]
    display_outputs: Vec<Map<String, Value>>,
    vnc_host: Option<String>,
    vnc_port: Option<i64>,
    stream_port: Option<i64>,
    stream_path: Option<String>,
    api_port: Option<i64>,
    audio_type: Option<String>,
    audio_sink: Option<String>,
    audio_vban_port: Option<i64>,
    mic_vban_port: Option<i64>,
    capture_device: Option<String>,
    #[serde(default)]
    camera_streams: Vec<Map<String, Value>>,
    frigate_host: Option<String>,
    frigate_port: Option<i64>,
    seat_id: Option<String>,
    mesh_transports: Option<Vec<String>>,
    mesh_quic_port: Option<i64>,
    mesh_quic_fingerprint: Option<String>,
    sunshine_port: Option<i64>,
    vm_guest_ip: Option<String>,
    #[serde(default)]
    pci_devices: Vec<String>,
}

impl NodeRegistration {
    /// Parse a contract `nodeRegistration` (discovery, `nodes.upsert`).
    pub fn from_contract(value: &Value) -> Result<Self, String> {
        let r: ContractRegistration = serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
        if r.id.is_empty() || r.id.chars().count() > 256 {
            return Err("id must be 1 to 256 characters".into());
        }
        if let (Some(major), Some(minor)) = (r.proto_major, r.proto_minor) {
            if negotiate_protocol(major, minor).is_none() {
                return Err(format!(
                    "Node protocol {major}.{minor} is not compatible with {PROTOCOL_MAJOR}.{PROTOCOL_MINOR}"
                ));
            }
        }
        let mut node = NodeInfo::new(r.id, r.host);
        node.port = r.port;
        node.role = r.role;
        node.hw = r.hw;
        node.fw_version = r.fw_version;
        node.proto_version = r.proto_version;
        node.proto_major = r.proto_major;
        node.proto_minor = r.proto_minor.map(|m| m.min(PROTOCOL_MINOR));
        node.capabilities = r.capabilities;
        node.machine_class = r
            .machine_class
            .filter(|m| MACHINE_CLASSES.contains(&m.as_str()))
            .unwrap_or_else(|| "workstation".into());
        node.display_outputs = r.display_outputs;
        node.vnc_host = r.vnc_host;
        node.vnc_port = r.vnc_port;
        node.stream_port = r.stream_port;
        node.stream_path = r.stream_path;
        node.api_port = r.api_port;
        node.audio_type = r.audio_type;
        node.audio_sink = r.audio_sink;
        node.audio_vban_port = r.audio_vban_port;
        node.mic_vban_port = r.mic_vban_port;
        node.capture_device = r.capture_device;
        node.camera_streams = r.camera_streams;
        node.frigate_host = r.frigate_host;
        node.frigate_port = r.frigate_port;
        node.seat_id = r.seat_id.unwrap_or_default();
        node.mesh_transports = r.mesh_transports.filter(|t| !t.is_empty()).unwrap_or_else(|| vec!["wg".into()]);
        node.mesh_quic_port = r.mesh_quic_port;
        node.mesh_quic_fingerprint = r.mesh_quic_fingerprint;
        node.sunshine_port = r.sunshine_port;
        node.vm_guest_ip = r.vm_guest_ip;
        node.pci_devices = r.pci_devices;
        Ok(NodeRegistration {
            node,
            api_token: String::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn hardware() -> Value {
        json!({
            "id": "hw-1._ozma._udp.local.", "host": "192.0.2.10", "port": 7331,
            "protocol": {"major": 1, "minor": 0}, "proto": "1", "proto_major": "1",
            "role": "compute", "hw": "milkv-duos", "fw": "0.1.0", "cap": "hid,video,audio",
            "mesh_transports": ["wg", "quic"], "mesh_quic_port": "51821",
            "mesh_quic_fingerprint": "ab".repeat(32), "api_port": "7382", "quic_port": "7384",
            "machine_class": "workstation", "capture_device": "/dev/video0",
            "display_outputs": "[]", "pci_devices": "[]", "stream_port": "7382",
            "stream_path": "/stream/stream.m3u8", "audio_type": "", "audio_sink": "",
            "api_token": "replay-hw-node-token-1"
        })
    }

    #[test]
    fn ozma_node_body_converts_like_python() {
        let reg = RegisterRequest::from_json(&hardware()).unwrap().to_registration().unwrap();
        let n = reg.node;
        assert_eq!(n.capabilities, vec!["hid", "video", "audio"]);
        assert_eq!(n.api_port, Some(7382));
        assert_eq!(n.mesh_quic_port, Some(51821));
        assert_eq!(n.mesh_transports, vec!["wg", "quic"]);
        assert_eq!((n.proto_major, n.proto_minor), (Some(1), Some(0)));
        assert_eq!(reg.api_token, "replay-hw-node-token-1");
        assert!(n.direct_registered);
    }

    #[test]
    fn protocol_negotiation_and_legacy_proto() {
        let mut b = hardware();
        b["protocol"] = json!({"major": 2, "minor": 0});
        let err = RegisterRequest::from_json(&b).unwrap().to_registration().unwrap_err();
        assert_eq!(err, RequestError::UnsupportedProtocol { major: 2, minor: 0 });
        b["protocol"] = json!({"major": 1, "minor": 7});
        let n = RegisterRequest::from_json(&b).unwrap().to_registration().unwrap().node;
        assert_eq!(n.proto_minor, Some(0));
        let legacy = json!({"id": "l", "host": "h", "proto": "1"});
        let n = RegisterRequest::from_json(&legacy).unwrap().to_registration().unwrap().node;
        assert_eq!((n.proto_version, n.proto_major, n.proto_minor), (1, Some(1), Some(0)));
    }

    #[test]
    fn invalid_mesh_port_and_fingerprint_are_dropped() {
        let mut b = hardware();
        b["mesh_quic_port"] = json!("99999");
        b["mesh_quic_fingerprint"] = json!("zz");
        let n = RegisterRequest::from_json(&b).unwrap().to_registration().unwrap().node;
        assert_eq!(n.mesh_quic_port, None);
        assert_eq!(n.mesh_quic_fingerprint, None);
    }

    #[test]
    fn type_errors_are_422() {
        assert!(matches!(RegisterRequest::from_json(&json!({"id": "x"})), Err(RequestError::Validation(_))));
        assert!(matches!(
            RegisterRequest::from_json(&json!({"id": "x", "host": "h", "cap": 5})),
            Err(RequestError::Validation(_))
        ));
        assert!(matches!(RegisterRequest::from_json(&json!([1])), Err(RequestError::Validation(_))));
        assert!(matches!(
            RegisterRequest::from_json(&json!({"id": "x", "host": "h", "mesh_node_id": "Bad.Id"})),
            Err(RequestError::Validation(_))
        ));
    }

    #[test]
    fn d7_malformed_json_fields_are_400() {
        for (field, bad) in [
            ("display_outputs", "[not json"),
            ("display_outputs", "{\"a\": 1}"),
            ("display_outputs", "[1]"),
            ("camera_streams", "nope"),
            ("pci_devices", "[1]"),
            ("pci_devices", "null"),
        ] {
            let b = json!({"id": "x", "host": "h", field: bad});
            let err = RegisterRequest::from_json(&b).unwrap().to_registration().unwrap_err();
            assert!(matches!(err, RequestError::Field { .. }), "{field}={bad}");
        }
    }
}
