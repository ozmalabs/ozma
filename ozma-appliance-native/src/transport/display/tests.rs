// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use ozma_display_definition::DisplayDefinitionDocument;
use proto::scene_op::Operation;
use serde_json::json;

fn asset(id: u64, rgba: [u8; 4]) -> Vec<u8> {
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, 1, 1);
    encoder.set_color(png::ColorType::Rgba);
    encoder
        .write_header()
        .unwrap()
        .write_image_data(&rgba)
        .unwrap();
    ozma_protocol::scene::ImageResource { id, png: &png }.encode()
}

fn graph(revision: u64, resource_id: u64) -> proto::SceneSnapshot {
    use ozma_protocol::scene::{ImagePlacement, SceneCommit};
    ozma_display_protocol::scene_convert::scene_commit_to_proto(
        &SceneCommit {
            revision,
            images: vec![ImagePlacement {
                node_id: 0,
                resource_id,
                x: -1,
                y: 0,
                width: 2,
                height: 1,
            }],
        },
        2,
    )
    .unwrap()
}

fn delta(base: u64, node_id: u64, op: Operation) -> Vec<u8> {
    DisplayMessage::SceneCommit(proto::SceneCommit {
        revision: base + 1,
        base_revision: Some(base),
        operations: vec![proto::SceneOp {
            node_id,
            operation: Some(op),
        }],
        ..Default::default()
    })
    .encode()
    .unwrap()
}

fn scene(event: Option<Event>) -> crate::scene::Frame {
    let Some(Event::Scene(frame)) = event else {
        panic!("expected scene")
    };
    assert_eq!(frame.pixels().len(), 1280 * 720);
    frame
}

#[test]
fn scene_resource_order_video_and_reconnect() {
    let mut display = Display::default();
    let wire = DisplayMessage::SceneSnapshot(graph(0, 7)).encode().unwrap();
    assert!(display.receive(&wire).unwrap().is_none());
    let red = asset(7, [200, 0, 0, 128]);
    let first = scene(display.receive(&red).unwrap());
    assert_eq!(&first.pixels()[..2], &[0xff640000, 0xff000000]);
    assert!(display.receive(&wire).unwrap().is_none());
    assert!(display.receive_resource(&red).unwrap().is_none());
    assert!(display.receive_video(&[0]).is_err());
    let video = vec![0x000000c8; 1280 * 720];
    let blended = scene(Some(display.receive_video(&video).unwrap()));
    assert_eq!(&blended.pixels()[..2], &[0xff640064, 0xff0000c8]);
    let remove = delta(0, 1, Operation::Remove(true));
    assert_eq!(
        scene(display.receive(&remove).unwrap()).pixels()[0],
        0xff0000c8
    );
    assert_eq!(first.pixels()[0], 0xff640000);
    assert!(display.receive(&remove).unwrap().is_none());
    let blue = asset(7, [0, 0, 255, 255]);
    assert!(display.receive_resource(&blue).is_err());
    let mut fresh = Display::default();
    assert!(fresh.receive_resource(&blue).unwrap().is_none());
    assert_eq!(scene(fresh.receive(&wire).unwrap()).pixels()[0], 0xff0000ff);
}

#[test]
fn deltas_use_pending_graph_and_present_atomically_in_paint_order() {
    let mut display = Display::default();
    snapshot(&mut display, LIBRARY);
    snapshot(&mut display, INITIAL);
    let wire = DisplayMessage::SceneSnapshot(graph(5, 1)).encode().unwrap();
    assert!(display.receive(&wire).unwrap().is_none());
    let mut second = graph(6, 2).nodes.remove(1);
    second.id = 2;
    second.z = 1;
    assert!(display
        .receive(&delta(5, 2, Operation::Upsert(second)))
        .unwrap()
        .is_none());
    assert!(display
        .receive(&asset(2, [0, 255, 0, 255]))
        .unwrap()
        .is_none());
    let frame = scene(display.receive(&asset(1, [255, 0, 0, 255])).unwrap());
    assert_eq!(frame.pixels()[0], 0xff00ff00);
    let reorder = delta(
        6,
        2,
        Operation::Move(proto::NodeMove {
            parent: Some(0),
            index: Some(0),
        }),
    );
    assert_eq!(
        scene(display.receive(&reorder).unwrap()).pixels()[0],
        0xffff0000
    );
    assert_eq!(snapshot(&mut display, DELTA).values["open"], true);
    assert!(display
        .receive(&delta(9, 1, Operation::Remove(true)))
        .is_err());
}

#[test]
fn invalid_scenes_require_resync_and_superseded_assets_do_not_present() {
    let mut display = Display::default();
    for rev in [1, 2] {
        let wire = DisplayMessage::SceneSnapshot(graph(rev, rev))
            .encode()
            .unwrap();
        assert!(display.receive(&wire).unwrap().is_none());
    }
    assert!(display.receive(&asset(1, [255; 4])).unwrap().is_none());
    let mut bad = graph(3, 1);
    bad.nodes[1].transform.as_mut().unwrap().width = 0;
    assert!(display
        .receive(&DisplayMessage::SceneSnapshot(bad).encode().unwrap())
        .is_err());
    let corrupt = ozma_protocol::scene::ImageResource {
        id: 2,
        png: b"\x89PNG\r\n\x1a\n",
    }
    .encode();
    assert!(display.receive_resource(&corrupt).is_err());
}

// Captured from controller.display_protocol.build_definition(layout, "library", 1),
// encode_frame("definition", ...), and encode_data_update(..., sequence=1/2).
const LIBRARY: &[u8] = b"\x01\x0a\x07library\x10\x01\x1a \x80\xba\xb3$\x7f-1\x9aw\xdb\xca\xa1\xec\xd5D\x83\x0dn\xd3\x5c\xe6\x5c\x91\x95*\xe6\xdc\xc4E\x19\xa1\x9b\x22\x9b\x02\
    {\"actions\":[{\"id\":9,\"key\":\"select\",\"params_schema\":{}}],\
    \"fields\":[{\"id\":1,\"key\":\"open\",\"type\":\"bool\"},{\"id\":2,\"key\":\"title\",\"type\":\"string\"}],\
    \"id\":\"library\",\"layout\":{\"actions\":{\"select\":{\"id\":9}},\"fields\":{\"open\":\"bool\",\"title\":\"string\"},\
    \"metric\":\"title\",\"type\":\"text\"},\"version\":1}\
    2\x0a\x08\x01\x12\x04open\x18\x042\x0b\x08\x02\x12\x05title\x18\x05:\x0e\x08\x09\x12\x06select\x1a\x02{}";
const INITIAL: &[u8] = b"\x05\x08\x01\x12\x04\x08\x01(\x00\x12\x09\x08\x022\x05Books\x18\x01";
const DELTA: &[u8] = b"\x05\x08\x01\x12\x04\x08\x01(\x01\x18\x02";

fn snapshot(display: &mut Display, frame: &[u8]) -> Snapshot {
    match display.receive(frame) {
        Ok(Some(Event::Display(snapshot))) => snapshot,
        _ => panic!("expected a display snapshot"),
    }
}

fn select(generation: u64) -> Action {
    Action::Invoke {
        id: 9,
        generation,
        params: json!({"item": [3, "book"]}),
    }
}

#[test]
fn wire_definition_opts_into_local_feedback() {
    use crate::interaction::Feedback;
    use std::time::{Duration, Instant};
    let mut definition = crate::load("examples/studio.json").unwrap().definition;
    for hinted in [false, true] {
        let mut display = Display::default();
        if hinted {
            definition["meta"]["ozma_ir"]["interaction"] = json!({
                "mode":"fluid", "durations":{"focus":110,"press":90,"reveal":140,"settle":150}
            });
        }
        let doc =
            ozma_display_definition::DisplayDefinitionDocument::parse_str(&definition.to_string())
                .unwrap();
        let frame = DisplayMessage::Definition(doc.to_proto().unwrap())
            .encode()
            .unwrap();
        let event = Event::Display(snapshot(&mut display, &frame));
        let mut feedback = Feedback::new(&event, false);
        let now = Instant::now();
        feedback.input(now, true, false);
        assert_eq!(feedback.deadline().is_some(), hinted);
        assert_eq!(
            feedback.press,
            Duration::from_millis(if hinted { 90 } else { 120 })
        );
        assert_eq!(feedback.highlight(now + Duration::from_millis(110)), 0);
        assert_eq!(feedback.deadline(), None);
    }
}

#[test]
fn python_definition_and_deltas_round_trip_input() {
    let mut display = Display::default();
    let first = snapshot(&mut display, LIBRARY);
    assert_eq!(first.definition["layout"]["metric"], "title");
    assert!(first.values.is_empty());
    let initial = snapshot(&mut display, INITIAL);
    assert_eq!(initial.values["open"], false);
    let delta = snapshot(&mut display, DELTA);
    assert_eq!(delta.values["title"], "Books");
    assert_eq!(delta.values["open"], true);
    assert_eq!(first.generation, initial.generation);
    assert_eq!(first.generation, delta.generation);

    let send = || {
        let frame = display.invoke(select(first.generation)).unwrap();
        let DisplayMessage::InteractionEvent(event) = DisplayMessage::decode(&frame).unwrap()
        else {
            panic!()
        };
        assert_eq!(event.target_id.as_deref(), Some("library"));
        assert_eq!(event.node_id, 9);
        let Some(proto::interaction_event::Event::Action(action)) = event.event else {
            panic!()
        };
        assert_eq!(action.action_id, 9);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&action.params_json.unwrap()).unwrap(),
            json!({"item": [3, "book"]})
        );
        assert_ne!(action.idempotency_key, 0);
        action.idempotency_key
    };
    assert_ne!(send(), send());
    assert!(display.invoke(Action::Quit).is_none());
    assert!(display
        .invoke(Action::Invoke {
            id: 1,
            generation: first.generation,
            params: json!({})
        })
        .is_none());
}

#[test]
fn replacement_and_reconnect_invalidate_input_even_with_same_action_id() {
    let mut display = Display::default();
    let old = snapshot(&mut display, LIBRARY);
    snapshot(&mut display, INITIAL);
    let other = DisplayDefinitionDocument::parse_str(r#"{"id":"audio","version":1,"layout":{"type":"row"},"fields":[],"actions":[{"id":9,"key":"mute"}]}"#).unwrap();
    let frame = DisplayMessage::Definition(other.to_proto().unwrap())
        .encode()
        .unwrap();
    let current = snapshot(&mut display, &frame);
    assert_eq!(current.definition, *other.raw_document());
    assert!(current.values.is_empty());
    assert!(display.invoke(select(old.generation)).is_none());
    assert!(display.invoke(select(current.generation)).is_some());
    let mut reconnect = Display::default();
    snapshot(&mut reconnect, &frame);
    assert!(reconnect.invoke(select(current.generation)).is_none());
}

#[test]
fn patch_preserves_values_and_accepts_reset_or_continuing_sequence() {
    for sequence in [1, 2] {
        let mut display = Display::default();
        let old = snapshot(&mut display, LIBRARY);
        snapshot(&mut display, INITIAL);
        let patch_json = br#"[{"op":"replace","path":"/version","value":2},{"op":"replace","path":"/fields/1/key","value":"name"}]"#.to_vec();
        let patched = display
            .session
            .definition()
            .unwrap()
            .apply_patch(&patch_json)
            .unwrap();
        let patch = proto::DefinitionPatch {
            definition_id: "library".into(),
            base_version: 1,
            version: 2,
            patch_json,
            hash: patched.hash().to_vec(),
            ..Default::default()
        };
        let frame = DisplayMessage::DefinitionPatch(patch).encode().unwrap();
        assert!(Display::default().receive(&frame).is_err());
        let current = snapshot(&mut display, &frame);
        assert_eq!(current.definition, *patched.raw_document());
        assert_eq!(current.values["name"], "Books");
        assert!(display.invoke(select(old.generation)).is_none());
        let DisplayMessage::DataUpdate(mut update) = DisplayMessage::decode(DELTA).unwrap() else {
            panic!()
        };
        update.definition_version = 2;
        update.sequence = Some(sequence);
        let next = snapshot(
            &mut display,
            &DisplayMessage::DataUpdate(update).encode().unwrap(),
        );
        assert_eq!(next.generation, current.generation);
        assert_eq!(next.values["open"], true);
        assert!(display.receive(&frame).is_err());
    }
}

#[test]
fn reference_requires_exact_cache_hit_and_preserves_sequence() {
    let mut display = Display::default();
    let old = snapshot(&mut display, LIBRARY);
    snapshot(&mut display, INITIAL);
    let mut reference = display.session.definition().unwrap().definition_ref();
    let frame = DisplayMessage::DefinitionRef(reference.clone())
        .encode()
        .unwrap();
    assert!(Display::default().receive(&frame).is_err());
    assert!(display.receive(&frame).unwrap().is_none());
    assert_eq!(snapshot(&mut display, DELTA).generation, old.generation);
    reference.hash[0] ^= 1;
    assert!(display
        .receive(&DisplayMessage::DefinitionRef(reference).encode().unwrap())
        .is_err());
}

#[test]
fn invalid_stream_requires_resync() {
    assert!(Display::default().receive(INITIAL).is_err());
    let mut display = Display::default();
    snapshot(&mut display, LIBRARY);
    assert!(display.receive(DELTA).is_err());
    snapshot(&mut display, INITIAL);
    assert!(display.receive(INITIAL).is_err());
    assert!(display.receive(&[]).is_err());
    let DisplayMessage::DataUpdate(delta) = DisplayMessage::decode(DELTA).unwrap() else {
        panic!()
    };
    let mut gap = delta.clone();
    gap.sequence = Some(3);
    let mut unknown = delta.clone();
    unknown.values[0].field_id = 99;
    let mut wrong_version = delta;
    wrong_version.definition_version = 2;
    for bad in [gap, unknown, wrong_version] {
        assert!(display
            .receive(&DisplayMessage::DataUpdate(bad).encode().unwrap())
            .is_err());
        assert_eq!(display.session.field_value(1), Some(&json!(false)));
    }
}
