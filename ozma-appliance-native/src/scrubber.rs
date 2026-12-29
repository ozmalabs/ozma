use super::{Canvas, W};
use crate::layout::{timestamp, Scrubber};
use ab_glyph::{point, Font, ScaleFont};

pub(super) const TOP: usize = 556;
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
        self.rect(54, TOP, 1172, 150, 18, PANEL);
        let draft = if s.waiting { "Pending" } else { "Preview" };
        self.seek_label(
            &format!("Live  {}", timestamp(s.live)),
            80.,
            597.,
            32.,
            LIVE,
            233.,
        );
        if let Some(pos) = s.draft {
            self.seek_label(
                &format!("{draft}  {}", timestamp(pos)),
                320.,
                597.,
                32.,
                DRAFT,
                290.,
            );
        }
        let start = if s.draft.is_some() { 622. } else { 320. };
        self.seek_label(&s.chapter, start, 597., 30., WHITE, 962. - start);

        // Keep geometry independent of labels, cue availability and image size.
        let x = |ms: u64| 82 + (ms * 876 / (u64::from(s.duration) * 1000)) as usize;
        let live = x(u64::from(s.live) * 1000);
        self.rect(82, 628, 876, 8, 4, 0x53647a);
        self.rect(82, 628, live - 82, 8, 4, LIVE);
        for &ms in &s.ticks {
            self.rect(x(ms) - 1, 621, 3, 22, 1, WHITE);
        }
        self.rect(live - 10, 622, 20, 20, 10, PANEL);
        self.rect(live - 7, 625, 14, 14, 7, LIVE);
        if let Some(pos) = s.draft {
            let p = x(u64::from(pos) * 1000);
            // A taller bracket leaves the live dot visible at coincident positions.
            self.rect(p - 9, 612, 18, 6, 3, DRAFT);
            self.rect(p - 9, 646, 18, 6, 3, DRAFT);
            if p.abs_diff(live) > 10 {
                self.rect(p - 2, 616, 5, 32, 2, DRAFT);
            }
        }
        let help = match (s.draft, s.waiting, s.ticks.is_empty()) {
            (None, _, _) => "OK to seek",
            (_, true, _) => "Waiting for playback   ·   Back to dismiss",
            (_, _, true) => "Left/Right  5s    ·    OK apply    ·    Back cancel",
            _ => "Left/Right  5s    ·    Up/Down chapters    ·    OK apply    ·    Back cancel",
        };
        if let Some(state) = self.notice {
            self.rect(82, 669, 8, 16, 4, state.color());
            self.seek_label(state.label(), 104., 685., 25., state.color(), 850.);
        } else {
            self.seek_label(help, 80., 685., 24., WHITE, 880.);
        }
        if let Some(image) = &s.image {
            self.rect(986, 566, 228, 130, 2, DRAFT);
            for y in 568.max(self.clip.y)..694.min(self.clip.y + self.clip.h) {
                for x in 988.max(self.clip.x)..1212.min(self.clip.x + self.clip.w) {
                    self.pixels[y * W + x] =
                        0xff000000 | image.0.sample(x - 988, y - 568, 224, 126);
                }
            }
        } else {
            self.text("Duration", 1100., 619., 26., 0xb3c6de);
            self.text(&timestamp(s.duration), 1100., 661., 36., WHITE);
        }
    }
}
