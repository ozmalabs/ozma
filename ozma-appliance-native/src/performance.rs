use std::{collections::VecDeque, time::Instant};

#[cfg(feature = "vidaa")]
pub fn remote() -> Result<(), String> {
    use crate::{view::Canvas, Event, Key, Model, Window};
    use std::time::Duration;
    let mut model = Model::default();
    model.update(Event::Display(crate::Snapshot{generation:1,values:Default::default(),definition:serde_json::json!({
        "id":"remote-check","version":1,"fields":[],"actions":[{"id":1,"key":"one"},{"id":2,"key":"two"}],
        "layout":{"name":"Ozma remote test   /   Press Left or Right, then Back","type":"row","children":[
            {"type":"text","text":"Left","action":"one"},{"type":"text","text":"Right","action":"two"}]}
    })}));
    let mut canvas = Canvas::new();
    let mut window = Window::open()?;
    window.present(canvas.draw(&model))?;
    let mut dispatch = Samples::default();
    let mut evdev = Samples::default();
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(30) {
        window.wait_input(Duration::from_millis(50), -1)?;
        match window.poll()? {
            Some(Key::Back | Key::Quit) => break,
            Some(k @ (Key::Left | Key::Right | Key::Up | Key::Down)) => {
                let at = Instant::now();
                let age = window.input_age();
                let _ = model.key(k);
                window.present(canvas.draw(&model))?;
                let elapsed = at.elapsed();
                dispatch.push(elapsed.as_micros() as u64);
                if let Some(age) = age {
                    evdev.push((age + elapsed).as_micros() as u64);
                }
            }
            _ => (),
        }
    }
    println!(
        "{}",
        serde_json::json!({"dispatch_to_flip_us":dispatch.summary(),"evdev_to_flip_us":evdev.summary()})
    );
    Ok(())
}

/// Exercise the same layout and presentation path using local model events.
/// Never inject OS keys, dispatch actions, or contact a controller.
pub fn benchmark(snapshot: crate::Snapshot, visible: bool) -> Result<(), String> {
    use crate::{view::Canvas, Event, Key, Model, Window};
    let mut model = Model::default();
    model.update(Event::Display(snapshot));
    let mut canvas = Canvas::new();
    let mut window = if visible { Some(Window::open()?) } else { None };
    let mut render = Samples::default();
    let mut total = Samples::default();
    let mut page = Samples::default();
    let mut focus = Samples::default();
    let begin = Instant::now();
    let interval = std::env::var("OZMA_BENCH_INTERVAL_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
        .min(1000);
    for i in 0..101 {
        if begin.elapsed().as_secs() >= 8 {
            break;
        }
        if let Some(w) = window.as_mut() {
            if matches!(w.poll()?, Some(Key::Quit | Key::Back)) {
                break;
            }
        }
        let start = Instant::now();
        if i != 0 {
            let _ = model.key([Key::Back, Key::Ok, Key::Right, Key::Left][i % 4]);
        }
        canvas.draw(&model);
        let Some(region) = canvas.damage() else {
            continue;
        };
        let cpu = start.elapsed().as_micros() as u64;
        if let Some(w) = window.as_mut() {
            w.present_region(canvas.presented(), region)?;
        }
        let us = start.elapsed().as_micros() as u64;
        if i != 0 {
            render.push(cpu);
            total.push(us);
            if i % 4 < 2 {
                page.push(us)
            } else {
                focus.push(us)
            }
        }
        if interval > 0 {
            std::thread::sleep(std::time::Duration::from_millis(interval));
        }
    }
    println!(
        "{}",
        serde_json::json!({"window":visible,"render_us":render.summary(),"total_us":total.summary(),"page_us":page.summary(),"focus_us":focus.summary()})
    );
    Ok(())
}

#[derive(Default)]
struct Samples(VecDeque<u64>);
impl Samples {
    fn push(&mut self, us: u64) {
        if self.0.len() == 4096 {
            self.0.pop_front();
        }
        self.0.push_back(us);
    }
    fn summary(&self) -> serde_json::Value {
        let mut sorted: Vec<_> = self.0.iter().copied().collect();
        sorted.sort_unstable();
        let percentile = |p: usize| {
            sorted
                .get((p * sorted.len()).div_ceil(100).saturating_sub(1))
                .copied()
        };
        serde_json::json!({"samples":sorted.len(),"p50":percentile(50),"p95":percentile(95),"p99":percentile(99)})
    }
}
#[derive(Default)]
pub struct Stats {
    enabled: bool,
    frames: Samples,
    inputs: Samples,
    over_budget: u64,
    coalesced: u64,
    pub rejected: u64,
}
impl Stats {
    pub fn new() -> Self {
        Self {
            enabled: std::env::var("OZMA_UI_STATS").as_deref() == Ok("1"),
            frames: Samples::default(),
            inputs: Samples::default(),
            over_budget: 0,
            coalesced: 0,
            rejected: 0,
        }
    }
    pub fn record(&mut self, start: Instant, input: Option<Instant>, shown: bool, updates: u64) {
        if !self.enabled {
            return;
        }
        self.coalesced += updates.saturating_sub(1);
        if !shown {
            return;
        }
        let end = Instant::now();
        let us = (end - start).as_micros() as u64;
        self.frames.push(us);
        self.over_budget += u64::from(us > 16666);
        let input_us = input.map(|at| (end - at).as_micros() as u64);
        if let Some(t) = input_us {
            self.inputs.push(t);
        }
        eprintln!(
            "ozma-frame {}",
            serde_json::json!({"work_us":us,"input_us":input_us,"updates":updates})
        );
    }
}
impl Drop for Stats {
    fn drop(&mut self) {
        if self.enabled {
            eprintln!(
                "ozma-ui {}",
                serde_json::json!({"work_us":self.frames.summary(),"input_us":self.inputs.summary(),"over_60hz_budget":self.over_budget,"coalesced_updates":self.coalesced,"rejected_actions":self.rejected})
            );
        }
    }
}
#[test]
fn percentiles_are_bounded() {
    let mut s = Samples::default();
    assert!(s.summary()["p95"].is_null());
    for i in 1..=100 {
        s.push(i);
    }
    assert_eq!(s.summary()["p99"], 99);
    for i in 0..5000 {
        s.push(i);
    }
    assert_eq!(s.summary()["samples"], 4096);
}
