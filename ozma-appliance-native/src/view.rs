use crate::{Event, Model};
use ab_glyph::{point, Font, FontRef, PxScale, ScaleFont};
use std::io::{self, Write};
const W: usize = 1280;
const H: usize = 720;
const MINT: u32 = 0x65f1c2;
const WHITE: u32 = 0xf5fbfa;
const SUB: u32 = 0xacc6c7;
const DARK: u32 = 0x0c1921;

pub struct Canvas {
    pixels: Vec<u32>,
    font: FontRef<'static>,
}
impl Canvas {
    pub fn new() -> Self {
        Self {
            pixels: vec![0; W * H],
            font: FontRef::try_from_slice(include_bytes!("../assets/Lato-Bold.ttf")).unwrap(),
        }
    }
    fn rect(&mut self, x: usize, y: usize, w: usize, h: usize, r: usize, c: u32) {
        for i in 0..h {
            let dy = r.saturating_sub(i.min(h - 1 - i));
            let dx = r - ((r * r - dy * dy) as f32).sqrt() as usize;
            let p = (y + i) * W + x;
            self.pixels[p + dx..p + w - dx].fill(0xff000000 | c);
        }
    }
    fn text(&mut self, s: &str, center: f32, baseline: f32, size: f32, color: u32) {
        let font = self.font.as_scaled(PxScale::from(size));
        let width: f32 = s.chars().map(|ch| font.h_advance(font.glyph_id(ch))).sum();
        if width > 1100.0 && size > 18.0 {
            return self.text(
                s,
                center,
                baseline,
                (size * 1080.0 / width).max(18.0),
                color,
            );
        }
        let mut x = center - width / 2.;
        for ch in s.chars() {
            let mut g = font.scaled_glyph(ch);
            g.position = point(x, baseline);
            x += font.h_advance(g.id);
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
        self.pixels.fill(0xff000000 | DARK);
        self.rect(70, 50, 32, 32, 16, MINT);
        self.rect(78, 58, 16, 16, 8, DARK);
        self.text("Ozma", 159., 78., 38., WHITE);
        let tag = if m.demo { "LOCAL DEMO" } else { "ROOM DISPLAY" };
        self.text(tag, 1122., 75., 22., SUB);
        self.rect(70, 115, 1140, 1, 0, 0x30434a);
        match &m.event {
            Event::Timer {
                status,
                seconds,
                admitted,
            } => {
                self.text("Room timer", 640., 199., 46., WHITE);
                self.text(
                    &format!("{:02}:{:02}", seconds / 60, seconds % 60),
                    640.,
                    375.,
                    205.,
                    WHITE,
                );
                self.text(status, 640., 440., 35., MINT);
                if !admitted {
                    self.text("View only", 640., 552., 30., SUB);
                }
            }
            Event::Pair(code) => {
                self.text("Pair this display", 640., 240., 52., WHITE);
                self.text(code, 640., 372., 100., MINT);
                self.text("Approve this code on the Ozma host.", 640., 480., 34., SUB);
            }
            Event::Status(s) => {
                self.text(
                    &s.chars().take(72).collect::<String>(),
                    640.,
                    355.,
                    54.,
                    WHITE,
                );
            }
        }
        let buttons = m.actions();
        for (i, (_, caption)) in buttons.iter().enumerate() {
            let x = 640 + 302 * i + 11 - 151 * buttons.len();
            let focus = m.focus == i;
            self.rect(x, 505, 280, 78, 19, if focus { MINT } else { 0x213640 });
            self.text(
                caption,
                (x + 140) as f32,
                555.,
                31.,
                if focus { DARK } else { WHITE },
            );
        }
        self.text(
            if buttons.is_empty() {
                "Back   ·   Exit"
            } else {
                "Arrows   ·   Select          OK   ·   Confirm          Back   ·   Exit"
            },
            640.,
            662.,
            24.,
            SUB,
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
