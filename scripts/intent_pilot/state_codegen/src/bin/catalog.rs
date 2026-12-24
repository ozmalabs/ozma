//! In-memory resident component catalog.
//!
//! Reads newline-delimited JSON requests from stdin and writes one JSON reply
//! per request to stdout. State is process-local and bounded.

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{self, BufRead, BufReader, BufWriter, Write};

const MAX_LINE_BYTES: usize = 1024 * 1024;
const MAX_APPS: usize = 64;
const MAX_APP_NAME_BYTES: usize = 128;
const MAX_COMPONENTS: usize = 128;
const MAX_COMPONENT_NAME_BYTES: usize = 128; // includes kernel_<64 hex digits>
const MAX_REQUIRES: usize = 64;
const MAX_TOTAL_COMPONENTS: usize = 2048;

#[derive(Debug, Clone)]
struct RawComponent {
    sha256: String,
    requires: Vec<String>,
}

#[derive(Debug, Clone)]
struct Component {
    requires: Vec<String>,
    identity: String,
}

#[derive(Debug, Clone, Default)]
struct AppSnapshot {
    components: BTreeMap<String, Component>,
}

#[derive(Debug, Default)]
struct Catalog {
    apps: BTreeMap<String, AppSnapshot>,
}

fn component_identity(sha256: &str, dependency_ids: &[String]) -> String {
    let mut deps = dependency_ids.to_vec();
    deps.sort();
    deps.dedup();
    let mut hasher = Sha256::new();
    hasher.update(b"ozma.catalog.component.v1\0");
    hasher.update(sha256.as_bytes());
    hasher.update([0]);
    hasher.update((deps.len() as u64).to_be_bytes());
    for id in deps {
        hasher.update(id.as_bytes());
    }
    format!("{:x}", hasher.finalize())
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn validate_app_name(app: &str) -> Result<(), String> {
    if app.is_empty() || app.len() > MAX_APP_NAME_BYTES {
        return Err("invalid app name".into());
    }
    Ok(())
}

fn validate_component_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > MAX_COMPONENT_NAME_BYTES {
        return Err("invalid component name".into());
    }
    Ok(())
}

fn parse_app(obj: &serde_json::Map<String, Value>) -> Result<String, String> {
    let app = obj
        .get("app")
        .and_then(Value::as_str)
        .ok_or("missing string app")?;
    validate_app_name(app)?;
    Ok(app.to_string())
}

fn parse_components(
    obj: &serde_json::Map<String, Value>,
) -> Result<BTreeMap<String, RawComponent>, String> {
    let components = obj
        .get("components")
        .ok_or("missing components")?
        .as_object()
        .ok_or("components must be an object")?;
    if components.len() > MAX_COMPONENTS {
        return Err("too many components".into());
    }
    let mut raw = BTreeMap::new();
    for (name, value) in components {
        validate_component_name(name)?;
        let comp = value
            .as_object()
            .ok_or_else(|| format!("component {name} must be an object"))?;
        let sha256 = comp
            .get("sha256")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("component {name} missing string sha256"))?;
        if !valid_sha256(sha256) {
            return Err(format!("component {name} has invalid sha256"));
        }
        let requires_value = comp
            .get("requires")
            .ok_or_else(|| format!("component {name} missing requires"))?
            .as_array()
            .ok_or_else(|| format!("component {name} requires must be an array"))?;
        if requires_value.len() > MAX_REQUIRES {
            return Err(format!("component {name} requires too many dependencies"));
        }
        let mut requires = Vec::with_capacity(requires_value.len());
        let mut seen = BTreeSet::new();
        for dep in requires_value {
            let dep = dep
                .as_str()
                .ok_or_else(|| format!("component {name} requires non-string entry"))?;
            validate_component_name(dep)?;
            if !seen.insert(dep) {
                return Err(format!("component {name} repeats dependency {dep}"));
            }
            requires.push(dep.to_string());
        }
        raw.insert(
            name.clone(),
            RawComponent {
                sha256: sha256.to_string(),
                requires,
            },
        );
    }
    for (name, comp) in &raw {
        for dep in &comp.requires {
            if !raw.contains_key(dep) {
                return Err(format!("component {name} requires unknown component {dep}"));
            }
        }
    }
    Ok(raw)
}

fn build_snapshot(raw: &BTreeMap<String, RawComponent>) -> Result<AppSnapshot, String> {
    let mut indegree: BTreeMap<String, usize> = raw
        .iter()
        .map(|(name, comp)| (name.clone(), comp.requires.len()))
        .collect();
    let mut dependents: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, comp) in raw {
        for dep in &comp.requires {
            dependents
                .entry(dep.clone())
                .or_default()
                .push(name.clone());
        }
    }
    let mut ready: BTreeSet<String> = indegree
        .iter()
        .filter(|(_, degree)| **degree == 0)
        .map(|(name, _)| name.clone())
        .collect();
    let mut identities: BTreeMap<String, String> = BTreeMap::new();
    while let Some(name) = ready.pop_first() {
        let comp = &raw[&name];
        let dep_ids: Vec<String> = comp
            .requires
            .iter()
            .map(|dep| identities[dep].clone())
            .collect();
        let identity = component_identity(&comp.sha256, &dep_ids);
        identities.insert(name.clone(), identity);
        if let Some(children) = dependents.get(&name) {
            for child in children {
                let degree = indegree.get_mut(child).expect("known component");
                *degree -= 1;
                if *degree == 0 {
                    ready.insert(child.clone());
                }
            }
        }
    }
    if identities.len() != raw.len() {
        return Err("dependency cycle".into());
    }
    let components = raw
        .iter()
        .map(|(name, comp)| {
            (
                name.clone(),
                Component {
                    requires: comp.requires.clone(),
                    identity: identities[name].clone(),
                },
            )
        })
        .collect();
    Ok(AppSnapshot { components })
}

impl Catalog {
    fn unique_count(&self) -> usize {
        let mut unique = BTreeSet::new();
        for snapshot in self.apps.values() {
            for component in snapshot.components.values() {
                unique.insert(component.identity.as_str());
            }
        }
        unique.len()
    }

    fn install(&mut self, app: &str, raw: BTreeMap<String, RawComponent>) -> Result<Value, String> {
        if !self.apps.contains_key(app) && self.apps.len() >= MAX_APPS {
            return Err("too many apps".into());
        }
        let old_count = self
            .apps
            .get(app)
            .map_or(0, |snapshot| snapshot.components.len());
        let total = self
            .apps
            .values()
            .map(|snapshot| snapshot.components.len())
            .sum::<usize>();
        if total - old_count + raw.len() > MAX_TOTAL_COMPONENTS {
            return Err("too many total components".into());
        }

        let new_snapshot = build_snapshot(&raw)?;
        let existing_identities: BTreeSet<String> = self
            .apps
            .values()
            .flat_map(|snapshot| snapshot.components.values())
            .map(|component| component.identity.clone())
            .collect();

        let mut invalidated = BTreeSet::new();
        if let Some(old_snapshot) = self.apps.get(app) {
            let mut dependents: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
            for (name, component) in &old_snapshot.components {
                for dep in &component.requires {
                    dependents
                        .entry(dep.as_str())
                        .or_default()
                        .push(name.as_str());
                }
            }
            let mut queue = VecDeque::new();
            for (name, old_component) in &old_snapshot.components {
                let changed = match new_snapshot.components.get(name) {
                    Some(new_component) => new_component.identity != old_component.identity,
                    None => true,
                };
                if changed && invalidated.insert(name.clone()) {
                    queue.push_back(name.clone());
                }
            }
            while let Some(name) = queue.pop_front() {
                if let Some(children) = dependents.get(name.as_str()) {
                    for child in children {
                        if invalidated.insert((*child).to_string()) {
                            queue.push_back((*child).to_string());
                        }
                    }
                }
            }
        }

        let mut reused = Vec::new();
        let mut added = Vec::new();
        for (name, component) in &new_snapshot.components {
            if existing_identities.contains(&component.identity) {
                reused.push(name.clone());
            } else {
                added.push(name.clone());
            }
        }
        let identities: BTreeMap<String, String> = new_snapshot
            .components
            .iter()
            .map(|(name, component)| (name.clone(), component.identity.clone()))
            .collect();
        let invalidated: Vec<String> = invalidated.into_iter().collect();
        self.apps.insert(app.to_string(), new_snapshot);
        let unique = self.unique_count();
        let apps = self.apps.len();
        Ok(json!({
            "ok": true,
            "invalidated": invalidated,
            "reused": reused,
            "added": added,
            "unique": unique,
            "apps": apps,
            "identities": identities,
        }))
    }

    fn remove(&mut self, app: &str) -> Result<Value, String> {
        let invalidated: Vec<String> = match self.apps.remove(app) {
            Some(snapshot) => snapshot.components.keys().cloned().collect(),
            None => Vec::new(),
        };
        let unique = self.unique_count();
        let apps = self.apps.len();
        Ok(json!({
            "ok": true,
            "invalidated": invalidated,
            "reused": Vec::<String>::new(),
            "added": Vec::<String>::new(),
            "unique": unique,
            "apps": apps,
            "identities": BTreeMap::<String, String>::new(),
        }))
    }

    fn lookup(&self, app: &str) -> Result<Value, String> {
        let snapshot = self
            .apps
            .get(app)
            .ok_or_else(|| "unknown app".to_string())?;
        let identities: BTreeMap<String, String> = snapshot
            .components
            .iter()
            .map(|(name, component)| (name.clone(), component.identity.clone()))
            .collect();
        Ok(json!({
            "ok": true,
            "identities": identities,
        }))
    }

    fn handle(&mut self, line: &[u8]) -> Result<Value, String> {
        let value: Value = serde_json::from_slice(line).map_err(|_| "invalid JSON".to_string())?;
        let obj = value
            .as_object()
            .ok_or_else(|| "request must be an object".to_string())?;
        let op = obj
            .get("op")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing string op".to_string())?;
        match op {
            "install" => {
                let app = parse_app(obj)?;
                let raw = parse_components(obj)?;
                self.install(&app, raw)
            }
            "remove" => {
                let app = parse_app(obj)?;
                self.remove(&app)
            }
            "lookup" => {
                let app = parse_app(obj)?;
                self.lookup(&app)
            }
            _ => Err("unsupported op".into()),
        }
    }

    fn dispatch(&mut self, line: &[u8]) -> Value {
        match self.handle(line) {
            Ok(value) => value,
            Err(error) => json!({"ok": false, "error": error}),
        }
    }
}

/// Read one bounded line. The boolean is true when the physical line exceeded
/// the bound; the remainder of that line is drained so framing stays aligned.
fn read_line_bounded<R: BufRead>(reader: &mut R) -> io::Result<Option<(Vec<u8>, bool)>> {
    let mut buf = Vec::new();
    let mut too_long = false;
    let mut any = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if !any {
                return Ok(None);
            }
            return Ok(Some((buf, too_long)));
        }
        any = true;
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if !too_long {
                if buf.len() + pos > MAX_LINE_BYTES {
                    too_long = true;
                    buf.clear();
                } else {
                    buf.extend_from_slice(&available[..pos]);
                }
            }
            reader.consume(pos + 1);
            return Ok(Some((buf, too_long)));
        }
        let len = available.len();
        if !too_long {
            if buf.len() + len > MAX_LINE_BYTES {
                too_long = true;
                buf.clear();
            } else {
                buf.extend_from_slice(available);
            }
        }
        reader.consume(len);
    }
}

fn main() {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = BufWriter::new(stdout.lock());
    let mut catalog = Catalog::default();
    while let Ok(Some((line, too_long))) = read_line_bounded(&mut reader) {
        let response = if too_long {
            json!({"ok": false, "error": "request line too long"})
        } else {
            catalog.dispatch(&line)
        };
        let Ok(encoded) = serde_json::to_string(&response) else {
            break;
        };
        if writeln!(writer, "{encoded}").is_err() || writer.flush().is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha(byte: u8) -> String {
        format!("{byte:02x}").repeat(32)
    }

    fn install(app: &str, components: Value) -> Value {
        json!({"op": "install", "app": app, "components": components})
    }

    fn dispatch(catalog: &mut Catalog, request: Value) -> Value {
        let line = serde_json::to_vec(&request).unwrap();
        catalog.dispatch(&line)
    }

    fn strings(value: &Value, field: &str) -> Vec<String> {
        value[field]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item.as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn install_lookup_and_cross_app_dedup() {
        let mut catalog = Catalog::default();
        let first = dispatch(
            &mut catalog,
            install(
                "a",
                json!({
                    "leaf": {"sha256": sha(1), "requires": []},
                    "mid": {"sha256": sha(2), "requires": ["leaf"]},
                }),
            ),
        );
        assert_eq!(first["ok"], true);
        assert_eq!(strings(&first, "added"), vec!["leaf", "mid"]);
        assert!(strings(&first, "reused").is_empty());
        assert!(strings(&first, "invalidated").is_empty());
        assert_eq!(first["unique"], 2);
        assert_eq!(first["apps"], 1);
        let leaf_id = first["identities"]["leaf"].as_str().unwrap().to_string();
        let mid_id = first["identities"]["mid"].as_str().unwrap().to_string();
        assert_eq!(leaf_id.len(), 64);
        assert_eq!(mid_id.len(), 64);
        assert_ne!(leaf_id, mid_id);

        let lookup = dispatch(&mut catalog, json!({"op": "lookup", "app": "a"}));
        assert_eq!(lookup["ok"], true);
        assert_eq!(lookup["identities"], first["identities"]);

        // Renamed logical components with identical content and closure share
        // the same identities.
        let second = dispatch(
            &mut catalog,
            install(
                "b",
                json!({
                    "core": {"sha256": sha(1), "requires": []},
                    "mid": {"sha256": sha(2), "requires": ["core"]},
                }),
            ),
        );
        assert_eq!(second["ok"], true);
        assert!(strings(&second, "added").is_empty());
        assert_eq!(strings(&second, "reused"), vec!["core", "mid"]);
        assert_eq!(second["unique"], 2);
        assert_eq!(second["apps"], 2);
        assert_eq!(second["identities"]["core"], leaf_id);
        assert_eq!(second["identities"]["mid"], mid_id);

        let repeat = dispatch(
            &mut catalog,
            install(
                "a",
                json!({
                    "leaf": {"sha256": sha(1), "requires": []},
                    "mid": {"sha256": sha(2), "requires": ["leaf"]},
                }),
            ),
        );
        assert_eq!(repeat["ok"], true);
        assert!(strings(&repeat, "invalidated").is_empty());
        assert!(strings(&repeat, "added").is_empty());
        assert_eq!(strings(&repeat, "reused"), vec!["leaf", "mid"]);
        assert_eq!(repeat["unique"], 2);
    }

    #[test]
    fn changed_component_invalidates_transitive_dependents() {
        let mut catalog = Catalog::default();
        dispatch(
            &mut catalog,
            install(
                "a",
                json!({
                    "leaf": {"sha256": sha(1), "requires": []},
                    "mid": {"sha256": sha(2), "requires": ["leaf"]},
                    "top": {"sha256": sha(3), "requires": ["mid"]},
                }),
            ),
        );
        let keeper = dispatch(
            &mut catalog,
            install(
                "keeper",
                json!({"only": {"sha256": sha(4), "requires": []}}),
            ),
        );
        assert_eq!(keeper["unique"], 4);
        let old_top = dispatch(&mut catalog, json!({"op": "lookup", "app": "a"}))["identities"]
            ["top"]
            .as_str()
            .unwrap()
            .to_string();

        let changed = dispatch(
            &mut catalog,
            install(
                "a",
                json!({
                    "leaf": {"sha256": sha(9), "requires": []},
                    "mid": {"sha256": sha(2), "requires": ["leaf"]},
                    "top": {"sha256": sha(3), "requires": ["mid"]},
                }),
            ),
        );
        assert_eq!(changed["ok"], true);
        assert_eq!(strings(&changed, "invalidated"), vec!["leaf", "mid", "top"]);
        assert_eq!(strings(&changed, "added"), vec!["leaf", "mid", "top"]);
        assert!(strings(&changed, "reused").is_empty());
        assert_eq!(changed["unique"], 4);
        assert_eq!(changed["apps"], 2);
        assert_ne!(changed["identities"]["top"], old_top);

        let keeper_after = dispatch(&mut catalog, json!({"op": "lookup", "app": "keeper"}));
        assert_eq!(keeper_after["ok"], true);
        assert_eq!(keeper_after["identities"], keeper["identities"]);
    }

    #[test]
    fn closure_change_with_same_content_invalidates_dependents() {
        let mut catalog = Catalog::default();
        dispatch(
            &mut catalog,
            install(
                "a",
                json!({
                    "leaf": {"sha256": sha(1), "requires": []},
                    "mid": {"sha256": sha(2), "requires": ["leaf"]},
                    "top": {"sha256": sha(3), "requires": ["mid"]},
                }),
            ),
        );

        let changed = dispatch(
            &mut catalog,
            install(
                "a",
                json!({
                    "leaf": {"sha256": sha(1), "requires": []},
                    "mid": {"sha256": sha(2), "requires": []},
                    "top": {"sha256": sha(3), "requires": ["mid"]},
                }),
            ),
        );
        assert_eq!(changed["ok"], true);
        assert_eq!(strings(&changed, "invalidated"), vec!["mid", "top"]);
        assert_eq!(strings(&changed, "added"), vec!["mid", "top"]);
        assert_eq!(strings(&changed, "reused"), vec!["leaf"]);
        assert_eq!(changed["unique"], 3);
    }

    #[test]
    fn invalid_requests_do_not_change_state() {
        let mut catalog = Catalog::default();
        let initial = dispatch(
            &mut catalog,
            install(
                "a",
                json!({
                    "leaf": {"sha256": sha(1), "requires": []},
                    "top": {"sha256": sha(2), "requires": ["leaf"]},
                }),
            ),
        );
        assert_eq!(initial["ok"], true);

        let invalid = [
            json!({"op": "install", "app": "a", "components": {
                "x": {"sha256": sha(1), "requires": ["y"]},
                "y": {"sha256": sha(2), "requires": ["x"]},
            }}),
            install(
                "a",
                json!({"x": {"sha256": sha(1), "requires": ["missing"]}}),
            ),
            install("a", json!({"x": {"sha256": "abc", "requires": []}})),
            install("a", json!({"x": {"sha256": sha(1), "requires": ["x"]}})),
            install(
                "a",
                json!({"x": {"sha256": sha(1), "requires": ["leaf", "leaf"]}}),
            ),
            install("a", json!({"x": {"sha256": sha(1)}})),
            install("a", json!({"": {"sha256": sha(1), "requires": []}})),
            install("new", json!({"x": {"sha256": sha(1), "requires": ["x"]}})),
            json!({"op": "lookup", "app": "missing"}),
            json!({"op": "unknown", "app": "a"}),
            json!({"op": "install", "app": "a"}),
            json!({"app": "a"}),
            json!([1, 2, 3]),
            json!({"op": "lookup", "app": ""}),
        ];
        for request in invalid {
            let response = dispatch(&mut catalog, request);
            assert_eq!(response["ok"], false, "{response}");
        }
        let malformed = catalog.dispatch(b"not json");
        assert_eq!(malformed["ok"], false);

        let lookup = dispatch(&mut catalog, json!({"op": "lookup", "app": "a"}));
        assert_eq!(lookup["identities"], initial["identities"]);
        assert_eq!(catalog.apps.len(), 1);
        assert_eq!(catalog.unique_count(), 2);
    }

    #[test]
    fn bounds_reject_without_partial_install() {
        let mut catalog = Catalog::default();
        let mut components = serde_json::Map::new();
        for index in 0..=MAX_COMPONENTS {
            components.insert(
                format!("c{index}"),
                json!({"sha256": sha(1), "requires": []}),
            );
        }
        let response = dispatch(&mut catalog, install("a", Value::Object(components)));
        assert_eq!(response["ok"], false);
        assert!(catalog.apps.is_empty());
    }

    #[test]
    fn remove_preserves_other_apps_and_recomputes_unique() {
        let mut catalog = Catalog::default();
        dispatch(
            &mut catalog,
            install("a", json!({"leaf": {"sha256": sha(1), "requires": []}})),
        );
        let b = dispatch(
            &mut catalog,
            install(
                "b",
                json!({
                    "shared": {"sha256": sha(1), "requires": []},
                    "extra": {"sha256": sha(2), "requires": []},
                }),
            ),
        );
        assert_eq!(strings(&b, "reused"), vec!["shared"]);
        assert_eq!(b["unique"], 2);

        let removed_a = dispatch(&mut catalog, json!({"op": "remove", "app": "a"}));
        assert_eq!(removed_a["ok"], true);
        assert_eq!(strings(&removed_a, "invalidated"), vec!["leaf"]);
        assert_eq!(removed_a["apps"], 1);
        assert_eq!(removed_a["unique"], 2);

        let removed_b = dispatch(&mut catalog, json!({"op": "remove", "app": "b"}));
        assert_eq!(removed_b["ok"], true);
        assert_eq!(strings(&removed_b, "invalidated"), vec!["extra", "shared"]);
        assert_eq!(removed_b["apps"], 0);
        assert_eq!(removed_b["unique"], 0);
        assert_eq!(removed_b["identities"], json!({}));

        let missing = dispatch(&mut catalog, json!({"op": "remove", "app": "a"}));
        assert_eq!(missing["ok"], true);
        assert!(strings(&missing, "invalidated").is_empty());
        assert_eq!(missing["apps"], 0);

        let reinstall = dispatch(
            &mut catalog,
            install("a", json!({"leaf": {"sha256": sha(1), "requires": []}})),
        );
        assert_eq!(strings(&reinstall, "added"), vec!["leaf"]);
        assert!(strings(&reinstall, "reused").is_empty());
    }

    #[test]
    fn line_reader_is_bounded_and_stays_aligned() {
        let long = "x".repeat(MAX_LINE_BYTES + 10);
        let input = format!("{long}\n{{\"op\":\"lookup\",\"app\":\"a\"}}\n");
        let mut cursor = io::Cursor::new(input.into_bytes());
        let (line, too_long) = read_line_bounded(&mut cursor).unwrap().unwrap();
        assert!(too_long);
        assert!(line.is_empty());
        let (line, too_long) = read_line_bounded(&mut cursor).unwrap().unwrap();
        assert!(!too_long);
        assert_eq!(line, b"{\"op\":\"lookup\",\"app\":\"a\"}");
        assert!(read_line_bounded(&mut cursor).unwrap().is_none());
    }
}
