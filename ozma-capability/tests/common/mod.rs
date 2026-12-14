// SPDX-License-Identifier: AGPL-3.0-only
//! Shared test helpers.
#![allow(dead_code)]

use std::path::PathBuf;

use serde_json::Value;

/// Directory of the SDK golden vectors: `$OZMA_CAPABILITY_VECTORS`, or the
/// A4 worktree next to this one.
pub fn golden_dir() -> PathBuf {
    match std::env::var_os("OZMA_CAPABILITY_VECTORS") {
        Some(p) => PathBuf::from(p),
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../sdk-a4/conformance/golden"),
    }
}

/// Load one vector file, or print why it is skipped.
pub fn golden(name: &str) -> Option<Value> {
    let path = golden_dir().join(name);
    match std::fs::read(&path) {
        Ok(bytes) => Some(serde_json::from_slice(&bytes).expect("vector JSON")),
        Err(e) => {
            eprintln!(
                "SKIP: vectors not found at {} ({e}); set OZMA_CAPABILITY_VECTORS to the SDK conformance/golden directory",
                path.display()
            );
            None
        }
    }
}

/// Apply vector patches (`path`, `value` or `remove`; an index equal to the
/// array length appends).
pub fn patched(base: &Value, patches: &[Value]) -> Value {
    let mut doc = base.clone();
    for p in patches {
        let path: Vec<&Value> = p["path"].as_array().unwrap().iter().collect();
        let mut parent = &mut doc;
        for k in &path[..path.len() - 1] {
            parent = match k {
                Value::String(s) => &mut parent[s.as_str()],
                Value::Number(n) => &mut parent[n.as_u64().unwrap() as usize],
                _ => unreachable!(),
            };
        }
        let last = path[path.len() - 1];
        let remove = p.get("remove").and_then(Value::as_bool).unwrap_or(false);
        match (parent, last) {
            (Value::Object(map), Value::String(k)) => {
                if remove {
                    map.remove(k);
                } else {
                    map.insert(k.clone(), p["value"].clone());
                }
            }
            (Value::Array(arr), Value::Number(n)) => {
                let i = n.as_u64().unwrap() as usize;
                if remove {
                    arr.remove(i);
                } else if i == arr.len() {
                    arr.push(p["value"].clone());
                } else {
                    arr[i] = p["value"].clone();
                }
            }
            _ => panic!("bad patch {p}"),
        }
    }
    doc
}
