// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Conformance tests against the canonical SDK display schemas.

use std::path::{Path, PathBuf};

use ozma_display_ir::remote_ui::{
    A11yHint, FabricBinding, IrPatchOp, RemoteDisplayIrAction, RemoteIrNode, REMOTE_UI_IR_V2_SCHEMA,
};
use ozma_display_ir::scene::{
    NodeRole, NodeSource, PhysicalNode, PhysicalScene, Rect, SCENE_IR_SCHEMA,
};
use serde_json::{json, Map, Value};

fn schema_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../sdk/spec/schemas/display")
        .join(name)
}

fn load_schema(name: &str) -> Value {
    let path = schema_path(name);
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&raw).unwrap_or_else(|error| panic!("parse {}: {error}", path.display()))
}

fn validate(schema: &Value, instance: &Value, label: &str) {
    let validator = jsonschema::validator_for(schema)
        .unwrap_or_else(|error| panic!("invalid schema for {label}: {error}"));
    if let Err(error) = validator.validate(instance) {
        panic!("{label} does not conform to schema: {error}");
    }
}

fn physical_scene_fixture() -> PhysicalScene {
    let mut root = PhysicalNode::leaf(
        "window-main",
        Rect::new(0, 0, 1080, 1920),
        NodeRole::Window,
        NodeSource::Composite,
    )
    .with_label("Desktop")
    .with_z_order(10);
    root.children.push(
        PhysicalNode::leaf(
            "save-button",
            Rect::new(16, 64, 240, 48),
            NodeRole::Button,
            NodeSource::Accessibility,
        )
        .with_label("Save")
        .with_interactive(true),
    );
    PhysicalScene::new(Rect::new(0, 0, 1080, 1920), vec![root])
}

fn remote_node_fixture() -> RemoteIrNode {
    let mut props = Map::new();
    props.insert("orientation".to_string(), json!("vertical"));
    RemoteIrNode {
        id: "root".to_string(),
        kind: "container".to_string(),
        text: None,
        props,
        binding: None,
        a11y: None,
        children: vec![RemoteIrNode {
            id: "cpu".to_string(),
            kind: "gauge".to_string(),
            text: Some("${cpu.load}".to_string()),
            props: Map::new(),
            binding: Some(FabricBinding {
                stream_topic: Some("fabric.telemetry.cpu".to_string()),
                field_path: Some("cpu.load".to_string()),
                throttle_ms: Some(250),
            }),
            a11y: Some(A11yHint {
                role: "status".to_string(),
                label: "CPU load".to_string(),
                shortcut: Some("Ctrl+Shift+M".to_string()),
            }),
            children: Vec::new(),
        }],
    }
}

#[test]
fn physical_scene_serialization_matches_sdk_schema() {
    let schema = load_schema("physical-scene-v1.schema.json");
    let mut document = serde_json::to_value(physical_scene_fixture()).expect("serialize scene");
    validate(&schema, &document, "PhysicalScene without schema marker");

    document["schema"] = json!(SCENE_IR_SCHEMA);
    validate(&schema, &document, "PhysicalScene");

    let mut missing_viewport = document.clone();
    missing_viewport
        .as_object_mut()
        .expect("object")
        .remove("viewport");
    assert!(
        jsonschema::validator_for(&schema)
            .expect("schema")
            .validate(&missing_viewport)
            .is_err(),
        "a PhysicalScene without viewport must be rejected"
    );

    let mut missing_source = document;
    missing_source["nodes"][0]["children"][0]
        .as_object_mut()
        .expect("child")
        .remove("source");
    assert!(
        jsonschema::validator_for(&schema)
            .expect("schema")
            .validate(&missing_source)
            .is_err(),
        "a PhysicalNode without source must be rejected"
    );
}

#[test]
fn remote_ui_node_action_and_patch_match_sdk_schema() {
    let schema = load_schema("remote-ui-ir-v2.schema.json");

    let mut node = serde_json::to_value(remote_node_fixture()).expect("serialize node");
    validate(&schema, &node, "RemoteIrNode without schema marker");
    node["schema"] = json!(REMOTE_UI_IR_V2_SCHEMA);
    validate(&schema, &node, "RemoteIrNode");

    let mut missing_kind = node;
    missing_kind.as_object_mut().expect("object").remove("kind");
    assert!(
        jsonschema::validator_for(&schema)
            .expect("schema")
            .validate(&missing_kind)
            .is_err(),
        "a RemoteIrNode without kind must be rejected"
    );

    let action = RemoteDisplayIrAction {
        frame_seq: 42,
        app_id: "org.ozma.telemetry".to_string(),
        node_id: "btn-mute".to_string(),
        action_id: "toggle_mute".to_string(),
        params: json!({"muted": true}),
    };
    validate(
        &schema,
        &serde_json::to_value(action).expect("serialize action"),
        "RemoteDisplayIrAction",
    );

    let patch_schema = json!({
        "$ref": "#/$defs/IrPatchOp",
        "$defs": schema["$defs"].clone(),
    });
    let patch = IrPatchOp::Replace {
        id: "root".to_string(),
        node: remote_node_fixture(),
    };
    validate(
        &patch_schema,
        &serde_json::to_value(patch).expect("serialize patch"),
        "IrPatchOp",
    );
}
