// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Schema conformance tests for device IR examples against the SDK JSON schemas.

use std::path::{Path, PathBuf};

fn schema_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../sdk/spec/schemas")
        .join(name)
}

fn load_schema(name: &str) -> serde_json::Value {
    let path = schema_path(name);
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&raw).unwrap_or_else(|error| panic!("parse {}: {error}", path.display()))
}

fn load_json(path: &Path) -> serde_json::Value {
    let raw = std::fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&raw).unwrap_or_else(|error| panic!("parse {}: {error}", path.display()))
}

fn validate(schema: &serde_json::Value, instance: &serde_json::Value, label: &str) {
    let validator = jsonschema::validator_for(schema)
        .unwrap_or_else(|error| panic!("invalid schema for {label}: {error}"));
    if let Err(error) = validator.validate(instance) {
        panic!("{label} does not conform to schema: {error}");
    }
}

#[test]
fn device_examples_validate_against_schema() {
    let schema = load_schema("device/ir-v1.schema.json");
    
    // Validate that the schema itself is valid
    let validator = jsonschema::validator_for(&schema)
        .expect("device IR schema should be valid");
    
    // Find all device examples
    let examples_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/device");
    let entries = std::fs::read_dir(&examples_dir)
        .unwrap_or_else(|error| panic!("read examples/device: {error}"));
    
    let mut validated_count = 0;
    for entry in entries {
        let entry = entry.expect("read dir entry");
        let path = entry.path();
        
        // Only validate .device.json files
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        
        let file_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("unknown");
        let document = load_json(&path);
        
        // Validate against the schema
        if let Err(error) = validator.validate(&document) {
            panic!("{file_name} does not conform to device IR schema: {error}");
        }
        
        validated_count += 1;
    }
    
    assert!(validated_count >= 20, "expected at least 20 device examples, found {validated_count}");
}

#[test]
fn partial_import_schema_has_expected_source_formats() {
    let schema = load_schema("device/partial-import-v1.schema.json");
    
    // Navigate to source.format.enum
    let allowed_formats = schema
        .pointer("/properties/source/properties/format/enum")
        .and_then(|v| v.as_array())
        .expect("partial-import schema should have source format enum");
    
    let allowed_strings: Vec<&str> = allowed_formats
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    
    // Verify the expected formats are present
    let expected_formats = ["CMSIS-SVD", "DBC", "DTS", "ddsl", "ddsl-json", "osd"];
    for expected in &expected_formats {
        assert!(
            allowed_strings.contains(expected),
            "partial-import schema should allow format '{expected}', found: {allowed_strings:?}"
        );
    }
}

#[test]
fn remote_ui_ir_fixture_validates() {
    let schema = load_schema("display/remote-ui-ir-v2.schema.json");
    
    // Load the fixture
    let fixture_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../tests/fixtures/display_ir/remote_ui_ir_v2.json");
    let fixture = load_json(&fixture_path);
    
    // Validate the fixture
    validate(&schema, &fixture, "remote-ui-ir-v2 fixture");
}

#[test]
fn remote_ui_action_and_patch_validate() {
    let schema = load_schema("display/remote-ui-ir-v2.schema.json");
    
    // Validate an action
    let action = serde_json::json!({
        "frame_seq": 42,
        "app_id": "org.ozma.telemetry",
        "node_id": "btn-mute",
        "action_id": "toggle_mute",
        "params": {"muted": true}
    });
    validate(&schema, &action, "remote-ui-ir action");
    
    // Validate a patch operation
    let patch_schema = serde_json::json!({
        "$ref": "#/$defs/IrPatchOp",
        "$defs": schema["$defs"].clone()
    });
    
    let patch = serde_json::json!({
        "op": "replace",
        "id": "root",
        "node": {
            "id": "root",
            "kind": "container"
        }
    });
    
    let patch_validator = jsonschema::validator_for(&patch_schema)
        .expect("patch schema should be valid");
    
    if let Err(error) = patch_validator.validate(&patch) {
        panic!("remote-ui-ir patch does not conform: {error}");
    }
}