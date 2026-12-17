// SPDX-License-Identifier: AGPL-3.0-only
//! `NodeInfo` (`controller/state.py`) and its JSON views.
//!
//! Three views exist:
//! * [`NodeInfo::legacy_dict`]: `NodeInfo.to_dict()`, used by the
//!   registration response, `/api/v1/status` and the event-stream snapshot.
//! * [`NodeInfo::api_dict`]: the list/detail route body (`to_dict()` plus
//!   `hid_active` and `displays`).
//! * [`NodeInfo::view`]: the core contract `nodeView` (rpc and events):
//!   `to_dict()` plus `hid_active`, `stream_port` and `stream_path`.
//!
//! No view carries a token: tokens live only in the [`super::TokenStore`].

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

/// Machine classes accepted for `machine_class` (`state.MACHINE_CLASSES`).
pub const MACHINE_CLASSES: &[&str] = &["workstation", "server", "kiosk", "camera"];

fn default_one() -> i64 {
    1
}

fn default_transports() -> Vec<String> {
    vec!["wg".to_string()]
}

fn default_machine_class() -> String {
    "workstation".to_string()
}

/// One registered node. Integer fields keep Python's "0 means unset"
/// truthiness in the views.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeInfo {
    pub id: String,
    pub host: String,
    pub port: i64,
    pub role: String,
    pub hw: String,
    pub fw_version: String,
    pub proto_version: i64,
    #[serde(default)]
    pub proto_major: Option<i64>,
    #[serde(default)]
    pub proto_minor: Option<i64>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default = "default_machine_class")]
    pub machine_class: String,
    /// `time.monotonic()` seconds of the last registration or heartbeat.
    #[serde(default)]
    pub last_seen: f64,
    #[serde(default)]
    pub display_outputs: Vec<Map<String, Value>>,
    #[serde(default)]
    pub vnc_host: Option<String>,
    #[serde(default)]
    pub vnc_port: Option<i64>,
    #[serde(default)]
    pub stream_port: Option<i64>,
    #[serde(default)]
    pub stream_path: Option<String>,
    #[serde(default)]
    pub api_port: Option<i64>,
    #[serde(default)]
    pub audio_type: Option<String>,
    #[serde(default)]
    pub audio_sink: Option<String>,
    #[serde(default)]
    pub audio_vban_port: Option<i64>,
    #[serde(default)]
    pub mic_vban_port: Option<i64>,
    #[serde(default)]
    pub capture_device: Option<String>,
    #[serde(default)]
    pub camera_streams: Vec<Map<String, Value>>,
    #[serde(default)]
    pub frigate_host: Option<String>,
    #[serde(default)]
    pub frigate_port: Option<i64>,
    #[serde(default)]
    pub owner_user_id: String,
    #[serde(default)]
    pub direct_registered: bool,
    /// How the node entered the registry (`nodeView.registration_source`,
    /// core minor 3, NODE-LIVENESS): `direct`, `mdns`, `auto_configure` or
    /// `phone`. Empty in state written before C7: derived from
    /// `direct_registered`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub registration_source: String,
    #[serde(default = "default_one")]
    pub seat_count: i64,
    #[serde(default)]
    pub seat_config: Map<String, Value>,
    #[serde(default)]
    pub owner_id: String,
    #[serde(default)]
    pub shared_with: Vec<String>,
    #[serde(default)]
    pub share_permissions: Map<String, Value>,
    #[serde(default)]
    pub parent_node_id: String,
    #[serde(default)]
    pub seat_id: String,
    #[serde(default = "default_transports")]
    pub mesh_transports: Vec<String>,
    #[serde(default)]
    pub mesh_quic_port: Option<i64>,
    #[serde(default)]
    pub mesh_quic_fingerprint: Option<String>,
    #[serde(default)]
    pub sunshine_port: Option<i64>,
    #[serde(default)]
    pub vm_guest_ip: Option<String>,
    #[serde(default)]
    pub pci_devices: Vec<String>,
}

/// Python truthiness of an optional integer.
pub(crate) fn int_set(v: Option<i64>) -> Option<i64> {
    v.filter(|n| *n != 0)
}

/// Python truthiness of an optional string.
pub(crate) fn str_set(v: &Option<String>) -> Option<&str> {
    v.as_deref().filter(|s| !s.is_empty())
}

impl NodeInfo {
    /// A node with the `NodeInfo` dataclass defaults.
    pub fn new(id: impl Into<String>, host: impl Into<String>) -> Self {
        NodeInfo {
            id: id.into(),
            host: host.into(),
            port: 7331,
            role: "compute".into(),
            hw: "unknown".into(),
            fw_version: "unknown".into(),
            proto_version: 1,
            proto_major: None,
            proto_minor: None,
            capabilities: Vec::new(),
            machine_class: default_machine_class(),
            last_seen: super::clock::monotonic_seconds(),
            display_outputs: Vec::new(),
            vnc_host: None,
            vnc_port: None,
            stream_port: None,
            stream_path: None,
            api_port: None,
            audio_type: None,
            audio_sink: None,
            audio_vban_port: None,
            mic_vban_port: None,
            capture_device: None,
            camera_streams: Vec::new(),
            frigate_host: None,
            frigate_port: None,
            owner_user_id: String::new(),
            direct_registered: false,
            registration_source: String::new(),
            seat_count: 1,
            seat_config: Map::new(),
            owner_id: String::new(),
            shared_with: Vec::new(),
            share_permissions: Map::new(),
            parent_node_id: String::new(),
            seat_id: String::new(),
            mesh_transports: default_transports(),
            mesh_quic_port: None,
            mesh_quic_fingerprint: None,
            sunshine_port: None,
            vm_guest_ip: None,
            pci_devices: Vec::new(),
        }
    }

    /// `NodeInfo.stream_url`.
    pub fn stream_url(&self) -> Option<String> {
        match (int_set(self.stream_port), str_set(&self.stream_path)) {
            (Some(port), Some(path)) => Some(format!("http://{}:{port}{path}", self.host)),
            _ => None,
        }
    }

    /// `NodeInfo.to_dict()`, key for key.
    pub fn legacy_dict(&self) -> Map<String, Value> {
        let mut d = Map::new();
        d.insert("id".into(), json!(self.id));
        d.insert("host".into(), json!(self.host));
        d.insert("port".into(), json!(self.port));
        d.insert("role".into(), json!(self.role));
        d.insert("hw".into(), json!(self.hw));
        d.insert("fw_version".into(), json!(self.fw_version));
        d.insert("proto_version".into(), json!(self.proto_version));
        d.insert("capabilities".into(), json!(self.capabilities));
        d.insert("machine_class".into(), json!(self.machine_class));
        d.insert("display_outputs".into(), json!(self.display_outputs));
        d.insert("last_seen".into(), json!(self.last_seen));
        if let (Some(major), Some(minor)) = (self.proto_major, self.proto_minor) {
            d.insert("proto_major".into(), json!(major));
            d.insert("proto_minor".into(), json!(minor));
        }
        if !self.owner_user_id.is_empty() {
            d.insert("owner_user_id".into(), json!(self.owner_user_id));
        }
        let put_str = |d: &mut Map<String, Value>, key: &str, v: &Option<String>| {
            if let Some(s) = str_set(v) {
                d.insert(key.into(), json!(s));
            }
        };
        put_str(&mut d, "vnc_host", &self.vnc_host);
        if let Some(v) = int_set(self.vnc_port) {
            d.insert("vnc_port".into(), json!(v));
        }
        if let Some(url) = self.stream_url() {
            d.insert("stream_url".into(), json!(url));
        }
        if let Some(v) = int_set(self.api_port) {
            d.insert("api_port".into(), json!(v));
        }
        put_str(&mut d, "audio_type", &self.audio_type);
        put_str(&mut d, "audio_sink", &self.audio_sink);
        if let Some(v) = int_set(self.audio_vban_port) {
            d.insert("audio_vban_port".into(), json!(v));
        }
        if let Some(v) = int_set(self.mic_vban_port) {
            d.insert("mic_vban_port".into(), json!(v));
        }
        put_str(&mut d, "capture_device", &self.capture_device);
        if !self.camera_streams.is_empty() {
            d.insert("camera_streams".into(), json!(self.camera_streams));
        }
        put_str(&mut d, "frigate_host", &self.frigate_host);
        if let Some(v) = int_set(self.frigate_port) {
            d.insert("frigate_port".into(), json!(v));
        }
        if self.seat_count != 1 || !self.seat_config.is_empty() {
            d.insert("seat_count".into(), json!(self.seat_count));
            d.insert("seat_config".into(), Value::Object(self.seat_config.clone()));
        }
        if !self.owner_id.is_empty() {
            d.insert("owner_id".into(), json!(self.owner_id));
        }
        if !self.shared_with.is_empty() {
            d.insert("shared_with".into(), json!(self.shared_with));
            d.insert("share_permissions".into(), Value::Object(self.share_permissions.clone()));
        }
        if !self.parent_node_id.is_empty() {
            d.insert("parent_node_id".into(), json!(self.parent_node_id));
        }
        if !self.seat_id.is_empty() {
            d.insert("seat_id".into(), json!(self.seat_id));
        }
        d.insert("mesh_transports".into(), json!(self.mesh_transports));
        if let Some(v) = int_set(self.mesh_quic_port) {
            d.insert("mesh_quic_port".into(), json!(v));
        }
        put_str(&mut d, "mesh_quic_fingerprint", &self.mesh_quic_fingerprint);
        if let Some(v) = int_set(self.sunshine_port) {
            d.insert("sunshine_port".into(), json!(v));
        }
        if let Some(ip) = str_set(&self.vm_guest_ip) {
            d.insert("vm_guest_ip".into(), json!(ip));
            // Consumers see the VM's IP, not the host IP used for HID routing.
            d.insert("host".into(), json!(ip));
        }
        if !self.pci_devices.is_empty() {
            d.insert("pci_devices".into(), json!(self.pci_devices));
        }
        d
    }

    /// `displays` as the list/detail routes derive it from `display_outputs`.
    pub fn displays(&self) -> Vec<Value> {
        self.display_outputs
            .iter()
            .enumerate()
            .map(|(i, o)| {
                json!({
                    "index": i,
                    "width": o.get("width").cloned().unwrap_or(json!(0)),
                    "height": o.get("height").cloned().unwrap_or(json!(0)),
                    "name": o.get("name").cloned().unwrap_or_else(|| json!(format!("display{i}"))),
                })
            })
            .collect()
    }

    /// A client-safe HLS URL, only for manifests served on the gateway's API port.
    fn proxy_stream_url(&self) -> Option<String> {
        (self.stream_path.as_deref() == Some("/stream/stream.m3u8")
            && self.stream_port.is_some_and(|port| port > 0 && port <= 65535)
            && self.api_port == self.stream_port)
            .then(|| format!(
                "/api/v1/streams/{}/hls/stream.m3u8",
                urlencoding::encode(&self.id)
            ))
    }

    /// The `GET /api/v1/nodes` and `GET /api/v1/nodes/{id}` body.
    pub fn api_dict(&self, active_node_id: Option<&str>) -> Map<String, Value> {
        let mut d = self.legacy_dict();
        // The core owns node credentials; never expose an advertised direct
        // authenticated HTTP origin through its client-facing node API.
        d.remove("stream_url");
        if let Some(url) = self.proxy_stream_url() {
            d.insert("stream_url".into(), json!(url));
        }
        d.insert("hid_active".into(), json!(active_node_id == Some(self.id.as_str())));
        d.insert("displays".into(), json!(self.displays()));
        d
    }

    /// `registration_source`, derived for records written before C7.
    pub fn source(&self) -> &str {
        match self.registration_source.as_str() {
            "" if self.direct_registered => "direct",
            "" => "mdns",
            s => s,
        }
    }

    /// Milliseconds since the last registration, heartbeat or upsert.
    pub fn last_seen_age_ms(&self) -> u64 {
        ((super::clock::monotonic_seconds() - self.last_seen).max(0.0) * 1000.0) as u64
    }

    /// The core contract `nodeView` (minor 6): `to_dict()` plus
    /// `hid_active`, `stream_port` and `stream_path`, `last_seen_age_ms` and
    /// `registration_source` (minor 3), and always `seat_count`,
    /// `seat_config`, `share_permissions`, `parent_node_id` and `api_port`
    /// (minor 4, 0 when the node declares no API port), and `registered_host`
    /// (minor 6, before the legacy view substitutes `vm_guest_ip`).
    pub fn view(&self, active_node_id: Option<&str>) -> Map<String, Value> {
        let mut d = self.legacy_dict();
        // The core contract and event bus carry this view to capabilities;
        // never publish a direct authenticated node origin there either.
        d.remove("stream_url");
        if let Some(url) = self.proxy_stream_url() {
            d.insert("stream_url".into(), json!(url));
        }
        // `host` follows the legacy public view (VM guest IP when configured).
        // Registry consumers routing HID traffic also need the registered host.
        d.insert("registered_host".into(), json!(self.host));
        d.insert("hid_active".into(), json!(active_node_id == Some(self.id.as_str())));
        if let Some(port) = int_set(self.stream_port).filter(|p| (1..=65535).contains(p)) {
            d.insert("stream_port".into(), json!(port));
        }
        if let Some(path) = str_set(&self.stream_path) {
            d.insert("stream_path".into(), json!(path));
        }
        d.insert("last_seen_age_ms".into(), json!(self.last_seen_age_ms()));
        d.insert("registration_source".into(), json!(self.source()));
        d.insert("seat_count".into(), json!(self.seat_count.max(1)));
        d.insert("seat_config".into(), Value::Object(self.seat_config.clone()));
        d.insert("share_permissions".into(), Value::Object(self.share_permissions.clone()));
        let parent = (!self.parent_node_id.is_empty()).then(|| self.parent_node_id.clone());
        d.insert("parent_node_id".into(), json!(parent));
        d.insert("api_port".into(), json!(self.api_port.filter(|p| (0..=65535).contains(p)).unwrap_or(0)));
        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_dict_omits_unset_fields_and_folds_the_stream_url() {
        let mut n = NodeInfo::new("n", "192.0.2.1");
        n.last_seen = 5.0;
        n.stream_port = Some(7382);
        n.stream_path = Some("/stream/stream.m3u8".into());
        n.vnc_port = Some(0);
        let d = n.legacy_dict();
        assert_eq!(d["stream_url"], "http://192.0.2.1:7382/stream/stream.m3u8");
        assert!(!d.contains_key("stream_port"));
        assert!(!d.contains_key("vnc_port"));
        assert!(!d.contains_key("proto_major"));
        assert_eq!(d["mesh_transports"], json!(["wg"]));
        let v = n.view(Some("n"));
        assert_eq!(v["stream_port"], 7382);
        assert_eq!(v["stream_path"], "/stream/stream.m3u8");
        assert_eq!(v["hid_active"], true);
    }

    #[test]
    fn node_api_only_advertises_proxyable_hls_streams() {
        let mut n = NodeInfo::new("vm._ozma._udp.local.", "192.0.2.20");
        n.stream_port = Some(7382);
        n.api_port = Some(7382);
        n.stream_path = Some("/stream/stream.m3u8".into());
        let direct = n.legacy_dict();
        assert_eq!(direct["stream_url"], "http://192.0.2.20:7382/stream/stream.m3u8");
        let api = n.api_dict(None);
        let view = n.view(None);
        assert_eq!(api["stream_url"], "/api/v1/streams/vm._ozma._udp.local./hls/stream.m3u8");
        assert_eq!(view["stream_url"], api["stream_url"]);
        assert!(!serde_json::to_string(&api).unwrap().contains("http://192.0.2.20"));
        assert!(!serde_json::to_string(&view).unwrap().contains("http://192.0.2.20"));

        n.api_port = Some(7390);
        assert!(!n.api_dict(None).contains_key("stream_url"));
        assert!(!n.view(None).contains_key("stream_url"));
        n.api_port = n.stream_port;
        n.stream_path = Some("/private/stream.m3u8".into());
        assert!(!n.api_dict(None).contains_key("stream_url"));
        assert!(!n.view(None).contains_key("stream_url"));
    }

    #[test]
    fn vm_guest_ip_is_shown_as_host() {
        let mut n = NodeInfo::new("vm", "192.0.2.20");
        n.vm_guest_ip = Some("10.0.0.42".into());
        let d = n.legacy_dict();
        assert_eq!(d["host"], "10.0.0.42");
        assert_eq!(d["vm_guest_ip"], "10.0.0.42");
    }

    #[test]
    fn displays_default_width_height_and_name() {
        let mut n = NodeInfo::new("n", "h");
        let mut o = Map::new();
        o.insert("width".into(), json!(1920));
        n.display_outputs = vec![o];
        assert_eq!(
            n.displays(),
            vec![json!({"index": 0, "width": 1920, "height": 0, "name": "display0"})]
        );
    }
}
