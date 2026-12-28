// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! The paired appliance owns a separate model and never dispatches local actions.
use super::*;
use crate::{wake, Key};
use std::sync::mpsc::TryRecvError;

const ORIGIN: &str = "https://ozma-tv.hrdwrbob.net";

pub(super) fn add_entry(mut s: Snapshot) -> Snapshot {
    s.definition["actions"]
        .as_array_mut()
        .unwrap()
        .push(json!({"key":"queen","id":4}));
    s.definition["layout"]["pages"]["home"]["children"][2] = json!({"type":"row","children":[
        {"type":"text","text":"Queen  /  Shared timer","action":"queen"},
        {"type":"text","text":"Timer    {timer}"}]});
    s
}

pub(super) fn screen(
    window: &mut Window,
    canvas: &mut Canvas,
    video: &mut video::Video,
    check: bool,
) -> Result<bool, String> {
    let (send, actions) = wake::channel(4)?;
    let (events, receive) = wake::channel(2)?;
    std::thread::Builder::new()
        .name("paired-display".into())
        .spawn(move || {
            let _ = crate::transport::run(ORIGIN.into(), actions, events);
        })
        .map_err(|e| e.to_string())?;
    let mut model = Model::default();
    model.update(Event::Status("Contacting Queen".into()));
    let deadline = Instant::now() + Duration::from_secs(9);
    let mut dirty = true;
    loop {
        receive.drain_wake();
        match receive.try_recv() {
            Ok(Event::Receipt(_)) => (),
            Ok(Event::Scene(_)) | Err(TryRecvError::Disconnected) if !check => return Ok(true),
            Ok(Event::Scene(_)) | Err(TryRecvError::Disconnected) => {
                return Err("Shared timer unavailable".into())
            }
            Ok(event) if model.event != event => {
                model.update(event);
                dirty = true;
            }
            _ => (),
        }
        if dirty {
            canvas.draw(&model);
            if let Some(damage) = canvas.damage() {
                if let Some(region) = video.update(canvas.presented(), damage)? {
                    window.present_region(canvas.presented(), region)?;
                }
            }
            dirty = false;
            if check && matches!(model.event, Event::Pair(_)) {
                eprintln!("Queen HTTPS pairing prompt presented");
                return Ok(true);
            }
        }
        if check && Instant::now() >= deadline {
            return Err("Queen pairing timeout".into());
        }
        window.wait_input(Duration::from_millis(100), receive.wake_fd())?;
        if let Some(key) = window.poll()? {
            if check {
                return Err("Pairing check interrupted".into());
            }
            match key {
                Key::Quit => return Ok(false),
                Key::Back => return Ok(true),
                _ => {
                    if let Some(action) = crate::interact(&mut model, key) {
                        if send.try_send(action).is_err() {
                            return Ok(true);
                        }
                    }
                }
            }
            dirty = true;
        }
    }
}

#[test]
fn shared_entry_is_separate() {
    let mut model = Model::default();
    model.update(Event::Display(dashboard()));
    model.key(Key::Down);
    model.key(Key::Down);
    assert!(matches!(
        model.key(Key::Ok),
        Some(Action::Invoke { id: 4, .. })
    ));
}
