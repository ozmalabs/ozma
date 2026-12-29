// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use ozma_display_ir::{widget_irs_to_definition_json, WidgetIR};
use serde_json::{json, Value};

fn widget(keywords: &[&str]) -> WidgetIR {
    let mut w: WidgetIR = serde_json::from_str(include_str!(
        "../../tests/fixtures/display_ir/widget_ir.json"
    ))
    .unwrap();
    w.binding.metric = "timer.level".into();
    w.binding.value_type = Some("UINT".into());
    w.actions[0].action_id = Some(42);
    w.vibe = serde_json::from_value(json!({"keywords": keywords})).unwrap();
    w
}

#[test]
fn instrument_hierarchy_is_optional_and_requires_a_feature_reading() {
    let mut timer = widget(&["feature", "motif:time", "reading:remaining"]);
    timer.accessibility = serde_json::from_value(json!({"reduced_motion":true})).unwrap();
    let vibe = timer.vibe.as_mut().unwrap();
    vibe.motion.push("fluid".into());
    vibe.color.push("cool".into());
    let baseline = timer.to_definition_json(1);
    let compile = |words: &[&str]| {
        let mut authored = timer.clone();
        for word in words {
            authored
                .vibe
                .as_mut()
                .unwrap()
                .keywords
                .push((*word).into());
        }
        authored.to_definition_json(1)
    };
    let doc = compile(&[" Hierarchy:Instrument "]);
    let ir = &doc["meta"]["ozma_ir"];
    assert_eq!(
        ir["appearance"],
        json!({"palette":"cool", "hierarchy":"instrument"})
    );
    assert_eq!(ir["interaction"]["mode"], "still");
    assert_eq!(
        ir["composition"],
        baseline["meta"]["ozma_ir"]["composition"]
    );
    for key in ["actions", "fields", "layout"] {
        assert_eq!(doc[key], baseline[key]);
    }
    for words in [
        &["hierarchy:other"][..],
        &["hierarchy:instrument", "grid"],
        &["hierarchy:instrument", "hierarchy:label"],
        &["hierarchy:instrument", "motif:audio"],
    ] {
        assert_eq!(
            compile(words)["meta"]["ozma_ir"]["appearance"],
            json!({"palette":"cool"})
        );
    }
}

#[test]
fn shared_reading_cases() {
    let cases: Vec<Value> = serde_json::from_str(include_str!(
        "../../tests/fixtures/display_ir/activity_readings.json"
    ))
    .unwrap();
    for case in cases {
        let mut w = widget(&["feature"]);
        let words = &mut w.vibe.as_mut().unwrap().keywords;
        words.push(format!("motif:{}", case["motif"].as_str().unwrap()));
        words.extend(serde_json::from_value::<Vec<String>>(case["keywords"].clone()).unwrap());
        let expected = &case["expected"];
        assert_eq!(
            w.compact_projection()["composition"]
                .get("readings")
                .cloned(),
            (!expected.is_null()).then(|| json!({"42":{"field":"timer.level","kind":expected}})),
            "{case}"
        );
    }
}

#[test]
fn uses_compiled_ids_and_preserves_tables() {
    let mut timer = widget(&["feature", "motif:time", "reading:remaining"]);
    timer.actions[0].key = "z.timer".into();
    let mut light = widget(&["motif:lighting", "reading:brightness"]);
    light.actions[0].key = "a.light".into();
    light.binding.metric = "lamp.level".into();
    let mut widgets = [timer, light];
    let doc = widget_irs_to_definition_json("screen", 1, &widgets);
    assert_eq!(
        doc["meta"]["ozma_ir"]["composition"]["readings"],
        json!({
            "1":{"field":"timer.level","kind":"remaining"},
            "42":{"field":"lamp.level","kind":"brightness"}
        })
    );
    for w in &mut widgets {
        w.vibe = None;
    }
    let baseline = widget_irs_to_definition_json("screen", 1, &widgets);
    for key in ["actions", "fields", "layout"] {
        assert_eq!(doc[key], baseline[key]);
    }
}

#[test]
fn requires_compiled_uint_and_local_motif() {
    let timer = widget(&["feature", "motif:time", "reading:remaining"]);
    let mut first = widget(&["motif:time"]);
    first.binding.value_type = Some("real".into());
    let mut widgets = [first, timer];
    let compile = |ws: &[WidgetIR]| {
        widget_irs_to_definition_json("screen", 1, ws)["meta"]["ozma_ir"]["composition"].clone()
    };
    assert!(compile(&widgets).get("readings").is_none());
    widgets.reverse();
    assert_eq!(compile(&widgets)["readings"]["42"]["kind"], "remaining");
    widgets[0] = widget(&["feature", "reading:remaining"]);
    assert!(compile(&widgets).get("readings").is_none());
}

#[test]
fn conflicts_are_local_and_order_independent() {
    let timer = widget(&["feature", "motif:time", "reading:remaining"]);
    let mut other = timer.clone();
    other.binding.metric = "other.level".into();
    let mut independent = timer.clone();
    independent.actions[0].key = "independent".into();
    independent.actions[0].action_id = Some(7);
    let mut widgets = [timer, other, independent];
    for _ in 0..2 {
        let doc = widget_irs_to_definition_json("screen", 1, &widgets);
        let composition = &doc["meta"]["ozma_ir"]["composition"];
        assert_eq!(
            composition["readings"],
            json!({"7":{"field":"timer.level","kind":"remaining"}})
        );
        assert_eq!(composition["motifs"]["42"], "time");
        widgets.reverse();
    }
}

#[test]
fn requires_feature_and_action() {
    let mut w = widget(&["motif:time", "reading:remaining"]);
    assert!(w.compact_projection().get("composition").is_none());
    w.vibe
        .as_mut()
        .unwrap()
        .keywords
        .extend(["feature".into(), "grid".into()]);
    assert!(w.compact_projection()["composition"]
        .get("readings")
        .is_none());
    w.vibe.as_mut().unwrap().keywords.pop();
    w.actions.clear();
    assert!(w.compact_projection()["composition"]
        .get("readings")
        .is_none());
}
