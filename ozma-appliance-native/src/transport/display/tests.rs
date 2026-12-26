// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;
use ozma_display_definition::DisplayDefinitionDocument;
use serde_json::json;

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
