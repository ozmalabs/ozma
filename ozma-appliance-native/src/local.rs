// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Local actions only exist in this foreground loop. Network layouts never enter it.
use crate::{interaction::Feedback, view::Canvas, Action, Event, Model, Snapshot, Window};
use serde_json::json;
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
mod dashboard;
use dashboard::dashboard;
#[cfg(feature = "network")]
mod queen;
pub(crate) mod video;

pub(crate) fn submit(
    window: &mut Window,
    pixels: &[u32],
    video: &video::Video,
    region: (usize, usize, usize, usize),
) -> Result<(), String> {
    #[cfg(feature = "vidaa")]
    if std::env::var_os("OZMA_SINGLE_UPLOAD").is_none() {
        let rects = video.regions();
        // Q0618 charges for each GL call. Use one transfer when a sparse
        // batch has too many fragments or would save little bandwidth.
        let sparse = rects.len() <= 4
            && rects.iter().map(|r| r.2 * r.3).sum::<usize>() * 2 <= region.2 * region.3;
        if sparse || std::env::var_os("OZMA_SPARSE_UPLOAD").is_some() {
            return window.present_regions(pixels, rects);
        }
    }
    #[cfg(not(feature = "vidaa"))]
    let _ = video;
    window.present_region(pixels, region)
}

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

    fn remaining_seconds(end: Instant, now: Instant) -> u64 {
        let remaining = end - now;
        remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0)
    }

    fn next_tick(&self, now: Instant) -> Option<Instant> {
        // Align to the countdown's end even after a delayed frame.
        let end = self.deadline.filter(|end| *end > now)?;
        Some(end - Duration::from_secs(Self::remaining_seconds(end, now) - 1))
    }

    fn timer(&self, now: Instant) -> String {
        match self.deadline {
            None => "Ready".into(),
            Some(end) if end <= now => "Time's up".into(),
            Some(end) => {
                let seconds = Self::remaining_seconds(end, now);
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

pub(crate) fn benchmark_snapshot() -> Snapshot {
    let mut s = dashboard();
    for (k, v) in [
        ("timer", "05:00"),
        ("status", "Up 13h 42m / 650 MiB available"),
        ("gpu", "Mali-G57"),
        ("display", "1920 x 1080"),
        ("step", "5"),
        ("feedback", "Saved"),
        ("stats", "4 tiles / 20000 bytes"),
    ] {
        s.values.insert(k.into(), json!(v));
    }
    s
}

struct Interaction {
    reduced: bool,
    feedback: Feedback,
    pressed: Option<(usize, Instant)>,
}

impl Interaction {
    fn new(model: &Model) -> Self {
        let reduced = std::env::var("OZMA_REDUCED_MOTION").as_deref() == Ok("1");
        Self {
            reduced,
            feedback: Feedback::new(&model.event, reduced),
            pressed: None,
        }
    }

    fn update(&mut self, model: &mut Model, event: Event) {
        if !model.update(event) {
            self.feedback = Feedback::new(&model.event, self.reduced);
            self.pressed = None;
        } else if self.pressed.map(|(i, _)| i) != model.focus {
            self.pressed = None;
        }
    }

    fn input(&mut self, model: &mut Model, key: crate::Key, now: Instant) -> Option<Action> {
        let previous = model.focus;
        let page = model.page().map(str::to_owned);
        let action = crate::interact(model, key);
        self.pressed = action
            .as_ref()
            .and(model.focus)
            .map(|i| (i, now + self.feedback.press));
        self.feedback.input(
            now,
            self.pressed.is_none() && model.focus.is_some() && model.focus != previous,
            model.focus.is_some() && page.as_deref() != model.page(),
        );
        action
    }

    fn advance(&mut self, model: &mut Model, now: Instant) -> bool {
        let mut dirty = model.expire_peaks(now);
        if self.pressed.is_some_and(|(_, end)| end <= now) {
            self.pressed = None;
            self.feedback.release(now);
            dirty = true;
        }
        dirty || self.feedback.deadline().is_some_and(|next| next <= now)
    }

    fn draw(&mut self, canvas: &mut Canvas, model: &Model, now: Instant) {
        canvas.draw_motion(
            model,
            self.pressed.map(|(i, _)| i),
            self.feedback.highlight(now),
            self.feedback.draft_geometry(model, now),
        );
    }

    fn deadline(&self, model: &Model) -> Option<Instant> {
        model
            .cards
            .iter()
            .filter_map(|card| card.peak.map(|(_, end)| end))
            .chain(self.pressed.map(|(_, end)| end))
            .chain(self.feedback.deadline())
            .min()
    }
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
    canvas.enable_async_artwork();
    canvas.enable_accessibility()?;
    let mut model = Model::default();
    let mut interaction = Interaction::new(&model);
    let mut video = video::Video::new()?;
    let mut snapshot = dashboard();
    let (gpu, display) = tv.device_info();
    snapshot.values.insert("gpu".into(), json!(gpu));
    snapshot.values.insert("display".into(), json!(display));
    let mut next_status = Instant::now();
    let mut next_tick = None;
    let mut dirty = true;
    loop {
        let now = Instant::now();
        if now >= next_status {
            snapshot.values.insert("status".into(), json!(tv.status()));
            next_status = now + Duration::from_secs(5);
            dirty = true;
        }
        dirty |= next_tick.is_some_and(|tick| now >= tick);
        if dirty {
            next_tick = state.next_tick(now);
            snapshot
                .values
                .insert("step".into(), json!(STEPS[state.step].to_string()));
            snapshot
                .values
                .insert("feedback".into(), json!(state.feedback));
            // Refresh diagnostics on their own page. Changing this widget on
            // each D-pad event would invalidate otherwise stable card interiors.
            if model.page() == Some("video") || !snapshot.values.contains_key("stats") {
                snapshot.values.insert(
                    "stats".into(),
                    json!(if video.tiles == 0 {
                        "Ready".to_string()
                    } else {
                        format!(
                            "{} tiles / {} KiB equivalent",
                            video.tiles,
                            video.bytes.div_ceil(1024)
                        )
                    }),
                );
            }
            snapshot
                .values
                .insert("timer".into(), json!(state.timer(now)));
            interaction.update(&mut model, Event::Display(snapshot.clone()));
        }
        // Animation frames only repaint; rebuilding would also change video stats.
        let art_ready = canvas.poll_artwork();
        #[cfg(feature = "vidaa")]
        let pulse_only = !dirty
            && !art_ready
            && interaction.pressed.is_none()
            && interaction.feedback.deadline().is_some_and(|t| t <= now)
            && model.page() == Some("home");
        if interaction.advance(&mut model, now) || dirty || art_ready {
            #[cfg(feature = "vidaa")]
            let shown = if pulse_only {
                let strength = interaction.feedback.highlight(now);
                // Publish the resting border back into the base texture at
                // the end so unrelated later updates cannot revive the pulse.
                let shown = strength != 0 && window.pulse(&model, strength)?;
                if !shown {
                    canvas.draw_feedback(&model, None, strength);
                }
                shown
            } else {
                interaction.draw(&mut canvas, &model, now);
                false
            };
            #[cfg(not(feature = "vidaa"))]
            let shown = {
                interaction.draw(&mut canvas, &model, now);
                false
            };
            if shown {
                interaction.feedback.presented(now, Instant::now());
            }
            if let Some(damage) = canvas.damage().filter(|_| !shown) {
                let encode_start = Instant::now();
                if let Some(region) = video.update(canvas.presented(), damage)? {
                    let encode_us = encode_start.elapsed().as_micros();
                    if std::env::var_os("OZMA_DFB_STATS").is_some() {
                        eprintln!(
                            "OzmaVideo OVO1 tiles={} bytes={} damage={region:?} encode_us={encode_us}",
                            video.tiles, video.bytes,
                        );
                    }
                    submit(&mut window, canvas.presented(), &video, region)?;
                    interaction.feedback.presented(now, Instant::now());
                    if !check && std::env::var_os("OZMA_DFB_STATS").is_some() {
                        eprintln!("Local presented page={}", model.title);
                    }
                    if check && dirty {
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
            let action = interaction.input(&mut model, key, Instant::now());
            #[cfg(feature = "network")]
            if matches!(action, Some(Action::Invoke { id: 4, .. })) {
                interaction.pressed = None;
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
        } else {
            let until = [
                Some(next_status),
                next_tick,
                check.then_some(next_key),
                interaction.deadline(&model),
            ]
            .into_iter()
            .flatten()
            .min()
            .unwrap();
            window.wait_input(
                canvas.artwork_timeout(until.saturating_duration_since(Instant::now())),
                -1,
            )?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Key;

    #[test]
    fn countdown_deadlines_skip_missed_ticks_and_stop() {
        let t = Instant::now();
        let mut state = Local::default();
        assert_eq!(state.next_tick(t), None);
        let end = t + Duration::from_secs(5);
        state.deadline = Some(end);
        assert_eq!(state.next_tick(t), Some(t + Duration::from_secs(1)));
        assert_eq!(
            state.next_tick(t + Duration::from_millis(3150)),
            Some(end - Duration::from_secs(1))
        );
        let last = end - Duration::from_nanos(1);
        assert_eq!(state.timer(last), "00:01");
        assert_eq!(state.next_tick(last), Some(end));
        assert_eq!(state.next_tick(end), None);
    }

    #[test]
    fn feedback_survives_values_and_resets_on_replacement() {
        let t = Instant::now();
        for reduced in [false, true] {
            let mut model = Model::default();
            let mut ui = Interaction::new(&model);
            ui.reduced = reduced;
            let mut s = benchmark_snapshot();
            s.definition["meta"]["ozma_ir"]["interaction"] = json!({
                "mode":"fluid", "durations":{"focus":60,"reveal":80,"press":90,"settle":50}
            });
            ui.update(&mut model, Event::Display(s.clone()));
            ui.input(&mut model, Key::Right, t);
            assert_eq!(ui.deadline(&model), (!reduced).then_some(t));
            ui.input(&mut model, Key::Left, t);
            ui.input(&mut model, Key::Ok, t);
            assert_eq!(model.title, "Timer");
            assert_eq!(ui.deadline(&model), (!reduced).then_some(t));
            assert!(matches!(
                ui.input(&mut model, Key::Ok, t),
                Some(Action::Invoke { id: 1, .. })
            ));
            s.values.insert("timer".into(), json!("10:00"));
            ui.update(&mut model, Event::Display(s));
            let release = t + Duration::from_millis(if reduced { 120 } else { 90 });
            assert_eq!(ui.deadline(&model), Some(release));
            assert!(ui.advance(&mut model, release));
            assert!(ui.pressed.is_none());
            assert_eq!(ui.deadline(&model), (!reduced).then_some(release));
            ui.input(&mut model, Key::Ok, release);
            ui.update(&mut model, Event::Status("Disconnected".into()));
            assert_eq!(ui.deadline(&model), None);
        }
    }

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
