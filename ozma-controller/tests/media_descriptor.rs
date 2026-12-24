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
fn published_table_is_not_the_runtime_surface() {
    let report = preflight(include_bytes!("../../capabilities/core/core.json")).unwrap_err();
    assert!(report.contains("candidate ABI: expected 1.6, got 1.5"));
    assert!(report.contains("candidate-only reserved_routes"));
    assert!(report.contains("candidate-only topics"));
    assert!(report.contains("runtime-only topics"));
}

#[test]
fn only_the_abi_may_change() {
    let runtime = legacy::core_descriptor();
    let mut table = json!({
        "contract": {"major": 1, "minor": 6},
        "contracts": runtime.contracts,
        "topics": runtime.topics,
        "reserved_routes": runtime.reserved_routes,
        "hosts": runtime.hosts,
    });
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
