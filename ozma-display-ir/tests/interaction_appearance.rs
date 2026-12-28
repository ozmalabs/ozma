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
fn definition_appearance_matches_shared_fixture() {
    let cases: Vec<Value> = serde_json::from_str(include_str!(
        "../../tests/fixtures/display_ir/interaction_appearance.json"
    ))
    .unwrap();
    for case in cases {
        let definition = widget("appearance", case["vibe"].clone()).to_definition_json(1);
        let expected = case.get("expected").unwrap();
        assert_eq!(
            definition["meta"]["ozma_ir"].get("appearance"),
            (!expected.is_null()).then_some(expected),
            "{case}"
        );
    }
}

#[test]
fn appearance_priority_is_independent_of_widget_order() {
    let mut widgets = [
        widget("plain", Value::Null),
        widget(
            "first",
            json!({
                "material": ["matte"], "density": "comfortable", "typography": ["editorial"],
                "form": ["square"], "color": ["cool"]
            }),
        ),
        widget(
            "second",
            json!({
                "material": ["luminous"], "density": "compact", "typography": ["technical"],
                "form": ["rounded"], "color": ["warm"]
            }),
        ),
    ];
    assert!(widgets[0].compact_projection().get("appearance").is_none());
    for _ in 0..2 {
        let definition = widget_irs_to_definition_json("workbench", 1, &widgets);
        assert_eq!(
            definition["meta"]["ozma_ir"]["appearance"],
            json!({
                "material": "matte", "density": "compact", "typography": "technical",
                "shape": "square", "palette": "warm"
            })
        );
        widgets.reverse();
    }
}
