use crate::layout::{Area, Card};
use crate::{Event, Model};
#[path = "widgets/images.rs"]
mod images;
#[path = "widgets/plots.rs"]
mod plots;
use ab_glyph::{point, Font, FontRef, PxScale, ScaleFont};
use std::io::{self, Write};
const W: usize = 1280;
const H: usize = 720;

pub struct Canvas {
    image_generation: Option<u64>,
    images: images::Images,
    pixels: Vec<u32>,
    font: FontRef<'static>,
}
impl Canvas {
    pub fn new() -> Self {
        Self {
            image_generation: None,
            images: images::Images::default(),
            pixels: vec![0; W * H],
            font: FontRef::try_from_slice(include_bytes!("../assets/Lato-Bold.ttf")).unwrap(),
        }
    }
    fn rect(&mut self, x: usize, y: usize, w: usize, h: usize, r: usize, c: u32) {
        let r = r.min(w / 2).min(h / 2);
        for i in 0..h {
            let dy = r.saturating_sub(i.min(h - 1 - i));
            let dx = r - ((r * r - dy * dy) as f32).sqrt() as usize;
            let p = (y + i) * W + x;
            self.pixels[p + dx..p + w - dx].fill(0xff000000 | c);
        }
    }
    fn text(&mut self, s: &str, center: f32, baseline: f32, size: f32, color: u32) {
        self.line(s, center, baseline, size, color, None);
    }
    fn line(
        &mut self,
        s: &str,
        center: f32,
        baseline: f32,
        size: f32,
        color: u32,
        card: Option<&Card>,
    ) {
        let tracking = card.map_or(0., |c| c.theme.tracking);
        let limit = card.map_or(1100., |c| (c.area.w - 20) as f32);
        let font = self.font.as_scaled(PxScale::from(size));
        let width: f32 = s
            .chars()
            .map(|ch| font.h_advance(font.glyph_id(ch)) + tracking)
            .sum();
        let scale = (limit / width.max(1.)).min(1.);
        let font = self.font.as_scaled(PxScale::from(size * scale));
        let mut x = match card.map(|c| c.align.as_str()) {
            Some("left") => center - limit / 2.,
            Some("right") => center + limit / 2. - width * scale,
            _ => center - width * scale / 2.,
        };
        for ch in s.chars() {
            let mut g = font.scaled_glyph(ch);
            g.position = point(x, baseline);
            x += font.h_advance(g.id) + tracking * scale;
            if let Some(out) = font.outline_glyph(g) {
                let b = out.px_bounds();
                out.draw(|i, j, a| {
                    let (u, v) = (b.min.x as i32 + i as i32, b.min.y as i32 + j as i32);
                    if !(0..W as i32).contains(&u) || !(0..H as i32).contains(&v) {
                        return;
                    }
                    let p = &mut self.pixels[v as usize * W + u as usize];
                    let mix = |shift: u32| {
                        ((((color >> shift) & 255) as f32 * a
                            + ((*p >> shift) & 255) as f32 * (1. - a))
                            as u32)
                            << shift
                    };
                    *p = 0xff000000 | mix(16) | mix(8) | mix(0);
                });
            }
        }
    }
    pub fn draw(&mut self, m: &Model) -> &[u32] {
        let t = m.theme;
        self.pixels.fill(0xff000000 | t.background);
        self.rect(70, 50, 32, 32, 16, t.accent);
        self.rect(78, 58, 16, 16, 8, t.background);
        self.text("Ozma", 159., 78., 38., t.foreground);
        let tag = "DISPLAY";
        self.text(tag, 1122., 75., 22., t.muted);
        self.rect(70, 115, 1140, 1, 0, t.track);
        #[allow(unreachable_patterns)]
        match &m.event {
            Event::Display(snapshot) => {
                if self.image_generation != Some(snapshot.generation) {
                    self.images = images::Images::default();
                    self.image_generation = Some(snapshot.generation);
                }
                self.text(&m.title, 640., 141., 35., t.foreground);
                for (i, c) in m.cards.iter().enumerate() {
                    let a = c.area;
                    let focus = m.focus == Some(i);
                    let t = c.theme;
                    let pad = if a.h < 56 { 1 } else { 6 };
                    if c.action.is_some() {
                        self.rect(
                            a.x + pad,
                            a.y + pad,
                            a.w - pad * 2,
                            a.h - pad * 2,
                            10,
                            if focus { t.accent } else { t.track },
                        );
                    }
                    let pad = pad
                        + if focus {
                            4
                        } else if c.action.is_some() {
                            1
                        } else {
                            0
                        };
                    self.rect(
                        a.x + pad,
                        a.y + pad,
                        a.w - pad * 2,
                        a.h - pad * 2,
                        8,
                        t.panel,
                    );
                    if let Some(name) = &c.image {
                        if self.image(
                            name,
                            Area {
                                x: a.x + pad + 2,
                                y: a.y + pad + 2,
                                w: a.w - pad * 2 - 4,
                                h: a.h - pad * 2 - 4,
                            },
                        ) {
                            continue;
                        }
                    }
                    let x = (a.x + a.w / 2) as f32;
                    let y = (a.y + a.h / 2) as f32;
                    if a.h < 76 {
                        let sz = t.size.unwrap_or(26.).min(a.h as f32 * 0.68);
                        self.line(
                            format!("{} {}", c.label, c.value).trim(),
                            x,
                            y + sz * 0.3,
                            sz,
                            t.foreground,
                            Some(c),
                        );
                        if let Some(f) = c.fraction {
                            self.rect(
                                a.x + 6,
                                a.y + a.h - 4,
                                ((a.w - 12) as f64 * f) as usize,
                                2,
                                0,
                                t.accent,
                            );
                        }
                        continue;
                    }
                    if self.plot(c) {
                        continue;
                    }
                    let both = !c.label.is_empty() && !c.value.is_empty();
                    if both {
                        self.line(
                            &c.label,
                            x,
                            y - a.h as f32 * 0.16,
                            (a.h as f32 * 0.22).min(25.),
                            t.muted,
                            Some(c),
                        );
                    }
                    let line = if c.value.is_empty() {
                        &c.label
                    } else {
                        &c.value
                    };
                    let size = t
                        .size
                        .unwrap_or(76.)
                        .min(a.h as f32 * if both { 0.32 } else { 0.52 });
                    self.line(
                        line,
                        x,
                        y + size * 0.3 + if both { a.h as f32 * 0.1 } else { 0. },
                        size,
                        t.foreground,
                        Some(c),
                    );
                    if let Some(f) = c.fraction {
                        if c.vertical {
                            let h = ((a.h - 32) as f64 * f) as usize;
                            self.rect(a.x + a.w - 16, a.y + 16, 5, a.h - 32, 2, t.track);
                            self.rect(a.x + a.w - 16, a.y + a.h - 16 - h, 5, h, 2, t.accent);
                        } else {
                            let width = a.w - 36;
                            self.rect(a.x + 18, a.y + a.h - 16, width, 4, 2, t.track);
                            self.rect(
                                a.x + 18,
                                a.y + a.h - 16,
                                (width as f64 * f) as usize,
                                4,
                                2,
                                t.accent,
                            );
                        }
                    }
                }
                if m.cards.is_empty() {
                    self.text("No supported widgets", 640., 360., 40., t.muted);
                }
            }
            Event::Pair(code) => {
                self.text("Pair this display", 640., 240., 52., t.foreground);
                self.text(code, 640., 372., 100., t.accent);
                self.text(
                    "Approve this code on the Ozma host.",
                    640.,
                    480.,
                    34.,
                    t.muted,
                );
            }
            Event::Status(s) => {
                self.text(
                    &s.chars().take(72).collect::<String>(),
                    640.,
                    355.,
                    54.,
                    t.foreground,
                );
            }
            _ => {}
        }
        self.text(
            if m.focus.is_none() {
                "Back   ·   Exit"
            } else {
                "Arrows   ·   Select          OK   ·   Confirm          Back   ·   Exit"
            },
            640.,
            662.,
            24.,
            t.muted,
        );
        &self.pixels
    }
    pub fn preview(&mut self, m: &Model) -> io::Result<()> {
        let mut out = io::BufWriter::new(io::stdout().lock());
        write!(out, "P6\n{W} {H}\n255\n")?;
        for px in self.draw(m) {
            out.write_all(&px.to_be_bytes()[1..])?;
        }
        out.flush()
    }
}
