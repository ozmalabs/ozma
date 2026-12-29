// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use ozma_display_ir::{widget_irs_to_definition_json, WidgetIR};
use serde_json::{json, Value};

fn widget(id: &str, vibe: Value) -> WidgetIR {
    let mut widget: WidgetIR = serde_json::from_str(include_str!(
        "../../tests/fixtures/display_ir/widget_ir.json"
    ))
    .unwrap();
    widget.id = id.to_owned();
    widget.vibe = serde_json::from_value(vibe).unwrap();
    widget.validate().unwrap();
    widget
}

#[test]
fn definition_composition_matches_shared_fixture() {
    let cases: Vec<Value> = serde_json::from_str(include_str!(
        "../../tests/fixtures/display_ir/interaction_composition.json"
    ))
    .unwrap();
    for case in cases {
        let widget = widget("composition", json!({"keywords": case["keywords"]}));
        let definition = widget.to_definition_json(1);
        let expected = case.get("expected").unwrap();
        assert_eq!(
            definition["meta"]["ozma_ir"].get("composition"),
            (!expected.is_null()).then_some(expected),
            "{case}"
        );
    }
}

#[test]
fn grid_wins_in_either_widget_order() {
    let mut widgets = [
        widget("plain", Value::Null),
        widget("first", json!({"keywords": ["feature"]})),
        widget("second", json!({"keywords": ["grid"]})),
    ];
    assert!(widgets[0].compact_projection().get("composition").is_none());
    for _ in 0..2 {
        let definition = widget_irs_to_definition_json("workbench", 1, &widgets);
        assert_eq!(
            definition["meta"]["ozma_ir"]["composition"],
            json!({"mode": "grid", "anchor": "none"})
        );
        widgets.reverse();
    }
}
