// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use crate::Event;
use std::time::{Duration, Instant};

const FRAME: Duration = Duration::from_millis(16);

pub(crate) struct Feedback {
    focus: Duration,
    reveal: Duration,
    settle: Duration,
    pub press: Duration,
    pulse: Option<Pulse>,
    interval: Duration,
    sweep: Option<Sweep>,
}

// Only local draft geometry moves. Text, owner readings and dispatched values
// always use the exact integers from the model.
struct Sweep {
    focus: Option<usize>,
    brightness: bool,
    from: f32,
    tangent: f32,
    target: u32,
    start: Instant,
    next: Option<Instant>,
}

impl Sweep {
    // Cubic Hermite with a zero final slope. Derivatives are per normalized
    // duration, which is fixed for the lifetime of a feedback controller.
    fn sample(&self, now: Instant, duration: Duration) -> (f32, f32) {
        let t = (now.saturating_duration_since(self.start).as_secs_f32() / duration.as_secs_f32())
            .min(1.);
        let end = self.target as f32;
        let delta = end - self.from;
        let value = self.from + t * t * (3. - 2. * t) * delta + t * (1. - t).powi(2) * self.tangent;
        let velocity = (1. - t) * (6. * t * delta + (1. - 3. * t) * self.tangent);
        (
            value.clamp(self.from.min(end), self.from.max(end)),
            velocity,
        )
    }

    fn retarget(&self, now: Instant, duration: Duration, target: u32) -> (f32, f32) {
        let (position, velocity) = self.sample(now, duration);
        let delta = target as f32 - position;
        // Preserve compatible velocity. Brake on reversal or a close target
        // so the marker cannot overshoot even at the ends of the instrument.
        (
            position,
            velocity.clamp((3. * delta).min(0.), (3. * delta).max(0.)),
        )
    }
}

struct Pulse {
    end: Instant,
    duration: Duration,
    next: Instant,
    sampled: Option<Instant>,
}

impl Feedback {
    pub fn new(event: &Event, reduced: bool) -> Self {
        let mut feedback = Self {
            press: Duration::from_millis(120),
            focus: Duration::ZERO,
            reveal: Duration::ZERO,
            settle: Duration::ZERO,
            pulse: None,
            interval: FRAME,
            sweep: None,
        };
        if let Event::Display(s) = event {
            let hint = &s.definition["meta"]["ozma_ir"]["interaction"];
            let veto = |v: &serde_json::Value| v["accessibility"]["reduced_motion"] == true;
            if !reduced
                && !veto(&s.definition)
                && !veto(&s.definition["meta"]["ozma_ir"])
                && !veto(&s.definition["layout"])
                && hint["mode"] == "fluid"
            {
                let timings = ["focus", "press", "reveal", "settle"]
                    .map(|key| hint["durations"][key].as_u64().filter(|ms| *ms <= 300));
                if let [Some(focus), Some(press), Some(reveal), Some(settle)] = timings {
                    feedback.focus = Duration::from_millis(focus);
                    feedback.reveal = Duration::from_millis(reveal);
                    feedback.settle = Duration::from_millis(settle);
                    feedback.press = Duration::from_millis(press.max(40));
                }
            }
        }
        feedback
    }

    // Only one ring animates. A new input supersedes even an unfinished fade.
    pub fn input(&mut self, now: Instant, moved: bool, page_changed: bool) {
        self.pulse = None;
        if page_changed {
            self.start(now, self.reveal);
        } else if moved {
            self.start(now, self.focus);
        }
    }

    pub fn release(&mut self, now: Instant) {
        self.start(now, self.settle);
    }

    fn start(&mut self, now: Instant, duration: Duration) {
        self.pulse = (!duration.is_zero()).then_some(Pulse {
            end: now + duration,
            duration,
            next: now,
            sampled: None,
        });
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.pulse
            .as_ref()
            .map(|p| p.next)
            .into_iter()
            .chain(self.sweep.as_ref().and_then(|s| s.next))
            .min()
    }

    pub fn draft_geometry(&mut self, model: &crate::Model, now: Instant) -> Option<f32> {
        let Some(panel) = model
            .scalar_panel()
            .filter(|p| p.draft.is_some() && !p.waiting && !self.focus.is_zero())
        else {
            self.sweep = None;
            return None;
        };
        let duration = self.focus.min(Duration::from_millis(180));
        let target = panel.draft?;
        let previous = self
            .sweep
            .take()
            .filter(|s| s.focus == model.focus && s.brightness == panel.brightness);
        let mut sweep = match previous {
            Some(s) if s.target == target => s,
            old => {
                let (from, tangent) = old.map_or((panel.actual as f32, 0.), |s| {
                    s.retarget(now, duration, target)
                });
                Sweep {
                    focus: model.focus,
                    brightness: panel.brightness,
                    from,
                    tangent,
                    target,
                    start: now,
                    next: None,
                }
            }
        };
        let value = sweep.sample(now, duration).0;
        let end = sweep.start + duration;
        sweep.next =
            (now < end && sweep.from != target as f32).then_some((now + self.interval).min(end));
        self.sweep = Some(sweep);
        Some(value)
    }

    // Sample elapsed time, skipping missed frames on slow displays.
    pub fn highlight(&mut self, now: Instant) -> u8 {
        let Some(p) = &mut self.pulse else { return 0 };
        if now >= p.end {
            self.pulse = None;
            return 0;
        }
        p.sampled = Some(now);
        p.next = (now + self.interval).min(p.end);
        let remaining = (p.end - now).as_secs_f32() / p.duration.as_secs_f32();
        (160.0 * remaining * remaining).ceil() as u8
    }

    pub fn presented(&mut self, start: Instant, end: Instant) {
        // Leave a quarter of the measured API time free between submissions.
        // Back off immediately, then halve excess spacing on faster frames.
        let cost = end.saturating_duration_since(start).min(FRAME * 4);
        let target = (cost + cost / 4).clamp(FRAME, FRAME * 4);
        self.interval = target + self.interval.saturating_sub(target) / 2;

        // Only reschedule the sampled pulse. Fresh input is always due now.
        if let Some(p) = &mut self.pulse {
            if p.sampled == Some(start) {
                p.next = (start + self.interval).min(p.end);
                p.sampled = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn display(hint: serde_json::Value) -> Event {
        let mut s = crate::load("examples/studio.json").unwrap();
        s.definition["meta"]["ozma_ir"]["interaction"] = hint;
        Event::Display(s)
    }

    #[test]
    fn sweep_carries_velocity_and_brakes_without_overshoot() {
        let start = Instant::now();
        let duration = Duration::from_millis(120);
        let mid = start + duration / 2;
        let sweep = Sweep {
            start,
            focus: Some(1),
            brightness: true,
            from: 0.,
            target: 60,
            tangent: 0.,
            next: None,
        };
        assert_eq!(sweep.retarget(mid, duration, 100), (30., 90.));
        assert_eq!(sweep.retarget(mid, duration, 31), (30., 3.));
        assert_eq!(sweep.retarget(mid, duration, 10), (30., 0.));
        assert_eq!(sweep.sample(start + duration * 10, duration), (60., 0.));
    }

    #[test]
    fn scene_accessibility_veto_wins_over_fluid_hint() {
        let mut event = display(
            json!({"mode":"fluid","durations":{"focus":160,"press":90,"reveal":200,"settle":220}}),
        );
        let Event::Display(s) = &mut event else {
            unreachable!()
        };
        s.definition["meta"]["ozma_ir"]["accessibility"] = json!({"reduced_motion":true});
        let mut f = Feedback::new(&event, false);
        f.input(Instant::now(), true, true);
        assert_eq!(f.deadline(), None);
    }

    #[test]
    fn static_by_default_and_host_veto_wins() {
        let now = Instant::now();
        for (mode, veto) in [("still", false), ("unknown", false), ("fluid", true)] {
            let mut f = Feedback::new(
                &display(json!({"mode":mode,"durations":{"press":300}})),
                veto,
            );
            f.input(now, true, false);
            assert_eq!(f.deadline(), None);
            f.release(now);
            assert_eq!(f.highlight(now), 0);
            assert_eq!(f.deadline(), None);
            assert_eq!(f.press, Duration::from_millis(120));
        }
    }

    fn fluid() -> Feedback {
        Feedback::new(
            &display(
                json!({"mode":"fluid","durations":{"focus":160,"press":90,"reveal":200,"settle":220}}),
            ),
            false,
        )
    }

    #[test]
    fn interrupts_skip_stale_frames_and_stop() {
        let mut f = fluid();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        assert_eq!(f.press, Duration::from_millis(90));
        f.input(start, true, false);
        assert_eq!(f.highlight(start), 160);
        assert_eq!(f.deadline(), Some(at(16)));
        assert_eq!(f.highlight(at(80)), 40);
        f.input(at(81), true, false);
        assert_eq!(f.highlight(at(81)), 160);
        f.input(at(82), false, false);
        assert_eq!(f.deadline(), None);
        f.release(at(172));
        assert!(f.highlight(at(390)) > 0);
        assert_eq!(f.deadline(), Some(at(392)));
        assert_eq!(f.highlight(at(392)), 0);
        assert_eq!(f.deadline(), None);
        f.input(at(400), false, true);
        assert_eq!(f.highlight(at(500)), 40);
        assert_eq!(f.highlight(at(600)), 0);
        assert_eq!(f.deadline(), None);
    }

    #[test]
    fn slow_submits_space_frames_without_stretching_the_fade() {
        let mut f = fluid();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        f.input(start, true, false);
        assert_eq!(f.highlight(start), 160);
        f.presented(start, at(32));
        assert_eq!(f.deadline(), Some(at(40)));
        assert_eq!(f.highlight(at(40)), 90);
        f.presented(at(40), at(44));
        assert_eq!(f.deadline(), Some(at(68)));
        assert_eq!(f.highlight(at(80)), 40);
        f.presented(at(80), at(136));
        assert_eq!(f.deadline(), Some(at(144)));
        assert!(f.highlight(at(144)) > 0);
        f.presented(at(144), at(180));
        assert_eq!(f.deadline(), Some(at(160)));
        assert_eq!(f.highlight(at(180)), 0);
        f.presented(at(180), at(200));
        assert_eq!(f.deadline(), None);
    }

    #[test]
    fn submit_history_never_delays_first_feedback() {
        let mut f = fluid();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        f.presented(start, at(100));
        assert_eq!(f.deadline(), None);
        f.input(at(100), true, false);
        assert_eq!(f.deadline(), Some(at(100)));
        assert_eq!(f.highlight(at(100)), 160);
        assert_eq!(f.deadline(), Some(at(164)));
        f.input(at(110), false, true);
        f.presented(at(100), at(110));
        assert_eq!(f.deadline(), Some(at(110)));
        assert_eq!(f.highlight(at(110)), 160);
        f.release(at(120));
        assert_eq!(f.deadline(), Some(at(120)));
        assert_eq!(f.highlight(at(120)), 160);
    }

    #[test]
    fn bounded_and_tolerant_of_bad_hints() {
        let mut f = Feedback::new(
            &display(
                json!({"mode":"fluid","durations":{"focus":0,"press":u64::MAX,"settle":"bad"}}),
            ),
            false,
        );
        let now = Instant::now();
        assert_eq!(f.press, Duration::from_millis(120));
        f.input(now, true, false);
        assert_eq!(f.deadline(), None);
        f.release(now);
        assert_eq!(f.deadline(), None);
        assert_eq!(f.highlight(now + Duration::from_millis(220)), 0);
        assert_eq!(f.deadline(), None);
    }

    #[test]
    fn shared_ir_presets_reach_native_feedback() {
        let cases: Vec<serde_json::Value> = serde_json::from_str(include_str!(
            "../../tests/fixtures/display_ir/interaction_motion.json"
        ))
        .unwrap();
        for case in cases {
            let hint = &case["expected"];
            let f = Feedback::new(&display(hint.clone()), false);
            if hint["mode"] == "fluid" {
                for (key, duration) in [
                    ("focus", f.focus),
                    ("press", f.press),
                    ("reveal", f.reveal),
                    ("settle", f.settle),
                ] {
                    assert_eq!(
                        Some(duration.as_millis() as u64),
                        hint["durations"][key].as_u64()
                    );
                }
            } else {
                assert_eq!(f.focus + f.reveal + f.settle, Duration::ZERO);
            }
        }
    }
}
