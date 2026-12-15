// SPDX-License-Identifier: AGPL-3.0-only
//! The Python layout's files, byte for byte as the Python controller
//! writes them (C5 export).

use std::collections::BTreeMap;

use ozma_controller_core::nodes::store::NodeMeta;
use ozma_controller_core::nodes::tokens::TokenStore;
use ozma_controller_keystore::pyjson::{indent2, J};

/// `NodeTokenStore._save`: `json.dump({"version", "nodes", "revoked":
/// sorted}, indent=2, sort_keys=True)` and a newline. `updated_at` is
/// always a float (`float(...)` on load, `time.time()` on change).
pub fn node_tokens(t: &TokenStore) -> anyhow::Result<String> {
    let nodes = t
        .nodes
        .iter()
        .map(|(id, e)| {
            (
                id.clone(),
                J::obj([
                    ("source", J::str(e.source.as_str())),
                    ("token", J::str(&e.token)),
                    ("updated_at", J::Float(e.updated_at)),
                ]),
            )
        })
        .collect();
    let v = J::obj([
        ("nodes", J::Obj(nodes)),
        ("revoked", J::Arr(t.revoked.iter().map(J::str).collect())),
        ("version", J::Int(1)),
    ]);
    let mut s = indent2(&v)?;
    s.push('\n');
    Ok(s)
}

/// `AppState._save_meta`: `json.dumps(self._nodes_meta, indent=2)`, no
/// newline. Python keeps insertion order; the core keeps a map, so the
/// export lists node IDs sorted.
pub fn nodes_meta(meta: &BTreeMap<String, NodeMeta>) -> anyhow::Result<String> {
    let members = meta
        .iter()
        .filter_map(|(id, m)| m.vm_guest_ip.as_ref().map(|ip| (id.clone(), J::obj([("vm_guest_ip", J::str(ip))]))))
        .collect();
    Ok(indent2(&J::Obj(members))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ozma_controller_core::nodes::tokens::TokenSource;

    #[test]
    fn as_python_writes_them() {
        let mut t = TokenStore::default();
        t.set("b", "tb", TokenSource::Rotation, 1764028800.25);
        t.set("a", "ta", TokenSource::Registration, 0.0);
        t.clear("z");
        assert_eq!(
            node_tokens(&t).unwrap(),
            "{\n  \"nodes\": {\n    \"a\": {\n      \"source\": \"registration\",\n      \"token\": \"ta\",\n      \"updated_at\": 0.0\n    },\n    \"b\": {\n      \"source\": \"rotation\",\n      \"token\": \"tb\",\n      \"updated_at\": 1764028800.25\n    }\n  },\n  \"revoked\": [\n    \"z\"\n  ],\n  \"version\": 1\n}\n"
        );
        assert_eq!(node_tokens(&TokenStore::default()).unwrap(), "{\n  \"nodes\": {},\n  \"revoked\": [],\n  \"version\": 1\n}\n");
        let mut m = BTreeMap::new();
        m.insert("caf\u{e9}".to_string(), NodeMeta { vm_guest_ip: Some("10.0.0.9".into()) });
        assert_eq!(nodes_meta(&m).unwrap(), "{\n  \"caf\\u00e9\": {\n    \"vm_guest_ip\": \"10.0.0.9\"\n  }\n}");
        assert_eq!(nodes_meta(&BTreeMap::new()).unwrap(), "{}");
    }
}
