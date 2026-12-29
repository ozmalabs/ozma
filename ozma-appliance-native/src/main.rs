// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
#[cfg(all(
    feature = "desktop",
    not(any(feature = "vidaa", feature = "framebuffer"))
))]
mod desktop;
#[cfg(all(
    feature = "desktop",
    not(any(feature = "vidaa", feature = "framebuffer"))
))]
use desktop::Window;
#[cfg(all(feature = "framebuffer", not(feature = "vidaa")))]
mod framebuffer;
#[cfg(all(feature = "framebuffer", not(feature = "vidaa")))]
use framebuffer::Window;
mod accessibility;
mod capabilities;
#[cfg(feature = "vidaa")]
mod vidaa;
#[cfg(feature = "vidaa")]
use vidaa::Window;
mod interaction;
mod kvma;
mod layout;
mod local;
mod media;
mod performance;
#[cfg(feature = "network")]
mod scene;
#[cfg(feature = "network")]
mod transport;
mod view;
mod wake;
use layout::Model;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::mpsc,
    time::{Duration, Instant},
};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Key {
    Touch(usize, usize),
    Left,
    Right,
    Up,
    Down,
    PageUp,
    PageDown,
    Next,
    Previous,
    Ok,
    Back,
    Quit,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    #[cfg(feature = "network")]
    Tracked(Box<Action>, u64),
    Invoke {
        id: u32,
        generation: u64,
        params: Value,
    },
    Quit,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub definition: Value,
    pub values: BTreeMap<String, Value>,
    pub generation: u64,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    #[cfg(feature = "network")]
    Receipt(u64),
    #[cfg(feature = "network")]
    MediaResult(u64, layout::Outcome),
    Pair(String),
    Status(String),
    Display(Snapshot),
    #[cfg(feature = "network")]
    Scene(scene::Frame),
}

#[cfg(feature = "network")]
fn new_key() -> Option<u64> {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut bytes = [0; 8];
    SystemRandom::new().fill(&mut bytes).ok()?;
    Some(u64::from_le_bytes(bytes).max(1))
}

fn load(path: &str) -> Result<Snapshot, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let data: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    let doc = ozma_display_definition::DisplayDefinitionDocument::parse_str(
        &data["definition"].to_string(),
    )
    .map_err(|e| e.to_string())?;
    let mut session = ozma_display_protocol::DisplaySession::default();
    use ozma_display_protocol::{proto, DisplayMessage};
    session
        .apply(DisplayMessage::Definition(
            doc.to_proto().map_err(|e| e.to_string())?,
        ))
        .map_err(|e| e.to_string())?;
    let mut update = proto::DataUpdate {
        definition_version: doc.version(),
        ..Default::default()
    };
    for field in doc.fields() {
        if let Some(v) = data["values"].get(&field.key) {
            update.values.push(
                doc.encode_field_value(field.id, v)
                    .map_err(|e| e.to_string())?,
            );
        }
    }
    session
        .apply(DisplayMessage::DataUpdate(update))
        .map_err(|e| e.to_string())?;
    let values = doc
        .fields()
        .iter()
        .filter_map(|f| Some((f.key.clone(), session.field_value(f.id)?.clone())))
        .collect();
    Ok(Snapshot {
        definition: doc.raw_document().clone(),
        values,
        generation: 1,
    })
}

fn main() -> Result<(), String> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.is_empty() || args == ["--help"] {
        println!("Display: OZMA_HIGH_CONTRAST=1, OZMA_LARGE_TEXT=1, OZMA_REDUCED_MOTION=1. Tab / Shift+Tab scan, OK selects. OZMA_ACCESSIBILITY_SOCKET=/absolute/path sends visible control semantics to a trusted Unix datagram listener in a private directory.");
        println!("Ozma Display\n  --display WSS_URL DEVICE_ID\n  --connect HTTPS_ORIGIN\n  --preview FILE.json\n  --bench-render FILE.json\n  --bench-ui FILE.json\n  --capabilities\n  --media LOCAL_FILE [--picture PLAN.json]\n  --kvma --offer FILE --cert FILE (requires a KVMA build)");
        println!("  --local (offline Ozma Home)\n  --bench-home (local focus/page and paced frame timing)\n  --check-local (scripted local navigation with disposable preferences)\n  --check-local-storage write|read (isolated restart check)");
        #[cfg(feature = "vidaa")]
        println!("  --check-remote (30-second local navigation trial)");
        return Ok(());
    }
    if args == ["--bench-home"] {
        return performance::home();
    }
    if args == ["--local"] {
        return local::run(local::Mode::Home);
    }
    #[cfg(feature = "network")]
    if args == ["--check-queen"] {
        return local::run(local::Mode::PairCheck);
    }
    if args == ["--check-local"] {
        return local::run(local::Mode::Check);
    }
    if args == ["--check-local-storage", "write"] {
        return local::run(local::Mode::Write);
    }
    if args == ["--check-local-storage", "read"] {
        return local::run(local::Mode::Read);
    }
    if args == ["--capabilities"] {
        println!(
            "{}",
            serde_json::to_string_pretty(&capabilities::offer()).map_err(|e| e.to_string())?
        );
        return Ok(());
    }
    if let [flag, rest @ ..] = args.as_slice() {
        #[cfg(feature = "vidaa")]
        if flag == "--check-remote" && rest.is_empty() {
            return performance::remote();
        }
        if flag == "--kvma" {
            return kvma::run(rest, &mut Window::open()?);
        }
        if let [file, option, plan] = rest {
            if flag == "--media" && option == "--picture" {
                return media::play_with_picture(file, plan, &mut Window::open()?);
            }
        }
        if flag == "--media" && rest.len() == 1 {
            return media::play(&rest[0], &mut Window::open()?);
        }
    }
    let mut canvas = view::Canvas::new();
    let mut model = Model::default();
    if let [mode, path] = args.as_slice() {
        if mode == "--bench-ui" || mode == "--bench-render" {
            return performance::benchmark(load(path)?, mode == "--bench-ui");
        }
        if mode == "--preview" {
            model.update(Event::Display(load(path)?));
            return canvas.preview(&model).map_err(|e| e.to_string());
        }
    }
    if !cfg!(feature = "network") {
        return Err("Display connections require the network feature".into());
    }
    let (send, actions) = wake::channel(4)?;
    canvas.enable_async_artwork();
    canvas.enable_accessibility()?;
    let (events, receive) = wake::channel(2)?;
    let mut window = Window::open()?;
    #[cfg(feature = "network")]
    let track = args[0] == "--display";
    #[cfg(feature = "network")]
    let previews = (args[0] == "--connect")
        .then(|| transport::Previews::new(events.clone()))
        .transpose()?;
    #[cfg(feature = "network")]
    let paired = previews.clone();
    std::thread::spawn(move || {
        let result: Result<(), String> = match args.as_slice() {
            #[cfg(feature = "network")]
            [flag, url] if flag == "--connect" => {
                transport::run(url.clone(), actions, events.clone(), paired.unwrap())
            }
            #[cfg(feature = "network")]
            [flag, url, device] if flag == "--display" => {
                transport::run_display(url.clone(), device.clone(), actions, events.clone())
            }
            _ => {
                drop(actions);
                Err("Use --display URL DEVICE, --connect ORIGIN or --preview FILE".to_string())
            }
        };
        let _ = events.send(Event::Status(
            if result.is_err() {
                "Connection unavailable"
            } else {
                "Disconnected"
            }
            .into(),
        ));
    });
    let mut dirty = true;
    let reduced = std::env::var("OZMA_REDUCED_MOTION").as_deref() == Ok("1");
    let mut feedback = interaction::Feedback::new(&model.event, reduced);
    let mut pressed: Option<(usize, Instant, Option<u64>, Instant)> = None;
    let mut connected = true;
    let mut stats = performance::Stats::new();
    let mut full = true;
    loop {
        let start = Instant::now();
        if connected {
            receive.drain_wake();
        }
        let mut updates = 0;
        for _ in 0..2 {
            match receive.try_recv() {
                #[cfg(feature = "network")]
                Ok(Event::MediaResult(key, outcome)) => {
                    dirty |= model.media_result(key, outcome, start);
                }
                #[cfg(feature = "network")]
                Ok(Event::Receipt(key)) => {
                    if let Some((_, end, Some(id), minimum)) = pressed.as_mut() {
                        if *id == key {
                            *end = *minimum;
                        }
                    }
                }
                Ok(event) if model.event != event => {
                    if !matches!((&model.event,&event),(Event::Display(a),Event::Display(b)) if a.generation==b.generation)
                    {
                        pressed = None;
                    }
                    if !model.update(event) {
                        feedback = interaction::Feedback::new(&model.event, reduced);
                    }
                    dirty = true;
                    updates += 1;
                }
                Ok(_) => (),
                Err(mpsc::TryRecvError::Disconnected) => {
                    connected = false;
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        let key = window.poll()?;
        let input = Instant::now();
        #[cfg(feature = "vidaa")]
        let input_start = window
            .input_age()
            .and_then(|age| input.checked_sub(age))
            .unwrap_or(input);
        #[cfg(not(feature = "vidaa"))]
        let input_start = input;
        if let Some(k) = key {
            let previous = model.focus;
            let page = model.page().map(str::to_owned);
            pressed = None;
            match interact(&mut model, k) {
                Some(Action::Quit) => {
                    let _ = send.try_send(Action::Quit);
                    break;
                }
                Some(action) => {
                    #[cfg(feature = "network")]
                    let (action, token) =
                        if track || (previews.is_some() && model.is_media_request(&action)) {
                            let id = new_key().ok_or("Cannot generate action ID")?;
                            (Action::Tracked(Box::new(action), id), Some(id))
                        } else {
                            (action, None)
                        };
                    #[cfg(not(feature = "network"))]
                    let token: Option<u64> = None;
                    match send.try_send(action) {
                        Ok(()) => {
                            #[cfg(feature = "network")]
                            if !track {
                                if let Some(id) = token {
                                    model.media_sent(id, input);
                                }
                            }
                            pressed = model.focus.map(|i| {
                                (
                                    i,
                                    input
                                        + if token.is_some() {
                                            Duration::from_millis(750)
                                        } else {
                                            feedback.press
                                        },
                                    token,
                                    input + feedback.press,
                                )
                            })
                        }
                        Err(_) => {
                            stats.rejected += 1;
                            #[cfg(feature = "network")]
                            if !track && token.is_some() {
                                model.media_unsent(input);
                            }
                        }
                    }
                }
                None => (),
            }
            feedback.input(
                input,
                pressed.is_none() && model.focus.is_some() && previous != model.focus,
                model.focus.is_some() && page.as_deref() != model.page(),
            );
            dirty = true;
        }
        if pressed.is_some_and(|(_, end, _, _)| end <= input) {
            if pressed.map(|(i, ..)| i) == model.focus {
                feedback.release(input);
            }
            pressed = None;
            dirty = true;
        }
        dirty |= model.expire_peaks(input);
        dirty |= model.expire_notice(input);
        #[cfg(feature = "network")]
        if let Some(loader) = &previews {
            dirty |= loader.update(&mut model);
        }
        dirty |= canvas.poll_artwork();
        dirty |= feedback.deadline().is_some_and(|next| next <= input);
        if dirty {
            let shown = match &model.event {
                #[cfg(feature = "network")]
                Event::Scene(frame) => {
                    canvas.announce(&model);
                    window.present(frame.pixels())?;
                    full = true;
                    true
                }
                _ => {
                    canvas.draw_motion(
                        &model,
                        pressed.map(|(i, ..)| i),
                        feedback.highlight(input),
                        feedback.draft_geometry(&model, input),
                    );
                    if full {
                        window.present(canvas.presented())?;
                        full = false;
                        true
                    } else if let Some(region) = canvas.damage() {
                        window.present_region(canvas.presented(), region)?;
                        true
                    } else {
                        false
                    }
                }
            };
            if shown {
                feedback.presented(input, Instant::now());
            }
            stats.record(start, key.map(|_| input_start), shown, updates);
            dirty = false;
        }
        // A blit can itself pump X events. Check for buffered input before waiting.
        if key.is_some() || updates > 0 {
            continue;
        }
        let until = model
            .cards
            .iter()
            .filter_map(|c| c.peak.map(|(_, end, ..)| end))
            .chain(pressed.map(|(_, end, ..)| end))
            .chain(feedback.deadline())
            .chain(model.notice_deadline())
            .min();
        let timeout = until.map_or(Duration::from_millis(250), |end| {
            end.saturating_duration_since(Instant::now())
                .min(Duration::from_millis(250))
        });
        window.wait_input(
            canvas.artwork_timeout(timeout),
            if connected { receive.wake_fd() } else { -1 },
        )?;
    }
    Ok(())
}

fn interact(model: &mut Model, key: Key) -> Option<Action> {
    if let Key::Touch(x, y) = key {
        model.scan = None;
        let i = model.cards.iter().rposition(|card| {
            let a = &card.area;
            (a.x..a.x + a.w).contains(&x) && (a.y..a.y + a.h).contains(&y)
        })?;
        if model.focus == Some(i) {
            if let Some(buttons) = model
                .scalar_panel()
                .and_then(|p| p.buttons(model.cards[i].area))
            {
                for (r, key) in buttons.into_iter().zip([Key::Back, Key::Ok]) {
                    if (r.x..r.x + r.w).contains(&x) && (r.y..r.y + r.h).contains(&y) {
                        return model.key(key);
                    }
                }
                model.tap_preset(i, x, y);
                return None;
            }
        }
        if model.tap_preset(i, x, y) {
            return None;
        }
        return model.activate(i);
    }
    model.key(key)
}

#[test]
fn hit_testing_does_not_activate_the_focused_control_on_a_miss() {
    let mut model = Model::default();
    model.update(Event::Display(load("examples/studio.json").unwrap()));
    assert!(interact(&mut model, Key::Touch(0, 0)).is_none());
    let area = model.cards.last().unwrap().area;
    assert!(matches!(
        interact(
            &mut model,
            Key::Touch(area.x + area.w / 2, area.y + area.h / 2)
        ),
        Some(Action::Invoke { id: 11, .. })
    ));
    model.update(Event::Status("Disconnected".into()));
    assert!(interact(&mut model, Key::Touch(area.x + 12, area.y + 12)).is_none());
}
