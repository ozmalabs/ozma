// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
#[cfg(all(feature = "desktop", not(feature = "vidaa")))]
mod desktop;
#[cfg(feature = "network")]
mod transport;
#[cfg(feature = "vidaa")]
mod vidaa;
mod view;
#[cfg(all(feature = "desktop", not(feature = "vidaa")))]
use desktop::Window;
#[cfg(feature = "vidaa")]
use vidaa::Window;

use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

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
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Action {
    Start,
    Extend,
    Cancel,
    Quit,
}
#[derive(PartialEq, Eq)]
pub enum Event {
    Pair(String),
    Status(String),
    Timer {
        status: String,
        seconds: u32,
        admitted: bool,
    },
}

struct Model {
    event: Event,
    focus: usize,
    demo: bool,
}
impl Model {
    fn running(&self) -> bool {
        matches!(&self.event, Event::Timer{status,..} if status == "Running")
    }
    fn actions(&self) -> &'static [(Action, &'static str)] {
        match &self.event {
            Event::Timer { admitted: true, .. } if self.running() => &[
                (Action::Extend, "Add 1 minute"),
                (Action::Cancel, "Cancel timer"),
            ],
            Event::Timer {
                admitted: true,
                status,
                ..
            } if matches!(status.as_str(), "Ready" | "Expired" | "Cancelled") => {
                &[(Action::Start, "Start 1 minute")]
            }
            _ => &[],
        }
    }
    fn update(&mut self, event: Event) {
        let was_running = self.running();
        self.event = event;
        if was_running != self.running() || self.focus >= self.actions().len() {
            self.focus = 0;
        }
    }
    fn key(&mut self, key: Key) -> Option<Action> {
        let n = self.actions().len();
        match key {
            Key::Back | Key::Quit => return Some(Action::Quit),
            Key::Left | Key::Up if n > 0 => self.focus = (self.focus + n - 1) % n,
            Key::Right | Key::Down if n > 0 => self.focus = (self.focus + 1) % n,
            Key::Ok => return self.actions().get(self.focus).map(|a| a.0),
            _ => (),
        }
        None
    }
}

fn demo(actions: mpsc::Receiver<Action>, events: mpsc::Sender<Event>) {
    let mut end = None::<Instant>;
    let mut status = "Ready";
    loop {
        let left = end.map_or(0, |t| {
            t.saturating_duration_since(Instant::now())
                .as_secs_f64()
                .ceil() as u32
        });
        if left == 0 && end.take().is_some() {
            status = "Expired";
        }
        if events
            .send(Event::Timer {
                status: status.into(),
                seconds: left,
                admitted: true,
            })
            .is_err()
        {
            break;
        }
        match actions.recv_timeout(Duration::from_millis(250)) {
            Ok(Action::Start) if end.is_none() => {
                end = Some(Instant::now() + Duration::from_secs(60));
                status = "Running";
            }
            Ok(Action::Extend) => {
                if let Some(t) = &mut end {
                    *t += Duration::from_secs(60)
                }
            }
            Ok(Action::Cancel) => {
                end = None;
                status = "Cancelled";
            }
            Ok(Action::Quit) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            _ => (),
        }
    }
}

fn main() -> Result<(), String> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let mut canvas = view::Canvas::new();
    let mut model = Model {
        event: Event::Status("Connecting…".into()),
        focus: 0,
        demo: false,
    };
    if args == ["--preview"] {
        model.demo = true;
        model.update(Event::Timer {
            status: "Running".into(),
            seconds: 84,
            admitted: true,
        });
        return canvas.preview(&model).map_err(|e| e.to_string());
    }
    let mut window = Window::open()?;
    let (send, actions) = mpsc::sync_channel(1);
    let (events, receive) = mpsc::channel();
    match args.as_slice() {
        [flag] if flag == "--demo" => {
            model.demo = true;
            std::thread::spawn(move || demo(actions, events));
        }
        #[cfg(feature = "network")]
        [flag, url] if flag == "--connect" && url.starts_with("https://") => {
            let url = url.clone();
            std::thread::spawn(move || {
                let _ = transport::run(url, actions, events.clone());
                let _ = events.send(Event::Status("Disconnected".into()));
            });
        }
        _ => return Err("Use --demo, --preview or --connect https://HOST (network build)".into()),
    }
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
                let _ = send.try_send(action);
                if action == Action::Quit {
                    break;
                }
            }
            dirty = true;
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn focus_and_withdrawal() {
        let mut m = Model {
            event: Event::Pair("EXAMPLE".into()),
            focus: 0,
            demo: false,
        };
        assert_eq!(m.key(Key::Ok), None);
        let running = |admitted| Event::Timer {
            status: "Running".into(),
            seconds: 40,
            admitted,
        };
        m.update(running(true));
        assert_eq!(m.key(Key::Ok), Some(Action::Extend));
        m.key(Key::Left);
        assert_eq!(m.key(Key::Ok), Some(Action::Cancel));
        m.update(running(false));
        assert_eq!(m.key(Key::Ok), None);
        m.update(running(true));
        assert_eq!(m.key(Key::Ok), Some(Action::Extend));
        m.update(Event::Status("Offline".into()));
        assert_eq!(m.key(Key::Ok), None);
        assert_eq!(m.key(Key::Back), Some(Action::Quit));
    }
}
