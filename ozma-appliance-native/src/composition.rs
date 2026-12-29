use super::{highlight_color as mix, Area, Canvas, Model};
use crate::layout::Motif;
use ab_glyph::{point, Font, ScaleFont};

// Copy and artwork can change independently, even for identically named actions.
pub(super) const COPY: Area = Area {
    x: 54,
    y: 12,
    w: 704,
    h: 194,
};
pub(super) const ART: Area = Area {
    x: 760,
    y: 12,
    w: 460,
    h: 184,
};

impl Canvas {
    // Fit short lines at display size, then elide at a legible minimum scale.
    fn feature_line(&mut self, text: &str, y: f32, size: f32, min: f32, color: u32) {
        self.fitted_line(text, point(70., y), size, min, color);
    }
    fn fitted_line(&mut self, text: &str, at: ab_glyph::Point, size: f32, min: f32, color: u32) {
        let size = if self.large {
            (size * 1.25).min(44.).max(size)
        } else {
            size
        };
        let font = self.font.as_scaled(size);
        let advance = |ch| font.h_advance(font.glyph_id(ch));
        let width = text.chars().map(advance).sum::<f32>();
        let scale = (666. / width.max(1.)).clamp(min / size, 1.);
        let mut line = text.to_owned();
        if width * scale > 666. {
            let mut remaining = 666. / scale - advance('…');
            line = text
                .chars()
                .take_while(|&ch| {
                    remaining -= advance(ch);
                    remaining >= 0.
                })
                .collect();
            line.push('…');
        }
        self.glyph_line(&line, at, (size * scale).into(), 0., color);
    }

    pub(super) fn paint_picker(&mut self, m: &Model, row: usize, rows: [(&str, usize, usize); 4]) {
        let t = m.theme;
        if m.feature {
            self.feature(m);
        } else {
            self.feature_line(&m.title, 74., 30., 24., t.accent);
            self.feature_line("Playback options", 152., 66., 40., t.foreground);
        }
        let names = ["Edition", "Version", "Audio", "Subtitles"];
        for (i, (label, n, total)) in rows.into_iter().enumerate() {
            let y = 216 + i * 84;
            let active = i == row;
            let fill = mix(t.background, t.accent, if active { 39 } else { 10 });
            self.rect(62, y, 1156, 74, 16, if active { t.accent } else { fill });
            self.rect(65, y + 3, 1150, 68, 13, fill);
            let baseline = y as f32 + 47.;
            self.glyph_line(
                names[i],
                point(98., baseline),
                29.0.into(),
                0.,
                if active { t.accent } else { t.muted },
            );
            self.fitted_line(label, point(342., baseline), 33., 23., t.foreground);
            if total > 1 {
                let ink = if active { t.accent } else { t.muted };
                self.text("‹", 302., baseline + 2., 42., ink);
                self.text("›", 1180., baseline + 2., 42., ink);
                self.text(&format!("{n} / {total}"), 1090., baseline - 1., 23., ink);
            }
        }
        let apply = row == 4;
        self.rect(
            62,
            572,
            1156,
            74,
            16,
            if apply {
                t.accent
            } else {
                mix(t.background, t.accent, 26)
            },
        );
        self.text(
            "Apply",
            640.,
            619.,
            34.,
            if apply { t.background } else { t.foreground },
        );
        self.text(
            "↑ ↓   Row          ‹ ›   Change          OK   Select          Back   Cancel",
            640.,
            694.,
            24.,
            t.muted,
        );
    }

    pub(super) fn feature(&mut self, m: &Model) {
        let t = m.theme;
        if self.clip.intersects(COPY) {
            self.feature_line(&m.title.to_uppercase(), 48., 23., 20., t.accent);
            if let Some(c) = m.focus.and_then(|i| m.cards.get(i)) {
                let (label, detail) = if c.label.trim().is_empty() {
                    (c.value.trim(), "")
                } else {
                    (c.label.trim(), c.value.trim())
                };
                let caption = self.frame.as_ref().map_or("", |f| f.caption.as_str());
                let detail = match (detail, caption) {
                    (value, "") | ("", value) => value.to_owned(),
                    (value, caption) => format!("{value} · {caption}"),
                };
                self.feature_line(
                    label,
                    if detail.is_empty() { 144. } else { 125. },
                    84.,
                    42.,
                    t.foreground,
                );
                self.feature_line(&detail, 179., 34., 26., t.muted);
            }
        }
        if !self.clip.intersects(ART) {
            return;
        }
        if let Some(art) = self.frame.as_ref().and_then(|f| f.art.as_ref()) {
            if art.paint(&mut self.pixels, self.clip, t.background, t.accent) {
                return;
            }
        }
        if let Some(motif) = self.frame.as_ref().and_then(|f| f.motif) {
            if motif == Motif::Hidden {
                return;
            }
            Illustration {
                canvas: self,
                bg: t.background,
                accent: t.accent,
                ink: t.foreground,
                shift: 0,
            }
            .draw(motif);
            return;
        }
        // A low sun behind three ridges, tinted entirely by the resolved theme.
        let tint = |amount| mix(t.background, t.accent, amount);
        for (r, strength) in [(78, 13), (62, 24), (46, 216)] {
            self.rect(1044 - r, 94 - r, 2 * r, 2 * r, r, tint(strength));
        }
        for (x, y, r) in [(879, 83, 2), (926, 52, 3), (1146, 68, 2), (1188, 44, 1)] {
            self.rect(x, y, r * 2, r * 2, r, tint(158));
        }
        for i in 0..ART.w {
            let u = i as f32 / ART.w as f32;
            let fade = (u * 6.).min(1.).min((1. - u) * 10.);
            let ridges = [
                (116. + 23. * (u * 9. + 1.).sin(), 100.),
                (140. + 24. * (u * 8. - 1.).sin(), 62.),
                (159. + 17. * (u * 7. + 2.).sin(), 32.),
            ];
            for (top, strength) in ridges {
                let y = top.round() as usize;
                self.rect(
                    ART.x + i,
                    y,
                    1,
                    ART.y + ART.h - y,
                    0,
                    tint((strength * fade) as u8),
                );
            }
        }
    }
}

// Coordinates are local to ART. Layer opaque theme tints back to front so
// clipped repaints reproduce exactly the same silhouettes and highlights.
struct Illustration<'a> {
    canvas: &'a mut Canvas,
    bg: u32,
    accent: u32,
    ink: u32,
    shift: usize,
}

impl Illustration<'_> {
    fn tint(&self, level: u8) -> u32 {
        mix(self.bg, self.accent, level)
    }

    fn block(&mut self, x: usize, y: usize, w: usize, h: usize, radius: usize, color: u32) {
        let x = x - self.shift;
        debug_assert!(x + w <= ART.w && y + h <= ART.h);
        self.canvas.rect(ART.x + x, ART.y + y, w, h, radius, color);
    }

    fn disc(&mut self, x: usize, y: usize, r: usize, color: u32) {
        self.block(x - r, y - r, r * 2, r * 2, r, color);
    }

    fn draw(&mut self, motif: Motif) {
        let reading = match motif {
            Motif::Time(Some(n)) => Some(("Remaining", n)),
            Motif::Lighting(Some(n)) => Some(("Brightness", n)),
            Motif::LightingPreview(n) => Some(("Preview", n)),
            Motif::Workspace(Some(n)) => Some(("Progress", n)),
            _ => None,
        };
        if let Some((label, n)) = reading {
            self.shift = 68;
            for (text, y, size) in [(label, 78., 24.), (&format!("{n}%"), 124., 48.)] {
                self.canvas.glyph_line(
                    text,
                    point(ART.x as f32 + 326., ART.y as f32 + y),
                    size.into(),
                    0.,
                    self.ink,
                );
            }
        }
        for (r, level) in [(92, 12), (78, 22)] {
            self.disc(230, 92, r, self.tint(level));
        }
        for (x, y, r) in [(72, 110, 2), (112, 36, 3), (337, 138, 2), (389, 60, 3)] {
            if reading.is_some() && x == 389 {
                continue;
            }
            self.block(x - r * 2, y - 1, r * 4, 2, 1, self.tint(142));
            self.block(x - 1, y - r * 2, 2, r * 4, 1, self.tint(142));
        }
        match motif {
            Motif::Hidden => (),
            Motif::Cinema => self.cinema(),
            Motif::Audio => self.audio(),
            Motif::Workspace(n) => self.workspace(n),
            Motif::Lighting(n) => self.lighting(n),
            Motif::LightingPreview(n) => {
                self.lighting(Some(self.canvas.geometry.map_or(n, |v| v.round() as u8)))
            }
            Motif::Play => self.play(),
            Motif::Time(n) => self.time(n),
        }
    }

    fn cinema(&mut self) {
        // Projector beam widens and dissolves into the right margin.
        for i in 0..180 {
            let h = 13 + i / 3;
            self.block(252 + i, 104 - h, 1, h * 2, 0, self.tint((180 - i) as u8));
        }
        self.block(148, 145, 80, 7, 3, self.tint(128));
        self.block(177, 123, 22, 24, 2, self.tint(90));
        self.block(221, 92, 31, 24, 4, self.tint(120));
        self.block(244, 85, 10, 38, 4, self.ink);
        self.block(130, 75, 102, 56, 11, self.accent);
        for x in [157, 211] {
            self.disc(x, 54, 27, self.bg);
            self.disc(x, 54, 24, self.tint(168));
            self.disc(x, 54, 5, self.ink);
            for (dx, dy) in [(0, 0), (20, 0), (0, 20), (20, 20)] {
                self.disc(x - 10 + dx, 44 + dy, 6, self.bg);
            }
        }
        for x in [145, 153, 161, 169] {
            self.block(x, 96, 4, 18, 2, self.bg);
        }
        self.disc(210, 105, 8, self.ink);
    }

    fn audio(&mut self) {
        // Turntable, concentric grooves and a pivoted pickup arm.
        self.block(120, 22, 220, 140, 18, self.tint(82));
        self.disc(205, 92, 65, self.bg);
        for r in [60, 52, 45, 39, 34] {
            self.disc(205, 92, r, self.tint(65));
            self.disc(205, 92, r - 2, self.bg);
        }
        self.disc(205, 92, 23, self.accent);
        self.disc(205, 92, 13, self.tint(184));
        self.disc(205, 92, 5, self.ink);
        self.disc(306, 49, 17, self.bg);
        self.disc(306, 49, 11, self.accent);
        self.block(303, 49, 6, 51, 3, self.ink);
        for i in 0..51 {
            self.disc(306 - i, 98 + i * 2 / 3, 4, self.ink);
        }
        self.block(244, 124, 20, 13, 4, self.accent);
    }

    fn workspace(&mut self, progress: Option<u8>) {
        self.block(75, 151, 310, 5, 2, self.tint(116));
        self.block(194, 120, 34, 29, 3, self.tint(134));
        self.block(164, 145, 94, 6, 3, self.ink);
        self.block(119, 27, 184, 101, 10, self.ink);
        self.block(125, 33, 172, 82, 5, self.bg);
        if let Some(n) = progress {
            self.block(136, 59, 150, 30, 4, self.tint(64));
            if n > 0 {
                self.block(136, 59, 150 * usize::from(n) / 100, 30, 0, self.accent);
            }
        } else {
            self.disc(245, 64, 18, self.accent);
            for i in 0usize..162 {
                let h = 52usize
                    .saturating_sub(i.abs_diff(50))
                    .max(37usize.saturating_sub(i.abs_diff(110)));
                self.block(130 + i, 110 - h, 1, h, 0, self.tint(110));
            }
        }
        // A small succulent on the desk.
        self.block(337, 83, 8, 50, 4, self.tint(150));
        self.block(316, 99, 24, 16, 8, self.accent);
        self.block(342, 90, 23, 16, 8, self.tint(202));
        self.block(324, 122, 34, 29, 8, self.tint(120));
        self.block(320, 119, 42, 8, 4, self.ink);
    }

    fn lighting(&mut self, brightness: Option<u8>) {
        let level = usize::from(brightness.unwrap_or(100));
        for (x, y, r) in [(122, 79, 26), (338, 66, 26), (230, 96, 40)] {
            self.block(x - 2, 8, 4, y - 8, 2, self.tint(126));
            for i in 0..72 * level / 100 {
                let half = r + i / 3;
                self.block(
                    x - half,
                    y + i,
                    half * 2,
                    1,
                    0,
                    self.tint(match brightness {
                        None => (144 - 2 * i) as u8,
                        Some(_) => ((240 - 2 * i) * level / 100) as u8,
                    }),
                );
            }
            self.disc(
                x,
                y,
                r / 2,
                mix(self.bg, self.ink, (255 * level / 100) as u8),
            );
            self.block(x - 8, y - r - 6, 16, 16, 4, self.tint(164));
            for i in 0..r {
                let half = ((r * r - i * i) as f32).sqrt() as usize;
                self.block(x - half, y - i, half * 2, 1, 0, self.accent);
            }
            self.block(x - r - 3, y - 3, 2 * r + 6, 6, 3, self.tint(190));
        }
    }

    fn play(&mut self) {
        // Twin swept grips, directional pad and four face buttons.
        for i in 0..64 {
            self.disc(160 - i / 3, 77 + i, 37 - i / 6, self.tint(185));
            self.disc(300 + i / 3, 77 + i, 37 - i / 6, self.tint(185));
        }
        self.block(121, 37, 218, 87, 43, self.accent);
        self.block(144, 74, 48, 14, 4, self.bg);
        self.block(161, 57, 14, 48, 4, self.bg);
        for (x, y) in [(294, 61), (314, 81), (294, 101), (274, 81)] {
            self.disc(x, y, 10, self.bg);
            self.disc(x, y, 6, self.ink);
        }
        for x in [214, 234] {
            self.block(x, 62, 13, 5, 2, self.bg);
        }
        for x in [211, 249] {
            self.disc(x, 105, 15, self.bg);
            self.disc(x, 105, 10, self.tint(115));
        }
    }

    fn time(&mut self, remaining: Option<u8>) {
        // Each row transfers between mirrored chambers. Weight by width so
        // half remaining divides the sand equally despite the narrow neck.
        let half_width = |i: usize| 6 + (i * i / 64).min(47);
        let sand_width = |i| half_width(i).saturating_sub(7).max(1);
        let target = remaining.map(|n| (0..61).map(sand_width).sum::<usize>() * usize::from(n));
        let mut filled = 0;
        for i in 0..63 {
            let half = half_width(i);
            for y in [92 - i, 92 + i] {
                self.block(230 - half, y, half * 2, 1, 0, self.ink);
                self.block(234 - half, y, half * 2 - 8, 1, 0, self.bg);
            }
            if let Some(target) = target {
                if i < 61 {
                    let sand = sand_width(i);
                    let y = if filled + 50 * sand <= target {
                        92 - i
                    } else {
                        92 + i
                    };
                    self.block(230 - sand, y, sand * 2, 1, 0, self.accent);
                    filled += 100 * sand;
                }
                continue;
            }
            if i < 44 {
                let sand = half.saturating_sub(7).max(1);
                self.block(230 - sand, 92 - i, sand * 2, 1, 0, self.accent);
            }
            if i > 34 {
                let sand = ((i - 34) * 2).min(half - 6);
                self.block(230 - sand, 92 + i, sand * 2, 1, 0, self.accent);
            }
        }
        if remaining.is_none() {
            for y in [99, 109, 119] {
                self.disc(230, y, 2, self.accent);
            }
        }
        for y in [21, 153] {
            self.block(165, y, 130, 11, 5, self.tint(185));
        }
    }
}
