// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use ozma_display_ir::{widget_irs_to_definition_json, WidgetIR};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize, Debug)]
struct Case {
    motion: Vec<String>,
    reduced_motion: bool,
    expected: Option<Value>,
}

fn check(widgets: &[WidgetIR], case: &Case) {
    let definition = widget_irs_to_definition_json("workbench", 1, widgets);
    let projection = definition["meta"]["ozma_ir"].as_object().unwrap();
    assert_eq!(
        projection.get("interaction"),
        case.expected.as_ref(),
        "{case:?}"
    );
}

#[test]
fn definition_motion_matches_shared_fixture() {
    let cases: Vec<Case> = serde_json::from_str(include_str!(
        "../../tests/fixtures/display_ir/interaction_motion.json"
    ))
    .unwrap();
    let mut base: WidgetIR = serde_json::from_str(include_str!(
        "../../tests/fixtures/display_ir/widget_ir.json"
    ))
    .unwrap();
    base.vibe = None;
    base.accessibility = None;
    assert!(base.to_definition_json(1)["meta"]["ozma_ir"]
        .get("interaction")
        .is_none());

    for case in cases {
        let mut widget = base.clone();
        widget.accessibility =
            serde_json::from_value(json!({"reduced_motion": case.reduced_motion})).unwrap();
        let mut split = vec![widget.clone()];
        widget.vibe = serde_json::from_value(json!({"motion": case.motion})).unwrap();
        widget.validate().unwrap();
        check(&[widget], &case);

        // Put the accessibility preference on a separate widget from all motion hints.
        for (index, keyword) in case.motion.iter().enumerate() {
            let mut other = base.clone();
            other.id = format!("motion_{index}");
            other.vibe = serde_json::from_value(json!({"motion": [keyword]})).unwrap();
            split.push(other);
        }
        check(&split, &case);
        split.reverse();
        check(&split, &case);
    }
}
