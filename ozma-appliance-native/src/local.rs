// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Local actions only exist in this foreground loop. Network layouts never enter it.
use crate::{view::Canvas, Action, Event, Model, Snapshot, Window};
use serde_json::json;
use std::{
    fs,
    time::{Duration, Instant},
};

#[derive(Default)]
struct Local {
    deadline: Option<Instant>,
}

impl Local {
    fn apply(&mut self, action: Option<Action>, now: Instant) -> bool {
        match action {
            Some(Action::Quit) => return false,
            Some(Action::Invoke { id: 1, .. }) => {
                let base = self.deadline.unwrap_or(now).max(now);
                self.deadline =
                    Some((base + Duration::from_secs(60)).min(now + Duration::from_secs(3600)));
            }
            Some(Action::Invoke { id: 2, .. }) => self.deadline = None,
            _ => {}
        }
        true
    }

    fn timer(&self, now: Instant) -> String {
        match self.deadline {
            None => "Ready".into(),
            Some(end) if end <= now => "Time's up".into(),
            Some(end) => {
                let seconds = (end - now).as_millis().div_ceil(1000);
                format!("{:02}:{:02}", seconds / 60, seconds % 60)
            }
        }
    }
}

fn status() -> String {
    let uptime = fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split('.').next()?.parse::<u64>().ok())
        .map(|s| format!("Up {}h {:02}m", s / 3600, s / 60 % 60));
    let memory = fs::read_to_string("/proc/meminfo").ok().and_then(|s| {
        let line = s.lines().find(|l| l.starts_with("MemAvailable:"))?;
        let kb = line.split_whitespace().nth(1)?.parse::<u64>().ok()?;
        Some(format!("{} MiB available", kb / 1024))
    });
    [uptime, memory]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("    /    ")
}

fn dashboard() -> Snapshot {
    Snapshot {
        generation: 1,
        values: Default::default(),
        definition: json!({
            "id":"ozma-local", "version":1,
            "fields":[{"id":1,"key":"timer","type":"string"},{"id":2,"key":"status","type":"string"}],
            "actions":[{"id":1,"key":"extend"},{"id":2,"key":"reset"}],
            "layout":{"name":"Ozma    /    Local", "type":"column", "children":[
                {"type":"text","text":"Timer    {timer}"},
                {"type":"row","children":[
                    {"type":"text","text":"Add one minute","action":"extend"},
                    {"type":"text","text":"Reset","action":"reset"}]},
                {"type":"text","text":"{status}"},
                {"type":"text","text":"Arrows to move    /    OK to select    /    Back to exit"}
            ]}
        }),
    }
}

pub fn run() -> Result<(), String> {
    let mut window = Window::open()?;
    let mut canvas = Canvas::new();
    let mut model = Model::default();
    let mut state = Local::default();
    let mut snapshot = dashboard();
    let mut next_status = Instant::now();
    let mut dirty = true;
    loop {
        let now = Instant::now();
        if now >= next_status {
            snapshot.values.insert("status".into(), json!(status()));
            next_status = now + Duration::from_secs(5);
            dirty = true;
        }
        let timer = state.timer(now);
        if dirty || snapshot.values.get("timer").and_then(|v| v.as_str()) != Some(&timer) {
            snapshot.values.insert("timer".into(), json!(timer));
            model.update(Event::Display(snapshot.clone()));
            canvas.draw(&model);
            if let Some(region) = canvas.damage() {
                window.present_region(canvas.presented(), region)?;
            }
            dirty = false;
        }
        window.wait_input(Duration::from_millis(100), -1)?;
        if let Some(key) = window.poll()? {
            if !state.apply(model.key(key), Instant::now()) {
                return Ok(());
            }
            dirty = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Key;

    #[test]
    fn offline_remote_flow() {
        let mut state = Local::default();
        let mut model = Model::default();
        let mut screen = dashboard();
        let t = Instant::now();
        screen.values.insert("timer".into(), json!(state.timer(t)));
        model.update(Event::Display(screen.clone()));
        assert!(state.apply(model.key(Key::Ok), t));
        assert_eq!(state.timer(t), "01:00");
        assert_eq!(state.timer(t + Duration::from_secs(60)), "Time's up");
        state.apply(model.key(Key::Ok), t + Duration::from_secs(10));
        assert_eq!(state.timer(t + Duration::from_secs(10)), "01:50");
        model.key(Key::Right);
        screen.values.insert("timer".into(), json!("01:50"));
        model.update(Event::Display(screen));
        state.apply(model.key(Key::Ok), t);
        assert_eq!(state.timer(t), "Ready");
        assert!(!state.apply(model.key(Key::Back), t));
    }
}
