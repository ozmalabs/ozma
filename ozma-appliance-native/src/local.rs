// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Local actions only exist in this foreground loop. Network layouts never enter it.
use crate::{view::Canvas, Action, Event, Model, Snapshot, Window};
use serde_json::json;
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
#[cfg(feature = "network")]
mod queen;
mod video;

const STEPS: [u64; 3] = [1, 5, 10];
const APPS: [(&str, &str); 4] = [
    ("timer", "Timer"),
    ("hardware", "Hardware"),
    ("video", "OzmaVideo"),
    ("preferences", "Preferences"),
];

fn preferences() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(home).join(".ozma-timer-minutes"))
}

fn load_step(path: &Path) -> usize {
    let mut text = String::new();
    if fs::File::open(path)
        .and_then(|f| f.take(32).read_to_string(&mut text))
        .is_err()
    {
        return 0;
    }
    STEPS
        .iter()
        .position(|v| Some(*v) == text.trim().parse().ok())
        .unwrap_or(0)
}

fn save_step(path: &Path, step: usize) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = (|| {
        writeln!(out, "{}", STEPS[step])?;
        out.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

// Only read fixed device attributes accessible to the unprivileged app.
trait Television {
    fn device_info(&self) -> (String, String);
    fn status(&self) -> String;
}
struct LinuxTv;
impl Television for LinuxTv {
    fn device_info(&self) -> (String, String) {
        let gpu = fs::read_to_string("/sys/class/misc/mali0/device/gpuinfo")
            .ok()
            .and_then(|s| s.split_whitespace().next().map(str::to_owned))
            .unwrap_or_else(|| "Unavailable".into());
        let display = fs::read_to_string("/sys/class/graphics/fb0/virtual_size")
            .ok()
            .map(|s| s.trim().replace(',', " x "))
            .unwrap_or_else(|| "Unavailable".into());
        (gpu, display)
    }
    fn status(&self) -> String {
        status()
    }
}

#[derive(Default)]
struct Local {
    deadline: Option<Instant>,
    step: usize,
    path: Option<PathBuf>,
    feedback: &'static str,
}

impl Local {
    fn apply(&mut self, action: Option<Action>, now: Instant) -> bool {
        match action {
            Some(Action::Quit) => return false,
            Some(Action::Invoke { id: 1, .. }) => {
                let base = self.deadline.unwrap_or(now).max(now);
                self.deadline = Some(
                    (base + Duration::from_secs(60 * STEPS[self.step]))
                        .min(now + Duration::from_secs(3600)),
                );
            }
            Some(Action::Invoke { id: 2, .. }) => self.deadline = None,
            Some(Action::Invoke { id: 3, .. }) => {
                self.step = (self.step + 1) % STEPS.len();
                self.feedback = if self
                    .path
                    .as_ref()
                    .is_some_and(|p| save_step(p, self.step).is_ok())
                {
                    "Saved"
                } else {
                    "Session only"
                };
            }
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
    let tiles: Vec<_> = APPS
        .iter()
        .map(|(key, label)| json!({"type":"text","label":label,"navigate":key}))
        .collect();
    let fields: Vec<_> = [
        "timer", "status", "gpu", "display", "step", "feedback", "stats",
    ]
    .iter()
    .enumerate()
    .map(|(i, k)| json!({"id":i+1,"key":k,"type":"string"}))
    .collect();
    let snapshot = Snapshot {
        generation: 1,
        values: Default::default(),
        definition: json!({
            "id":"ozma-local", "version":1,
            "fields":fields,
            "actions":[{"id":1,"key":"extend"},{"id":2,"key":"reset"},{"id":3,"key":"cycle"}],
            "layout":{"start_page":"home","navigation":"spatial","pages":{
                "home":{"name":"Home", "type":"column", "children":[
                    {"type":"row","children":&tiles[..2]},
                    {"type":"row","children":&tiles[2..]},
                    {"type":"text","text":"Timer    {timer}"}]},
                "timer":{"name":"Timer","type":"column","children":[
                    {"type":"text","text":"{timer}"},
                    {"type":"row","children":[{"type":"text","text":"Add {step} min","action":"extend"},
                    {"type":"text","text":"Reset","action":"reset"}]},
                    {"type":"text","text":"Runs until you exit Ozma"}]},
                "hardware":{"name":"Hardware","type":"column","children":[
                    {"type":"text","text":"{status}"},
                    {"type":"text","text":"GPU    {gpu}"},
                    {"type":"text","text":"Virtual framebuffer    {display}"},
                    {"type":"text","label":"Home","navigate":{"back":true}}]},
                "video":{"name":"OzmaVideo","type":"column","children":[
                    {"type":"text","text":"Local RGBA    /    1280 x 720    /    OVO1"},
                    {"type":"text","text":"Previous update    {stats}"},
                    {"type":"text","label":"Home","navigate":{"back":true}}]},
                "preferences":{"name":"Preferences","type":"column","children":[
                    {"type":"text","text":"Timer step    {step} min","action":"cycle"},
                    {"type":"text","text":"OK cycles 1, 5 and 10 minutes    {feedback}"},
                    {"type":"text","label":"Home","navigate":{"back":true}}]}
            }}
        }),
    };
    #[cfg(feature = "network")]
    let snapshot = queen::add_entry(snapshot);
    snapshot
}

#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    #[cfg(feature = "network")]
    PairCheck,
    Home,
    Check,
    Write,
    Read,
}

pub fn run(mode: Mode) -> Result<(), String> {
    run_with(&LinuxTv, mode)
}

fn run_with(tv: &dyn Television, mode: Mode) -> Result<(), String> {
    use crate::Key::{Back, Down, Left, Ok as Select, Right, Up};
    let check = mode != Mode::Home;
    let path = match mode {
        #[cfg(feature = "network")]
        Mode::PairCheck => None,
        Mode::Home => preferences(),
        Mode::Check => None,
        Mode::Write | Mode::Read => {
            let p = preferences()
                .ok_or("Missing diagnostic HOME")?
                .with_file_name(".ozma-step-check");
            if mode == Mode::Write && p.try_exists().map_err(|e| e.to_string())? {
                return Err("Diagnostic preference already exists".into());
            }
            Some(p)
        }
    };
    let mut state = Local {
        step: path.as_deref().map(load_step).unwrap_or_default(),
        path,
        ..Default::default()
    };
    if mode == Mode::Read && state.step != 1 {
        return Err("Expected saved five-minute step".into());
    }
    // Feed the model only. Never inject remote events into VIDAA.
    let keys: &[crate::Key] = match mode {
        #[cfg(feature = "network")]
        Mode::PairCheck => &[Down, Down, Select, Back],
        Mode::Read => &[Select, Select, Back, Back],
        Mode::Write => &[Down, Right, Select, Select, Back, Back],
        _ => &[
            Right, Select, Back, Down, Select, Select, Back, Left, Select, Back, Up, Select,
            Select, Back, Back,
        ],
    };
    let mut script = keys.iter().copied();
    let mut next_key = Instant::now() + Duration::from_millis(500);
    let mut window = Window::open()?;
    let mut canvas = Canvas::new();
    let mut model = Model::default();
    let mut video = video::Video::new()?;
    let mut snapshot = dashboard();
    let (gpu, display) = tv.device_info();
    snapshot.values.insert("gpu".into(), json!(gpu));
    snapshot.values.insert("display".into(), json!(display));
    let mut next_status = Instant::now();
    let mut dirty = true;
    loop {
        let now = Instant::now();
        if now >= next_status {
            snapshot.values.insert("status".into(), json!(tv.status()));
            next_status = now + Duration::from_secs(5);
            dirty = true;
        }
        let timer = state.timer(now);
        if dirty || snapshot.values.get("timer").and_then(|v| v.as_str()) != Some(&timer) {
            snapshot
                .values
                .insert("step".into(), json!(STEPS[state.step].to_string()));
            snapshot
                .values
                .insert("feedback".into(), json!(state.feedback));
            snapshot.values.insert(
                "stats".into(),
                json!(format!("{} tiles / {} bytes", video.tiles, video.bytes)),
            );
            snapshot.values.insert("timer".into(), json!(timer));
            model.update(Event::Display(snapshot.clone()));
            canvas.draw(&model);
            if let Some(damage) = canvas.damage() {
                let encode_start = Instant::now();
                if let Some(region) = video.update(canvas.presented(), damage)? {
                    let encode_us = encode_start.elapsed().as_micros();
                    if std::env::var_os("OZMA_DFB_STATS").is_some() {
                        eprintln!(
                            "OzmaVideo OVO1 tiles={} bytes={} damage={region:?} encode_us={encode_us}",
                            video.tiles, video.bytes,
                        );
                    }
                    window.present_region(canvas.presented(), region)?;
                    if !check && std::env::var_os("OZMA_DFB_STATS").is_some() {
                        eprintln!("Local presented page={}", model.title);
                    }
                    if check {
                        eprintln!(
                            "Local check page={} step={} timer={} encode_us={encode_us}",
                            model.title,
                            STEPS[state.step],
                            state.timer(now)
                        );
                    }
                }
            }
            dirty = false;
        }
        window.wait_input(Duration::from_millis(100), -1)?;
        let input = window.poll()?;
        if check && input.is_some() {
            return Err("Local check interrupted by input".into());
        }
        let input = if check && Instant::now() >= next_key {
            next_key = Instant::now() + Duration::from_millis(400);
            Some(script.next().ok_or("Expected Back to close Home")?)
        } else {
            input
        };
        if let Some(key) = input {
            let action = model.key(key);
            #[cfg(feature = "network")]
            if matches!(action, Some(Action::Invoke { id: 4, .. })) {
                if !queen::screen(&mut window, &mut canvas, &mut video, check)? {
                    return Ok(());
                }
                dirty = true;
                continue;
            }
            if !state.apply(action, Instant::now()) {
                #[cfg(feature = "network")]
                if mode == Mode::PairCheck && script.len() == 0 {
                    return Ok(());
                }
                let completed = if mode == Mode::Write {
                    state.feedback == "Saved"
                } else {
                    state.deadline.is_some()
                };
                if check && (script.len() != 0 || state.step != 1 || !completed) {
                    return Err("Unexpected local navigation result".into());
                }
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
        assert!(state.apply(model.key(Key::Ok), t)); // open timer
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
        assert!(state.apply(model.key(Key::Back), t));
        assert!(!state.apply(model.key(Key::Back), t));
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn registry_and_saved_step() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("step");
        let mut state = Local {
            path: Some(path.clone()),
            ..Default::default()
        };
        let mut model = Model::default();
        model.update(Event::Display(dashboard()));
        for (i, (_, title)) in APPS.into_iter().enumerate() {
            model.key(Key::Ok);
            assert_eq!(model.title, title);
            if title == "Preferences" {
                state.apply(model.key(Key::Ok), Instant::now());
            }
            model.key(Key::Back);
            assert_eq!(model.title, "Home");
            match i {
                0 | 2 => {
                    model.key(Key::Right);
                }
                1 => {
                    model.key(Key::Down);
                    model.key(Key::Left);
                }
                _ => {}
            }
        }
        assert_eq!(STEPS[load_step(&path)], 5);
        fs::write(&path, "invalid").unwrap();
        assert_eq!(load_step(&path), 0);
    }
}
