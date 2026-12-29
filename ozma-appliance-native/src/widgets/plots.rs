use super::{Canvas, Card};
use std::f32::consts::PI;

impl Canvas {
    pub(super) fn plot(&mut self, c: &Card) -> bool {
        let a = c.area;
        let t = c.theme;
        let x = (a.x + a.w / 2) as f32;
        let y = (a.y + a.h / 2) as f32;
        match c.kind.as_str() {
            "vu_meter" => {
                let length = if c.vertical { a.h - 32 } else { a.w - 32 };
                let count = c.segments.min(length / 3).max(1);
                let live = (c.fraction.unwrap_or_default() * count as f64).ceil() as usize;
                let peak = c
                    .peak
                    .map(|(value, _)| (value * count as f64).ceil() as usize);
                for i in 0..count {
                    let start = i * length / count;
                    let size = (i + 1) * length / count - start - 1;
                    let color = if peak == Some(i + 1) {
                        t.foreground
                    } else if i < live {
                        t.accent
                    } else {
                        t.track
                    };
                    if c.vertical {
                        self.rect(
                            a.x + 16,
                            a.y + a.h - 16 - start - size,
                            a.w - 32,
                            size,
                            0,
                            color,
                        );
                    } else {
                        self.rect(a.x + 16 + start, a.y + 16, size, a.h - 32, 0, color);
                    }
                }
            }
            "gauge" if a.w >= 76 => {
                let radius = (a.w.min(a.h) as f32 - 28.) * 0.5;
                let thickness = (radius * 0.15).max(4.) as usize;
                let steps = (radius * 7.) as usize;
                for i in 0..=steps {
                    let f = i as f32 / steps as f32;
                    let (dy, dx) = ((0.75 + 1.5 * f) * PI).sin_cos();
                    let ink = if c.fraction.is_some_and(|p| p > 0. && f <= p as f32) {
                        t.accent
                    } else {
                        t.track
                    };
                    self.rect(
                        (x + dx * radius) as usize - thickness / 2,
                        (y + dy * radius) as usize - thickness / 2,
                        thickness,
                        thickness,
                        thickness / 2,
                        ink,
                    );
                }
                let size = t
                    .size
                    .unwrap_or(64.)
                    .min(radius * 0.53)
                    .min(radius * 2.2 / c.value.chars().count().max(1) as f32);
                self.text(&c.value, x, y + size * 0.25, size, t.foreground);
                let label = (radius * 0.29)
                    .min(25.)
                    .min(radius * 2.4 / c.label.chars().count().max(1) as f32);
                self.text(&c.label, x, y + radius * 0.58, label, t.muted);
            }
            "sparkline" | "chart" => {
                let size = t.size.unwrap_or(32.).min(a.h as f32 * 0.26);
                self.line(
                    format!("{}   {}", c.label, c.value).trim(),
                    x,
                    a.y as f32 + 14. + size * 0.8,
                    size,
                    t.foreground,
                    Some(c),
                );
                let bottom = a.y + a.h - 16;
                let height = bottom - a.y - 18 - size as usize;
                let width = a.w - 32;
                self.rect(a.x + 16, bottom, width, 1, 0, t.track);
                let (min, max) = c.range.unwrap_or_else(|| {
                    c.points
                        .iter()
                        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), &(_, v)| {
                            (lo.min(v), hi.max(v))
                        })
                });
                let mut prev = None;
                let mut filled = None;
                for (i, &(_, v)) in c.points.iter().enumerate() {
                    let f = if max > min && (max - min).is_finite() {
                        ((v - min) / (max - min)).clamp(0., 1.)
                    } else {
                        0.5
                    };
                    let x = a.x + 16 + i * width / (c.points.len() - 1).max(1);
                    let y = bottom - (height as f64 * f) as usize;
                    let (px, py) = prev.unwrap_or((x, y));
                    let count = x.abs_diff(px).max(y.abs_diff(py)).max(1);
                    for step in 0..=count {
                        let u = (px * (count - step) + x * step) / count;
                        let v = (py * (count - step) + y * step) / count;
                        if c.fill && filled != Some(u) {
                            self.rect(u, v, 1, bottom - v, 0, t.track);
                            filled = Some(u);
                        }
                        self.rect(u - 1, v - 1, 3, 3, 0, t.accent);
                    }
                    prev = Some((x, y));
                }
                if let Some((u, v)) = prev {
                    self.rect(u - 3, v - 3, 7, 7, 3, t.accent);
                }
            }
            _ => return false,
        }
        true
    }
}
