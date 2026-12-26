// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
#[cfg(all(feature = "desktop", not(feature = "vidaa")))]
mod desktop;
#[cfg(all(feature = "desktop", not(feature = "vidaa")))]
use desktop::Window;
#[cfg(feature = "vidaa")]
mod vidaa;
#[cfg(feature = "vidaa")]
use vidaa::Window;
mod layout;
#[cfg(feature = "network")]
mod transport;
mod view;
use layout::Model;
use serde_json::Value;
use std::{collections::BTreeMap, sync::mpsc, time::Duration};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Key {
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
    let mut canvas = view::Canvas::new();
    let mut model = Model::default();
    if let [mode, path] = args.as_slice() {
        if mode == "--preview" {
            model.update(Event::Display(load(path)?));
            return canvas.preview(&model).map_err(|e| e.to_string());
        }
    }
    let (send, actions) = mpsc::sync_channel(1);
    let (events, receive) = mpsc::channel();
    let mut window = Window::open()?;
    std::thread::spawn(move || {
        let result = match args.as_slice() {
            #[cfg(feature = "network")]
            [flag, url] if flag == "--connect" => {
                transport::run(url.clone(), actions, events.clone())
            }
            #[cfg(feature = "network")]
            [flag, url, device] if flag == "--display" => {
                transport::run_display(url.clone(), device.clone(), actions, events.clone())
            }
            _ => Err("Use --display URL DEVICE, --connect ORIGIN or --preview FILE".to_string()),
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
        for event in receive.try_iter() {
            if model.event != event {
                model.update(event);
                dirty = true;
            }
        }
        if dirty {
            window.present(canvas.draw(&model))?;
            dirty = false;
        }
        if let Some(key) = window.poll()? {
            if let Some(action) = model.key(key) {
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
