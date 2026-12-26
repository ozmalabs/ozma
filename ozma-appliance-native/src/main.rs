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
mod capabilities;
#[cfg(feature = "vidaa")]
mod vidaa;
#[cfg(feature = "vidaa")]
use vidaa::Window;
mod kvma;
mod layout;
mod media;
#[cfg(feature = "network")]
mod scene;
#[cfg(feature = "network")]
mod transport;
mod view;
use layout::Model;
use serde_json::Value;
use std::{collections::BTreeMap, sync::mpsc, time::Duration};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Key {
    Touch(usize, usize),
    Left,
    Right,
    Up,
    Down,
    Ok,
    Back,
    Quit,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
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
    Pair(String),
    Status(String),
    Display(Snapshot),
    #[cfg(feature = "network")]
    Scene(scene::Frame),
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
        println!("Ozma Display\n  --display WSS_URL DEVICE_ID\n  --connect HTTPS_ORIGIN\n  --preview FILE.json\n  --capabilities\n  --media LOCAL_FILE\n  --kvma --offer FILE --cert FILE (requires a KVMA build)");
        return Ok(());
    }
    if args == ["--capabilities"] {
        println!(
            "{}",
            serde_json::to_string_pretty(&capabilities::offer()).map_err(|e| e.to_string())?
        );
        return Ok(());
    }
    if let [flag, rest @ ..] = args.as_slice() {
        if flag == "--kvma" {
            return kvma::run(rest, &mut Window::open()?);
        }
        if flag == "--media" && rest.len() == 1 {
            return media::play(&rest[0], &mut Window::open()?);
        }
    }
    let mut canvas = view::Canvas::new();
    let mut model = Model::default();
    if let [mode, path] = args.as_slice() {
        if mode == "--preview" {
            model.update(Event::Display(load(path)?));
            return canvas.preview(&model).map_err(|e| e.to_string());
        }
    }
    if !cfg!(feature = "network") {
        return Err("Display connections require the network feature".into());
    }
    let (send, actions) = mpsc::sync_channel(1);
    let (events, receive) = mpsc::sync_channel(2);
    let mut window = Window::open()?;
    std::thread::spawn(move || {
        let result: Result<(), String> = match args.as_slice() {
            #[cfg(feature = "network")]
            [flag, url] if flag == "--connect" => {
                transport::run(url.clone(), actions, events.clone())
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
    loop {
        for event in receive.try_iter().take(2) {
            if model.event != event {
                model.update(event);
                dirty = true;
            }
        }
        dirty |= model.expire_peaks(std::time::Instant::now());
        if dirty {
            match &model.event {
                #[cfg(feature = "network")]
                Event::Scene(frame) => window.present(frame.pixels())?,
                _ => window.present(canvas.draw(&model))?,
            }
            dirty = false;
        }
        if let Some(key) = window.poll()? {
            if let Some(action) = interact(&mut model, key) {
                let quit = action == Action::Quit;
                let _ = send.try_send(action);
                if quit {
                    break;
                }
            }
            dirty = true;
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    Ok(())
}

fn interact(model: &mut Model, key: Key) -> Option<Action> {
    if let Key::Touch(x, y) = key {
        let i = model.cards.iter().rposition(|card| {
            let a = &card.area;
            (a.x..a.x + a.w).contains(&x) && (a.y..a.y + a.h).contains(&y)
        })?;
        let action = model.cards[i].action.clone()?;
        model.focus = Some(i);
        return Some(action);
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
