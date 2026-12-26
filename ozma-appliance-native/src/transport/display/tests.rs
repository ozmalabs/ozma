// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::*;

// TimerOwner(':memory:').update(1, False), including explicit false and zero.
const READY: &[u8] = &[
    5, 8, 1, 18, 4, 8, 1, 40, 0, 18, 9, 8, 2, 50, 5, 48, 48, 58, 48, 48, 18, 4, 8, 3, 24, 0, 18, 9,
    8, 4, 50, 5, 82, 101, 97, 100, 121, 24, 1,
];

fn defined() -> Display {
    let entries = |keys: &[&str]| {
        keys.iter()
            .enumerate()
            .map(|(i, k)| Entry {
                id: i as u32 + 1,
                key: k.to_string(),
            })
            .collect()
    };
    let mut frame = vec![1];
    Definition {
        id: "room-timer".into(),
        version: 1,
        fields: entries(&["input", "remaining", "revision", "status"]),
        actions: entries(&["start", "extend", "cancel"]),
    }
    .encode(&mut frame)
    .unwrap();
    let mut display = Display::default();
    assert!(display.receive(&frame).unwrap().is_none());
    display
}

#[test]
fn gated_interaction_uses_observed_revision() {
    let mut d = defined();
    assert!(d.invoke(Action::Start).is_none());
    assert!(matches!(
        d.receive(READY),
        Ok(Some(Event::Timer {
            seconds: 0,
            admitted: false,
            ..
        }))
    ));
    assert!(d.invoke(Action::Start).is_none());
    let mut admitted = READY.to_vec();
    admitted[8] = 1;
    admitted[25] = 42;
    *admitted.last_mut().unwrap() = 2;
    d.receive(&admitted).unwrap();
    assert!(d.invoke(Action::Extend).is_none());
    assert!(d.invoke(Action::Cancel).is_none());
    let frame = d.invoke(Action::Start).unwrap();
    assert_eq!(frame[0], 7);
    let event = Interaction::decode(&frame[1..]).unwrap();
    assert_eq!(event.target_id, "room-timer");
    assert_eq!(event.node_id, 1);
    let invoke = event.action.unwrap();
    assert_eq!(invoke.action_id, 1);
    assert_ne!(invoke.idempotency_key, 0);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&invoke.params_json).unwrap(),
        serde_json::json!({"version":1,"revision":42})
    );
}

#[test]
fn resync_on_invalid_stream() {
    assert!(Display::default().receive(READY).is_err());
    let mut d = defined();
    d.receive(READY).unwrap();
    assert!(d.receive(READY).is_err());
    assert!(d.receive(&[3]).is_err());
    for (index, value) in [(2, 2), (38, 3), (15, b'x'), (6, 2)] {
        let mut bad = READY.to_vec();
        bad[index] = value;
        assert!(defined().receive(&bad).is_err());
    }
    assert_eq!(remaining("123:59"), Some(7439));
    assert_eq!(remaining("00:60"), None);
    assert_eq!(remaining("999999999:59"), None);
}
