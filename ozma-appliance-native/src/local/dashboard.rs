// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Local pages share the display model, focus history and renderer.
use super::*;

pub(super) fn dashboard() -> Snapshot {
    let fields: Vec<_> = [
        "timer", "status", "gpu", "display", "step", "feedback", "stats",
    ]
    .iter()
    .enumerate()
    .map(|(i, k)| json!({"id":i+1,"key":k,"type":"string"}))
    .collect();

    let tiles: Vec<_> = APPS
        .iter()
        .zip([
            ("{timer}  ·  Add {step} min", "#193940", "#81f3d2"),
            ("{gpu}  ·  {display}", "#1e304a", "#96daff"),
            ("{stats}", "#30284a", "#d1baff"),
            ("Timer step  ·  {step} min", "#392e32", "#ffd49f"),
        ])
        .map(|((key, label), (detail, surface, accent))| {
            json!({"type":"card", "label":label, "text":detail, "navigate":key,
                "surface":surface, "accent":accent, "align":"left"})
        })
        .collect();
    let home = json!({"type":"button", "label":"Home", "navigate":{"back":true}, "font_size":36});
    // Queen replaces the third row. Keep the live local timer on its own tile.
    let pages = json!({
        "home":{"name":"Home", "type":"column", "children":[
            {"type":"row","children":&tiles[..2]},
            {"type":"row","children":&tiles[2..]},
            {"type":"status","label":"This TV","metric":"status"}]},
        "timer":{"name":"Timer","type":"column","accent":"#81f3d2","children":[
            {"type":"text","metric":"timer","surface":"#193940","color":"#81f3d2"},
            {"type":"row","children":[
                {"type":"button","label":"Add {step} min","text":"Up to 60 minutes","action":"extend"},
                {"type":"button","label":"Reset","text":"Clear the countdown","action":"reset"}]},
            {"type":"text","text":"The timer stops when you exit Ozma.","font_size":30}]},
        "hardware":{"name":"Hardware","type":"column","accent":"#96daff","children":[
            {"type":"status","label":"System","metric":"status"},
            {"type":"status","label":"GPU","metric":"gpu"},
            {"type":"status","label":"Virtual framebuffer","metric":"display"},
            home]},
        "video":{"name":"OzmaVideo","type":"column","accent":"#d1baff","children":[
                    {"type":"status","label":"Retained tiles","text":"1280 × 720  ·  OVO1 equivalent"},
            {"type":"status","label":"Previous update","metric":"stats"},
            home]},
        "preferences":{"name":"Preferences","type":"column","accent":"#ffd49f","children":[
            {"type":"button","label":"Timer step","text":"{step} min","action":"cycle"},
            {"type":"text","label":"OK cycles through 1, 5 and 10 minutes","text":"{feedback}","font_size":36},
            home]}
    });
    let snapshot = Snapshot {
        generation: 1,
        values: Default::default(),
        definition: json!({
            "id":"ozma-local", "version":1,
            "fields":fields,
            "actions":[{"id":1,"key":"extend"},{"id":2,"key":"reset"},{"id":3,"key":"cycle"}],
            "meta":{"ozma_ir":{
                "appearance":{"palette":"cool","material":"matte","shape":"rounded",
                    "density":"comfortable","typography":"editorial"},
                "composition":{"mode":"feature","anchor":"focus","artwork":true,
                    "motifs":{"1":"time","2":"time","3":"time"}},
                "interaction":{"mode":"fluid","durations":{"focus":110,"press":80,"reveal":170,"settle":140}}
            }},
            "theme":{"muted":"#c2cede"},
            "layout":{"start_page":"home","navigation":"spatial","pages":pages}
        }),
    };
    #[cfg(feature = "network")]
    let snapshot = {
        let mut s = queen::add_entry(snapshot);
        s.definition["meta"]["ozma_ir"]["composition"]["motifs"]["4"] = json!("time");
        let row = &mut s.definition["layout"]["pages"]["home"]["children"][2]["children"];
        row[0]["type"] = json!("card");
        row[0]["label"] = json!("Queen");
        row[0]["text"] = json!("Shared timer");
        row[0]["align"] = json!("left");
        row[1] = json!({"type":"status","label":"This TV","metric":"status","align":"left"});
        s
    };
    snapshot
}

#[test]
fn live_home_updates_preserve_focus_and_match_a_fresh_render() {
    use crate::Key;
    let mut snapshot = dashboard();
    snapshot.values.insert("timer".into(), json!("Ready"));
    snapshot.values.insert("step".into(), json!("5"));
    let mut model = Model::default();
    model.update(Event::Display(snapshot.clone()));
    assert!(model.feature);
    let mut canvas = Canvas::new();
    canvas.draw(&model);
    let idle = canvas.presented().to_vec();
    assert_ne!(canvas.draw_feedback(&model, None, 160), idle);
    assert_eq!(canvas.draw(&model), idle);
    model.key(Key::Right);
    canvas.draw(&model);
    snapshot.values.insert("timer".into(), json!("04:59"));
    snapshot.values.insert("gpu".into(), json!("Mali-G57"));
    assert!(model.update(Event::Display(snapshot)));
    assert_eq!(model.focus, Some(1));
    assert!(model.cards[0].value.contains("04:59"));
    assert!(model.cards[1].value.contains("Mali-G57"));
    assert!(canvas.draw(&model) == Canvas::new().draw(&model));
}
