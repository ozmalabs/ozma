use ozma_display_ir::{widget_irs_to_definition_json, WidgetIR};
use serde_json::Value;

#[test]
fn mesh_intent_matches_compiled_display_action() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/display_ir/mesh_intent.json"
    ))
    .unwrap();
    let mut widget: WidgetIR = serde_json::from_str(include_str!(
        "../../tests/fixtures/display_ir/widget_ir.json"
    ))
    .unwrap();
    widget.actions = vec![serde_json::from_value(fixture["ref"].clone()).unwrap()];
    widget.validate().unwrap();
    let definition = widget_irs_to_definition_json("workbench", 1, &[widget]);
    assert_eq!(definition["actions"][0], fixture["compiled"]);
}
