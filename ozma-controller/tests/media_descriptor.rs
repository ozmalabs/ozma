//! Read-only migration check. Never install a generated table into a host.
use ozma_capability::{set::CoreDescriptor, wire::strict_parse};
use ozma_controller::legacy;
use serde_json::{json, Value};

// Compare complete rows, consuming each match once so duplicates cannot disappear.
fn compare_rows<T: Eq + serde::Serialize>(
    field: &str,
    runtime: &[T],
    candidate: &[T],
    differences: &mut Vec<String>,
) {
    let mut remaining: Vec<_> = runtime.iter().collect();
    for row in candidate {
        if let Some(index) = remaining.iter().position(|r| *r == row) {
            remaining.remove(index);
        } else {
            differences.push(format!("candidate-only {field}: {}", json!(row)));
        }
    }
    for row in remaining {
        differences.push(format!("runtime-only {field}: {}", json!(row)));
    }
}

fn preflight(bytes: &[u8]) -> Result<(), String> {
    let value = strict_parse(bytes).map_err(|e| e.to_string())?;
    let candidate = CoreDescriptor::from_value(&value).map_err(|e| e.to_string())?;
    let runtime = legacy::core_descriptor();
    let mut differences = Vec::new();
    for (label, abi, minor) in [
        ("runtime", &runtime.contract, 5),
        ("candidate", &candidate.contract, 6),
    ] {
        if (abi.major, abi.minor) != (1, minor) {
            differences.push(format!(
                "{label} ABI: expected 1.{minor}, got {}.{}",
                abi.major, abi.minor
            ));
        }
    }
    compare_rows(
        "contracts",
        &runtime.contracts,
        &candidate.contracts,
        &mut differences,
    );
    compare_rows("hosts", &runtime.hosts, &candidate.hosts, &mut differences);
    compare_rows(
        "topics",
        &runtime.topics,
        &candidate.topics,
        &mut differences,
    );
    compare_rows(
        "reserved_routes",
        &runtime.reserved_routes,
        &candidate.reserved_routes,
        &mut differences,
    );
    if differences.is_empty() {
        Ok(())
    } else {
        Err(differences.join("\n"))
    }
}

#[test]
#[ignore = "requires MEDIA_CORE_JSON pointing to an isolated generated core.json"]
fn isolated_core_preflight() {
    let path = std::env::var_os("MEDIA_CORE_JSON").expect("set MEDIA_CORE_JSON");
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{path:?}: {e}"));
    if let Err(report) = preflight(&bytes) {
        panic!("{path:?} incompatible with legacy::core_descriptor():\n{report}");
    }
}

#[test]
fn media_opt_in_preserves_the_served_surface() {
    let runtime = legacy::core_descriptor();
    let media = legacy::media_abi16_descriptor();
    assert_eq!((runtime.contract.major, runtime.contract.minor), (1, 5));
    assert_eq!((media.contract.major, media.contract.minor), (1, 6));
    assert_eq!(media.reserved_routes.len(), 22);
    assert_eq!(media.topics.len(), 16);
    assert!(media.hosts.is_empty());
    assert_eq!(
        json!(media.contracts),
        json!([{
            "contract": "org.ozma.controller.core", "major": 1, "minor": 6
        }])
    );
    preflight(&serde_json::to_vec(&media).unwrap()).unwrap();
    assert_eq!(
        media,
        CoreDescriptor {
            contract: media.contract.clone(),
            ..runtime
        }
    );
    assert_eq!(legacy::core_descriptor().contract.minor, 5);
}

#[test]
fn published_tables_remain_incompatible_even_at_abi16() {
    let runtime = legacy::core_descriptor();
    let doc = include_str!("../../docs/media-migration/descriptor.md");
    let inventory = doc
        .split_once("```text\n")
        .unwrap()
        .1
        .split_once("\n```")
        .unwrap()
        .0;
    for (bytes, has_grants) in [
        (
            include_bytes!("../../capabilities/core/core.json").as_slice(),
            true,
        ),
        (
            include_bytes!("../capabilities/core/core.json").as_slice(),
            false,
        ),
    ] {
        let report = preflight(bytes).unwrap_err();
        let mut candidate = strict_parse(bytes).unwrap();
        // Model the reviewed generator change on the untrusted input only.
        candidate["contract"] = json!({"major": 1, "minor": 6});
        let mismatch = preflight(&serde_json::to_vec(&candidate).unwrap()).unwrap_err();
        assert_eq!(
            report,
            format!("candidate ABI: expected 1.6, got 1.5\n{mismatch}")
        );
        // Include shared rows too: simultaneous drift in both tables must be visible.
        let mut rows: Vec<_> = mismatch.lines().map(str::to_owned).collect();
        let table = CoreDescriptor::from_value(&candidate).unwrap();
        for route in &runtime.reserved_routes {
            assert!(table.reserved_routes.contains(route), "{route:?}");
            rows.push(format!("runtime reserved_routes: {}", json!(route)));
        }
        for topic in &runtime.topics {
            if table.topics.contains(topic) {
                rows.push(format!("runtime topics: {}", json!(topic)));
            }
        }
        // serde_json's preserve_order feature can vary across workspace builds.
        for line in &mut rows {
            let (label, row) = line.split_once(": ").unwrap();
            let fields: std::collections::BTreeMap<String, Value> = serde_json::from_str(row).unwrap();
            *line = format!("{label}: {}", json!(fields));
        }
        rows.sort();
        let grants = r#"candidate-only topics: {"major":1,"topic":"org.ozma.controller.core.resource.grants_changed"}"#;
        let expected: Vec<_> = inventory
            .lines()
            .filter(|line| has_grants || *line != grants)
            .collect();
        assert_eq!(rows.join("\n"), expected.join("\n"));
    }
}

#[test]
fn only_the_abi_may_change() {
    let mut table = json!(legacy::media_abi16_descriptor());
    table["hosts"] = json!([]);
    table["topics"].as_array_mut().unwrap().reverse();
    let check = |v: &Value| preflight(v.to_string().as_bytes());
    check(&table).unwrap();
    for (pointer, replacement, message) in [
        ("/contract/major", json!(2), "candidate ABI"),
        ("/contract/minor", json!(7), "candidate ABI"),
        ("/contracts/0/minor", json!(0), "candidate-only contracts"),
        ("/hosts", json!(["example.org"]), "candidate-only hosts"),
        ("/topics/0/major", json!(2), "runtime-only topics"),
        (
            "/reserved_routes/0/path",
            json!("/different"),
            "candidate-only reserved_routes",
        ),
        (
            "/reserved_routes/0/methods",
            json!(["GET"]),
            "runtime-only reserved_routes",
        ),
    ] {
        let mut changed = table.clone();
        *changed.pointer_mut(pointer).unwrap() = replacement;
        assert!(check(&changed).unwrap_err().contains(message), "{pointer}");
    }
    let topics = table["topics"].as_array_mut().unwrap();
    topics.push(topics[0].clone());
    assert!(check(&table).unwrap_err().contains("candidate-only topics"));
    assert!(preflight(br#"{"contract":{},"contract":{}}"#).is_err());
}
