// SPDX-License-Identifier: AGPL-3.0-only
//! A node announcement (`_ozma._udp`) as a `nodeRegistration`: the rules of
//! `DiscoveryService._resolve_and_add` (controller/discovery.py) and its TXT
//! helpers, field by field, in the order of the core contract's
//! `nodeRegistration` (the fields of `NodeInfo` that are not `None`).
//!
//! Moved from R-discovery (`ozma-discovery/src/mdns/nodes.rs` at
//! `a4f028cb7`). One difference: `camera_streams` is parsed as strict JSON
//! (Python's `json.loads` also takes `NaN` and `Infinity`; such a TXT value
//! is treated as malformed here, `[]`).

use serde_json::{json, Map, Value};

use crate::cache::Resolved;
use crate::dns::txt_properties;

/// Python `str.strip()` (Unicode whitespace and the separators U+001C to
/// U+001F that Python counts as whitespace).
pub fn py_strip(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

/// Protocol this controller implements (`state.PROTOCOL_MAJOR`, `_MINOR`).
pub const PROTOCOL_MAJOR: u64 = 1;
pub const PROTOCOL_MINOR: u64 = 0;

/// `_parse_txt`: keys and values decoded as UTF-8 with replacement; a key
/// without a value is `""`.
pub fn parse_txt(entries: &[Vec<u8>]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for (k, v) in txt_properties(entries) {
        let key = String::from_utf8_lossy(&k).into_owned();
        let val = v.map(|v| String::from_utf8_lossy(&v).into_owned()).unwrap_or_default();
        // dict assignment: a repeated decoded key keeps its first position, last value.
        match out.iter_mut().find(|(x, _)| *x == key) {
            Some(e) => e.1 = val,
            None => out.push((key, val)),
        }
    }
    out
}

struct Txt(Vec<(String, String)>);

impl Txt {
    fn get(&self, k: &str) -> Option<&str> {
        self.0.iter().find(|(x, _)| x == k).map(|(_, v)| v.as_str())
    }

    /// `txt.get(k, "")`
    fn s(&self, k: &str) -> &str {
        self.get(k).unwrap_or("")
    }

    /// `txt.get(k) or None`
    fn opt(&self, k: &str) -> Option<&str> {
        self.get(k).filter(|v| !v.is_empty())
    }
}

/// Python `str.isdigit()` for the ASCII digits nodes send.
fn isdigit(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// `int(s)` of an `isdigit()` string, as a JSON integer of any size.
fn int_value(s: &str) -> Value {
    let d = s.trim_start_matches('0');
    serde_json::from_str(if d.is_empty() { "0" } else { d }).unwrap_or(Value::Null)
}

fn opt_int(s: &str) -> Option<Value> {
    isdigit(s).then(|| int_value(s))
}

fn int_of(s: &str) -> u64 {
    let d = s.trim_start_matches('0');
    if d.is_empty() {
        0
    } else {
        d.parse().unwrap_or(u64::MAX)
    }
}

/// `negotiate_protocol`: another major is `None`; a newer minor is capped.
pub fn negotiate(major: u64, minor: u64) -> Option<(u64, u64)> {
    #[allow(clippy::unnecessary_min_or_max)] // PROTOCOL_MINOR is 0 today; the rule stays general.
    let minor = minor.min(PROTOCOL_MINOR);
    (major == PROTOCOL_MAJOR).then_some((PROTOCOL_MAJOR, minor))
}

/// `_protocol_from_txt`.
fn protocol(txt: &Txt) -> Option<(u64, u64)> {
    let major = txt.s("proto_major");
    if isdigit(major) {
        let minor = txt.s("proto_minor");
        return negotiate(int_of(major), if isdigit(minor) { int_of(minor) } else { 0 });
    }
    let legacy = txt.s("proto");
    if isdigit(legacy) {
        return negotiate(int_of(legacy), 0);
    }
    None
}

/// `_mesh_transports_from_txt`.
fn mesh_transports(txt: &Txt) -> Vec<String> {
    let raw = txt.opt("mesh_transports").or_else(|| txt.opt("mesh.transports")).unwrap_or("");
    let mut out: Vec<String> = Vec::new();
    for e in raw.split(',') {
        let v = py_strip(e).to_lowercase();
        if !v.is_empty() && !out.contains(&v) {
            out.push(v);
        }
    }
    if out.is_empty() {
        out.push("wg".into());
    }
    out
}

/// `_mesh_quic_port_from_txt`.
fn mesh_quic_port(txt: &Txt) -> Option<Value> {
    let raw = py_strip(txt.s("mesh_quic_port"));
    if !isdigit(raw) {
        return None;
    }
    let p = int_of(raw);
    (p > 0 && p <= 65535).then(|| json!(p))
}

/// `_mesh_quic_fingerprint_from_txt`.
fn mesh_quic_fingerprint(txt: &Txt) -> Option<String> {
    let raw = py_strip(txt.s("mesh_quic_fingerprint")).to_lowercase();
    (raw.chars().count() == 64 && raw.chars().all(|c| c.is_ascii_hexdigit())).then_some(raw)
}

/// Why an announcement registers no node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ignored {
    NoAddress,
    Protocol(String),
}

/// The registration for a resolved node announcement.
pub fn registration(r: &Resolved, node_port: u16) -> Result<Value, Ignored> {
    let Some(host) = r.addresses.first() else {
        tracing::warn!("Could not resolve address for {}", r.instance);
        return Err(Ignored::NoAddress);
    };
    let port = if r.port == 0 { node_port } else { r.port };
    let txt = Txt(parse_txt(&r.txt));
    let Some((proto_major, proto_minor)) = protocol(&txt) else {
        let adv = txt.opt("proto_major").or_else(|| txt.get("proto")).unwrap_or("unknown").to_string();
        tracing::warn!("Node {} advertises protocol major {adv}, expected {PROTOCOL_MAJOR} — ignoring", r.instance);
        return Err(Ignored::Protocol(adv));
    };
    let caps: Vec<String> = txt.s("cap").split(',').map(py_strip).filter(|c| !c.is_empty()).map(str::to_string).collect();
    let stream_port = opt_int(txt.s("stream_port"));
    let api_port = opt_int(txt.s("api_port")).or_else(|| stream_port.clone());
    let camera_streams = match txt.s("camera_streams") {
        "" => json!([]),
        raw => match serde_json::from_str::<Value>(raw) {
            Ok(v) => v,
            Err(_) => {
                tracing::warn!("Node {} has malformed camera_streams TXT record", r.instance);
                json!([])
            }
        },
    };
    let vm_guest_ip = txt.opt("vm_ip").or_else(|| txt.opt("vm_guest_ip"));

    let mut m = Map::new();
    let mut put = |k: &str, v: Option<Value>| {
        if let Some(v) = v {
            m.insert(k.into(), v);
        }
    };
    put("id", Some(json!(r.instance)));
    put("host", Some(json!(host.to_string())));
    put("port", Some(json!(port)));
    put("role", Some(json!(txt.get("role").unwrap_or("unknown"))));
    put("hw", Some(json!(txt.get("hw").unwrap_or("unknown"))));
    put("fw_version", Some(json!(txt.get("fw").unwrap_or("unknown"))));
    put("proto_version", Some(json!(proto_major)));
    put("proto_major", Some(json!(proto_major)));
    put("proto_minor", Some(json!(proto_minor)));
    put("capabilities", Some(json!(caps)));
    put("machine_class", Some(json!(txt.opt("machine_class").unwrap_or("workstation"))));
    put("display_outputs", Some(json!([])));
    put("vnc_host", txt.opt("vnc_host").map(|v| json!(v)));
    put("vnc_port", opt_int(txt.s("vnc_port")));
    put("stream_port", stream_port);
    put("stream_path", txt.opt("stream_path").map(|v| json!(v)));
    put("api_port", api_port);
    put("audio_type", txt.opt("audio_type").map(|v| json!(v)));
    put("audio_sink", txt.opt("audio_sink").map(|v| json!(v)));
    put("audio_vban_port", opt_int(txt.s("audio_vban_port")));
    put("mic_vban_port", opt_int(txt.s("mic_vban_port")));
    put("capture_device", txt.opt("capture_device").map(|v| json!(v)));
    put("camera_streams", Some(camera_streams));
    put("frigate_host", txt.opt("frigate_host").map(|v| json!(v)));
    put("frigate_port", opt_int(txt.s("frigate_port")));
    put("seat_id", Some(json!(py_strip(txt.s("seat_id")))));
    put("mesh_transports", Some(json!(mesh_transports(&txt))));
    put("mesh_quic_port", mesh_quic_port(&txt));
    put("mesh_quic_fingerprint", mesh_quic_fingerprint(&txt).map(|v| json!(v)));
    put("sunshine_port", opt_int(txt.s("sunshine_port")));
    put("vm_guest_ip", vm_guest_ip.map(|v| json!(v)));
    put("pci_devices", Some(json!([])));
    Ok(Value::Object(m))
}
