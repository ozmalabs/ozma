// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException

use ozma_display_ir::remote_ui::{
    apply_ir_patch, diff_ir_nodes, eval_binding_expr, negotiate_capabilities, A11yHint,
    DisplayCapabilities, FabricBinding, IrPatchOp, LayoutDensity, RemoteDisplayIrAction,
    RemoteIrNode,
};
use serde_json::{json, Map};

fn node(id: &str, kind: &str, text: Option<&str>, children: Vec<RemoteIrNode>) -> RemoteIrNode {
    RemoteIrNode {
        id: id.to_string(),
        kind: kind.to_string(),
        text: text.map(str::to_string),
        props: Map::new(),
        binding: None,
        a11y: None,
        children,
    }
}

#[test]
fn diff_and_apply_ir_patch_roundtrips_replace_insert_remove() {
    let base = node(
        "root",
        "container",
        None,
        vec![
            node("title", "text", Some("System v1"), vec![]),
            node("obsolete", "text", Some("Drop me"), vec![]),
            node("status", "status", Some("OK"), vec![]),
        ],
    );

    let next = node(
        "root",
        "container",
        None,
        vec![
            node("title", "text", Some("System v2"), vec![]),
            node("status", "status", Some("OK"), vec![]),
            node("footer", "text", Some("New child"), vec![]),
        ],
    );

    let ops = diff_ir_nodes(&base, &next);
    assert!(ops
        .iter()
        .any(|op| matches!(op, IrPatchOp::Remove { id } if id == "obsolete")));
    assert!(ops
        .iter()
        .any(|op| matches!(op, IrPatchOp::Replace { id, .. } if id == "title")));
    assert!(ops.iter().any(|op| matches!(
        op,
        IrPatchOp::Insert { parent_id, node } if parent_id == "root" && node.id == "footer"
    )));

    let patched = apply_ir_patch(&base, &ops).expect("patch applies cleanly");
    assert_eq!(patched, next);
}

#[test]
fn diff_and_apply_ir_patch_handles_reordering_and_errors() {
    let base = node(
        "root",
        "container",
        None,
        vec![
            node("a", "text", Some("A"), vec![]),
            node("b", "text", Some("B"), vec![]),
        ],
    );
    let reordered = node(
        "root",
        "container",
        None,
        vec![
            node("b", "text", Some("B"), vec![]),
            node("a", "text", Some("A"), vec![]),
        ],
    );

    let ops = diff_ir_nodes(&base, &reordered);
    let patched = apply_ir_patch(&base, &ops).expect("reordered patch applies");
    assert_eq!(patched, reordered);

    assert!(apply_ir_patch(
        &base,
        &[IrPatchOp::Remove {
            id: "root".to_string()
        }]
    )
    .is_err());
    assert!(apply_ir_patch(
        &base,
        &[IrPatchOp::Insert {
            parent_id: "missing".to_string(),
            node: node("x", "text", None, vec![]),
        }]
    )
    .is_err());
}

#[test]
fn eval_binding_expr_supports_paths_and_filters() {
    let ctx = json!({
        "host": {
            "name": "ozma-node-01",
            "env": "PROD"
        },
        "mem": {
            "zero": 0,
            "bytes": 512,
            "kib": 1536,
            "gib": 1_073_741_824
        }
    });

    assert_eq!(
        eval_binding_expr("${host.name | upper} (${host.env | lower})", &ctx),
        "OZMA-NODE-01 (prod)"
    );
    assert_eq!(
        eval_binding_expr(
            "Used: ${mem.kib | formatBytes} / ${mem.gib | formatBytes}",
            &ctx
        ),
        "Used: 1.5 KiB / 1.0 GiB"
    );
    assert_eq!(eval_binding_expr("${mem.zero | formatBytes}", &ctx), "0 B");
    assert_eq!(
        eval_binding_expr("${mem.bytes | formatBytes}", &ctx),
        "512 B"
    );
    assert_eq!(eval_binding_expr("${host.name}", &ctx), "ozma-node-01");
    assert_eq!(
        eval_binding_expr("missing=${does.not.exist}", &ctx),
        "missing="
    );
}

#[test]
fn negotiate_capabilities_enforces_interactive_fallback_and_density() {
    let non_interactive_caps = DisplayCapabilities {
        native_set: "eink".to_string(),
        width: 400,
        height: 300,
        dpi: 192,
        input: vec!["none".to_string()],
        color_scheme: "mono".to_string(),
    };

    let profile = negotiate_capabilities(&non_interactive_caps, true);
    assert!(!profile.effective_interactive);
    assert_eq!(profile.layout_hint, LayoutDensity::Compact);
    assert!((profile.scale_factor - 2.0).abs() < f64::EPSILON);

    let touch_caps = DisplayCapabilities {
        native_set: "web".to_string(),
        width: 1280,
        height: 800,
        dpi: 96,
        input: vec!["touch".to_string(), "keyboard".to_string()],
        color_scheme: "dark".to_string(),
    };

    let interactive_profile = negotiate_capabilities(&touch_caps, true);
    assert!(interactive_profile.effective_interactive);
    assert_eq!(interactive_profile.layout_hint, LayoutDensity::Standard);

    let opted_out_profile = negotiate_capabilities(&touch_caps, false);
    assert!(!opted_out_profile.effective_interactive);
}

#[test]
fn remote_action_a11y_hint_and_fabric_binding_roundtrip_serde() {
    let action = RemoteDisplayIrAction {
        frame_seq: 42,
        app_id: "org.ozma.telemetry".to_string(),
        node_id: "btn-mute".to_string(),
        action_id: "toggle_mute".to_string(),
        params: json!({"muted": true}),
    };
    let encoded_action = serde_json::to_string(&action).expect("serialize action");
    let decoded_action: RemoteDisplayIrAction =
        serde_json::from_str(&encoded_action).expect("deserialize action");
    assert_eq!(action, decoded_action);

    let a11y = A11yHint {
        role: "button".to_string(),
        label: "Mute audio output".to_string(),
        shortcut: Some("Ctrl+Shift+M".to_string()),
    };
    let encoded_a11y = serde_json::to_string(&a11y).expect("serialize a11y");
    let decoded_a11y: A11yHint = serde_json::from_str(&encoded_a11y).expect("deserialize a11y");
    assert_eq!(a11y, decoded_a11y);

    let mut bound_node = node("cpu", "gauge", Some("${cpu.load}"), vec![]);
    bound_node.binding = Some(FabricBinding {
        stream_topic: Some("fabric.telemetry.cpu".to_string()),
        field_path: Some("cpu.load".to_string()),
        throttle_ms: Some(250),
    });
    bound_node.a11y = Some(a11y);

    let encoded_node = serde_json::to_string(&bound_node).expect("serialize node");
    let decoded_node: RemoteIrNode = serde_json::from_str(&encoded_node).expect("deserialize node");
    assert_eq!(bound_node, decoded_node);
}
