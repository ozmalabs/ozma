use super::{Canvas, W};
use crate::layout::{timestamp, Scrubber};
use ab_glyph::{point, Font, ScaleFont};

pub(super) const TOP: usize = 350;
const COMPACT: usize = 556;
const LIVE: u32 = 0x60e4ce;
const DRAFT: u32 = 0xffcc72;
const WHITE: u32 = 0xf5f8ff;
const PANEL: u32 = 0x142234;

impl Canvas {
    fn seek_label(&mut self, text: &str, x: f32, y: f32, size: f32, color: u32, limit: f32) {
        let font = self.font.as_scaled(size);
        let advance = |ch| font.h_advance(font.glyph_id(ch));
        let mut remaining = limit;
        let mut label = text.to_owned();
        if text.chars().map(advance).sum::<f32>() > limit {
            remaining -= advance('…');
            label = text
                .chars()
                .take_while(|&ch| {
                    remaining -= advance(ch);
                    remaining >= 0.
                })
                .collect();
            label.push('…');
        }
        self.glyph_line(&label, point(x, y), size.into(), 0., color);
    }

    pub(super) fn paint_scrubber(&mut self, s: &Scrubber) {
        if self.clip.y + self.clip.h <= TOP {
            return;
        }
        let target = s.draft.or(s.requested);
        let draft = if s.waiting || s.requested.is_some() {
            "Requested"
        } else {
            "Preview"
        };
        if s.expanded {
            self.rect(54, TOP, 1172, 356, 22, PANEL);
            let chapter = if s.chapter.is_empty() {
                "Playback timeline"
            } else {
                &s.chapter
            };
            self.seek_label(chapter, 90., 424., 54., WHITE, 750.);
            let muted = 0xb3c6de;
            let (primary, color, title) = match target {
                Some(pos) => (pos, DRAFT, draft),
                None => (s.live, LIVE, "Observed"),
            };
            self.seek_label(title, 90., 475., 30., color, 280.);
            self.seek_time(primary, 88., 82., color, 300.);
            if target.is_some() {
                self.seek_label("Observed", 414., 475., 30., LIVE, 200.);
                self.seek_time(s.live, 412., 52., LIVE, 200.);
            }
            self.seek_label("Duration", 638., 475., 30., muted, 200.);
            self.seek_time(s.duration, 636., 48., WHITE, 200.);
            if let Some(image) = &s.image {
                self.seek_image(&image.0, 870, 378, 320, 180);
            } else if let Some(pos) = target {
                let delta = i64::from(pos) - i64::from(s.live);
                self.rect(870, 378, 320, 180, 14, 0x203249);
                self.text("From observed", 1030., 445., 29., muted);
                let offset = format!(
                    "{}{}",
                    if delta < 0 { "−" } else { "+" },
                    timestamp(delta.unsigned_abs() as u32)
                );
                self.text(
                    &offset,
                    1030.,
                    509.,
                    if offset.len() > 10 { 36. } else { 52. },
                    DRAFT,
                );
            } else {
                self.text("Timeline", 1030., 445., 29., muted);
                self.text(
                    &format!("{}%", u64::from(s.live) * 100 / u64::from(s.duration)),
                    1030.,
                    509.,
                    58.,
                    LIVE,
                );
            }
        } else {
            self.rect(54, COMPACT, 1172, 150, 18, PANEL);
            self.seek_label(
                &format!("Live  {}", timestamp(s.live)),
                80.,
                597.,
                32.,
                LIVE,
                233.,
            );
            if let Some(pos) = target {
                self.seek_label(
                    &format!("{draft}  {}", timestamp(pos)),
                    320.,
                    597.,
                    32.,
                    DRAFT,
                    290.,
                );
            }
            let start = if target.is_some() { 622. } else { 320. };
            self.seek_label(&s.chapter, start, 597., 30., WHITE, 962. - start);
            if let Some(image) = &s.image {
                self.seek_image(&image.0, 988, 568, 224, 126);
            } else {
                self.text("Duration", 1100., 619., 26., 0xb3c6de);
                self.text(&timestamp(s.duration), 1100., 661., 36., WHITE);
            }
        }

        // Keep geometry independent of labels, cue availability and image size.
        let (left, width, y, radius) = if s.expanded {
            (92, 1096, 602, 7)
        } else {
            (82, 876, 632, 4)
        };
        let x = |ms: u64| left + (ms * width as u64 / (u64::from(s.duration) * 1000)) as usize;
        let live = x(u64::from(s.live) * 1000);
        self.rect(left, y - radius, width, radius * 2, radius, 0x53647a);
        self.rect(left, y - radius, live - left, radius * 2, radius, LIVE);
        for &ms in &s.ticks {
            self.rect(x(ms) - 2, y - 14, 4, 28, 2, WHITE);
        }
        self.rect(live - 13, y - 13, 26, 26, 13, PANEL);
        self.rect(live - 10, y - 10, 20, 20, 10, LIVE);
        if let Some(pos) = target {
            let p = x(u64::from(pos) * 1000);
            // A taller bracket leaves the live dot visible at coincident positions.
            self.rect(p - 12, y - 23, 24, 7, 3, DRAFT);
            self.rect(p - 12, y + 16, 24, 7, 3, DRAFT);
            if p.abs_diff(live) > 13 {
                self.rect(p - 3, y - 18, 6, 36, 3, DRAFT);
            }
        }
        let help = match (s.draft, s.waiting, s.ticks.is_empty()) {
            (None, _, _) => "OK to seek",
            (_, true, _) => "Waiting for playback   ·   Back to dismiss",
            (_, _, true) => "Left/Right  5s    ·    OK apply    ·    Back cancel",
            _ => "Left/Right  5s    ·    Up/Down chapters    ·    OK apply    ·    Back cancel",
        };
        if s.expanded {
            if let Some(state) = self.notice {
                self.rect(78, 638, 1124, 56, 12, 0x203249);
                self.seek_label(state.label(), 98., 677., 36., state.color(), 850.);
                if s.waiting {
                    self.seek_label("Back to dismiss", 975., 675., 29., WHITE, 220.);
                }
            } else {
                self.seek_label(help, 90., 676., 32., WHITE, 1100.);
            }
        } else if let Some(state) = self.notice {
            self.rect(82, 669, 8, 16, 4, state.color());
            self.seek_label(state.label(), 104., 685., 25., state.color(), 850.);
        } else {
            self.seek_label(help, 80., 685., 24., WHITE, 880.);
        }
    }

    fn seek_time(&mut self, seconds: u32, x: f32, size: f32, color: u32, limit: f32) {
        let label = timestamp(seconds);
        let font = self.font.as_scaled(size);
        let width: f32 = label
            .chars()
            .map(|c| font.h_advance(font.glyph_id(c)))
            .sum();
        self.glyph_line(
            &label,
            point(x, 544.),
            (size * (limit / width).min(1.)).into(),
            0.,
            color,
        );
    }

    fn seek_image(
        &mut self,
        image: &super::media_art::Image,
        left: usize,
        top: usize,
        w: usize,
        h: usize,
    ) {
        self.rect(left - 2, top - 2, w + 4, h + 4, 2, DRAFT);
        for y in top.max(self.clip.y)..(top + h).min(self.clip.y + self.clip.h) {
            for x in left.max(self.clip.x)..(left + w).min(self.clip.x + self.clip.w) {
                self.pixels[y * W + x] = 0xff000000 | image.sample(x - left, y - top, w, h);
            }
        }
    }
}
