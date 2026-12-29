// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use ozma_display_ir::{widget_irs_to_definition_json, WidgetIR};
use serde_json::{json, Value};

fn widget(id: &str, action_id: Option<u32>, keywords: Value) -> WidgetIR {
    let mut widget: WidgetIR = serde_json::from_str(include_str!(
        "../../tests/fixtures/display_ir/widget_ir.json"
    ))
    .unwrap();
    widget.id = id.to_owned();
    widget.actions[0].key = format!("org.ozma.{id}");
    widget.actions[0].action_id = action_id;
    widget.vibe = serde_json::from_value(json!({"keywords": keywords})).unwrap();
    widget
}

#[test]
fn feature_motifs_match_shared_fixture() {
    let cases: Vec<Value> = serde_json::from_str(include_str!(
        "../../tests/fixtures/display_ir/activity_art.json"
    ))
    .unwrap();
    for case in cases {
        let mut widget = widget("activity", Some(42), case["keywords"].clone());
        widget
            .vibe
            .as_mut()
            .unwrap()
            .keywords
            .push("feature".into());
        let projection = widget.compact_projection();
        let expected = &case["expected"];
        assert_eq!(
            projection["composition"].get("motifs").cloned(),
            (!expected.is_null()).then(|| json!({"42": expected})),
            "{case}"
        );
    }
}

#[test]
fn motifs_follow_compiled_ids_without_changing_grants_or_layout() {
    let mut widgets = [
        widget("zulu", None, json!(["motif:time"])),
        widget("alpha", Some(1), json!(["feature", "motif:audio"])),
        widget("beta", Some(1), json!(["motif:play"])),
    ];
    let definition = widget_irs_to_definition_json("activities", 1, &widgets);
    assert_eq!(
        definition["meta"]["ozma_ir"]["composition"],
        json!({"mode":"feature", "anchor":"focus", "motifs":{"1":"audio","2":"play","3":"time"}})
    );
    for widget in &mut widgets {
        widget.vibe = None;
    }
    let baseline = widget_irs_to_definition_json("activities", 1, &widgets);
    assert_eq!(definition["actions"], baseline["actions"]);
    assert_eq!(definition["layout"], baseline["layout"]);
}

#[test]
fn shared_action_conflicts_only_suppress_that_action() {
    let mut widgets = [
        widget("first", Some(7), json!(["feature", "motif:audio"])),
        widget("second", Some(7), json!(["motif:cinema"])),
        widget("third", Some(9), json!(["motif:time"])),
    ];
    widgets[1].actions = widgets[0].actions.clone();
    for _ in 0..2 {
        let definition = widget_irs_to_definition_json("activities", 1, &widgets);
        assert_eq!(
            definition["meta"]["ozma_ir"]["composition"]["motifs"],
            json!({"9":"time"})
        );
        widgets.reverse();
    }
}

#[test]
fn requires_feature_and_an_existing_action() {
    let mut widget = widget("plain", None, json!(["motif:audio"]));
    assert!(widget.compact_projection().get("composition").is_none());
    widget
        .vibe
        .as_mut()
        .unwrap()
        .keywords
        .extend(["feature".into(), "grid".into()]);
    assert_eq!(
        widget.compact_projection()["composition"],
        json!({"mode":"grid","anchor":"none"})
    );
    widget.vibe.as_mut().unwrap().keywords.pop();
    widget.actions.clear();
    let definition = widget.to_definition_json(1);
    assert_eq!(definition["actions"], json!([]));
    assert_eq!(
        definition["meta"]["ozma_ir"]["composition"],
        json!({"mode":"feature","anchor":"focus"})
    );
}
