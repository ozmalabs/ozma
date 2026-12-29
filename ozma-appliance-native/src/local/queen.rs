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
    canvas.enable_async_artwork();
    let (events, receive) = wake::channel(2)?;
    let previews = crate::transport::Previews::new(events.clone())?;
    let paired = previews.clone();
    std::thread::Builder::new()
        .name("paired-display".into())
        .spawn(move || {
            let _ = crate::transport::run(ORIGIN.into(), actions, events, paired);
        })
        .map_err(|e| e.to_string())?;
    let mut model = Model::default();
    model.update(Event::Status("Contacting Queen".into()));
    let mut interaction = Interaction::new(&model);
    let deadline = Instant::now() + Duration::from_secs(9);
    let mut dirty = true;
    loop {
        receive.drain_wake();
        // Draining the wake socket can consume notifications for both queue slots.
        let mut pending = true;
        match receive.try_recv() {
            Ok(Event::Receipt(_)) => (),
            Ok(Event::MediaResult(key, outcome)) => {
                dirty |= model.media_result(key, outcome, Instant::now())
            }
            Err(TryRecvError::Empty) => pending = false,
            Ok(Event::Scene(_)) | Err(TryRecvError::Disconnected) if !check => return Ok(true),
            Ok(Event::Scene(_)) | Err(TryRecvError::Disconnected) => {
                return Err("Shared timer unavailable".into())
            }
            Ok(event) if model.event != event => {
                interaction.update(&mut model, event);
                dirty = true;
            }
            _ => (),
        }
        let now = Instant::now();
        dirty |= interaction.advance(&mut model, now);
        dirty |= model.expire_notice(now);
        dirty |= canvas.poll_artwork();
        dirty |= previews.update(&mut model);
        if dirty {
            interaction.draw(canvas, &model, now);
            if let Some(damage) = canvas.damage() {
                if let Some(region) = video.update(canvas.presented(), damage)? {
                    submit(window, canvas.presented(), video, region)?;
                    interaction.feedback.presented(now, Instant::now());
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
        if let Some(key) = window.poll()? {
            if check {
                return Err("Pairing check interrupted".into());
            }
            match key {
                Key::Quit => return Ok(false),
                Key::Back => return Ok(true),
                _ => {
                    if let Some(action) = interaction.input(&mut model, key, Instant::now()) {
                        if model.is_media_request(&action) {
                            let id = crate::new_key().ok_or("Cannot generate action ID")?;
                            if send.try_send(Action::Tracked(Box::new(action), id)).is_ok() {
                                model.media_sent(id, Instant::now());
                            } else {
                                model.media_unsent(Instant::now());
                            }
                        } else if send.try_send(action).is_err() {
                            return Ok(true);
                        }
                    }
                }
            }
            dirty = true;
        } else if !pending {
            let timeout = interaction
                .deadline(&model)
                .into_iter()
                .chain(check.then_some(deadline))
                .chain(model.notice_deadline())
                .min()
                .map_or(Duration::MAX, |end| {
                    end.saturating_duration_since(Instant::now())
                });
            window.wait_input(canvas.artwork_timeout(timeout), receive.wake_fd())?;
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
